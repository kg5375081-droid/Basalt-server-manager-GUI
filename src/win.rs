// Win32 FFI: CPU 시각, 메모리, TCP 리스너, 프로세스 생존시간, 드라이브
#![allow(non_snake_case, non_camel_case_types)]
use std::ffi::c_void;
use std::mem::size_of;
use std::time::{SystemTime, UNIX_EPOCH};

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct FILETIME {
    dw_low: u32,
    dw_high: u32,
}

fn ft_u64(ft: &FILETIME) -> u64 {
    ((ft.dw_high as u64) << 32) | ft.dw_low as u64
}

#[repr(C)]
#[allow(dead_code)] // ABI 레이아웃 유지용: 읽지 않는 필드도 크기 확보가 필요
struct MEMORYSTATUSEX {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[repr(C)]
#[allow(dead_code)] // ABI 레이아웃 유지용: 읽지 않는 필드도 크기 확보가 필요
struct MibTcpRowOwnerPid {
    state: u32,
    local_addr: u32,
    local_port: u32,
    remote_addr: u32,
    remote_port: u32,
    pid: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTimes(idle: *mut FILETIME, kernel: *mut FILETIME, user: *mut FILETIME) -> i32;
    fn GlobalMemoryStatusEx(buf: *mut MEMORYSTATUSEX) -> i32;
    fn GetProcessTimes(
        h: *mut c_void,
        creation: *mut FILETIME,
        exit_time: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetLogicalDrives() -> u32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    fn Process32FirstW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
}

/// TlHelp32.h PROCESSENTRY32W (x64 레이아웃 — 필드를 지우면 안 됨)
#[repr(C)]
#[allow(dead_code)] // ABI 레이아웃 유지용: 읽지 않는 필드도 크기 확보가 필요
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    _pad0: u32, // ULONG_PTR th32DefaultHeapID 정렬
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        buf: *mut u8,
        size: *mut u32,
        order: i32,
        af: u32,
        class: u32,
        reserved: u32,
    ) -> u32;
}

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// (idle_100ns, total_100ns) — kernel 시각에 idle이 포함되어 있음
pub fn cpu_times() -> Option<(f64, f64)> {
    unsafe {
        let mut idle = FILETIME::default();
        let mut kern = FILETIME::default();
        let mut user = FILETIME::default();
        if GetSystemTimes(&mut idle, &mut kern, &mut user) == 0 {
            return None;
        }
        let i = ft_u64(&idle) as f64;
        let k = ft_u64(&kern) as f64;
        let u = ft_u64(&user) as f64;
        Some((i, k + u))
    }
}

pub fn cpu_busy_frac(prev: (f64, f64), cur: (f64, f64)) -> f64 {
    let di = cur.0 - prev.0;
    let dt = cur.1 - prev.1;
    if dt <= 0.0 {
        0.0
    } else {
        ((dt - di) / dt).clamp(0.0, 1.0)
    }
}

/// (총 물리바이트, 사용가능 물리바이트)
pub fn memory() -> Option<(f64, f64)> {
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dw_length = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return None;
        }
        Some((m.ull_total_phys as f64, m.ull_avail_phys as f64))
    }
}

/// 지정 포트의 LISTEN 소켓을 가진 pid 하나
pub fn listener_pid(port: u16) -> Option<u32> {
    checked_listener(port).ok().flatten()
}

/// pid → 조상 pid 사슬(자기 자신 포함, 최근→고조 순). 시작 pid가 프로세스
/// 스냅샷에 없으면 None(= 신원 증명 불가). GUI가 직접 기동한 래퍼와 실제
/// 리스너(래퍼의 자식·손자)의 혈연을 증명해, 같은 포트를 점유한 무관한
/// 프로세스나 이전 시도 잔존을 걸러내는 데 쓴다(재검수 t_077b570a P0).
pub fn proc_ancestors(pid: u32) -> Option<Vec<u32>> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let mut table: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == (-1isize) as *mut c_void {
            return None;
        }
        let mut e = std::mem::zeroed::<ProcessEntry32W>();
        e.dw_size = size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            table.insert(e.th32_process_id, e.th32_parent_process_id);
            e.dw_size = size_of::<ProcessEntry32W>() as u32;
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    if !table.contains_key(&pid) {
        return None; // 시작 프로세스 자체가 안 보이면 증명 불가
    }
    let mut chain = Vec::new();
    let mut cur = pid;
    loop {
        chain.push(cur);
        match table.get(&cur) {
            Some(&pp) if pp != 0 && !chain.contains(&pp) => cur = pp,
            _ => break, // 시스템(pid 0) 도달 또는 이상 순환
        }
    }
    Some(chain)
}

pub fn checked_listener(port: u16) -> Result<Option<u32>, String> {
    if port == 0 {
        return Err("서버 포트를 먼저 확인하세요.".into());
    }
    unsafe {
        let mut size: u32 = 0;
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            2, // AF_INET
            3, // TCP_TABLE_OWNER_PID_LISTENER
            0,
        );
        if size < 4 {
            return Err("수신 포트를 확인하지 못했습니다. 잠시 후 다시 시도하세요.".into());
        }
        let n = (size as usize + 3) / 4;
        let mut buf = vec![0u32; n];
        let mut size2 = size;
        let r = GetExtendedTcpTable(buf.as_mut_ptr() as *mut u8, &mut size2, 0, 2, 3, 0);
        if r != 0 {
            return Err("수신 포트를 확인하지 못했습니다. 잠시 후 다시 시도하세요.".into());
        }
        let row_sz = size_of::<MibTcpRowOwnerPid>();
        let max_rows = (buf.len() * 4 - 4) / row_sz;
        let count = (buf[0] as usize).min(max_rows);
        let rows =
            std::slice::from_raw_parts(buf.as_ptr().add(1) as *const MibTcpRowOwnerPid, count);
        for row in rows {
            let p = ((row.local_port & 0xFFFF) as u16).swap_bytes();
            if p == port && row.pid != 0 {
                return Ok(Some(row.pid));
            }
        }
        Ok(None)
    }
}

/// 프로세스 생성 후 경과 초
pub fn proc_age_secs(pid: u32) -> Option<f64> {
    unsafe {
        let h = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return None;
        }
        let mut c = FILETIME::default();
        let mut e = FILETIME::default();
        let mut k = FILETIME::default();
        let mut u = FILETIME::default();
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        let creation = ft_u64(&c) as f64 / 1e7 - 11644473600.0;
        Some((now_unix() - creation).max(0.0))
    }
}

pub fn mounted_drives() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .filter(|&c| mask & (1u32 << (c as u32 - 'A' as u32)) != 0)
        .collect()
}

// ---------- v1.2 2단계: CPU 코어/스레드, OS 정보 ----------

#[repr(C)]
#[derive(Clone, Copy)]
struct LpiEntry {
    processor_mask: usize,
    relationship: u32,
    _union: [u8; 8], // SYSTEM_LOGICAL_PROCESSOR_INFORMATION(ABI 크기 유지)
}

#[repr(C)]
#[allow(dead_code)] // ABI 레이아웃 유지용: 읽지 않는 필드도 크기 확보가 필요
struct SystemInfo {
    w_processor_architecture: u16,
    w_reserved: u16,
    dw_page_size: u32,
    lp_min_app_address: *mut c_void,
    lp_max_app_address: *mut c_void,
    dw_active_processor_mask: usize,
    dw_number_of_processors: u32,
    dw_reserved2: u32,
}

#[repr(C)]
struct OsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalProcessorInformation(buf: *mut u8, size: *mut u32) -> i32;
    fn GetNativeSystemInfo(info: *mut SystemInfo);
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
}

/// 프로세서 아키텍처 코드 (PROCESSOR_ARCHITECTURE_*)
fn arch_code() -> Option<u16> {
    unsafe {
        let mut si: SystemInfo = std::mem::zeroed();
        GetNativeSystemInfo(&mut si);
        if si.w_processor_architecture != 0xFFFF {
            Some(si.w_processor_architecture)
        } else {
            None
        }
    }
}

/// (물리 코어, 논리 스레드) — 각각 실패 시 None(확인 불가).
pub fn cpu_topology() -> (Option<usize>, Option<usize>) {
    let threads = unsafe {
        let mut si: SystemInfo = std::mem::zeroed();
        GetNativeSystemInfo(&mut si);
        if si.dw_number_of_processors > 0 {
            Some(si.dw_number_of_processors as usize)
        } else {
            None
        }
    };
    let cores = unsafe {
        // 크기 조회 → 버퍼 확보 → 재호출 (NULL 조회는 구현 의존이라 작은 버퍼로 먼저)
        let mut probe = [0u8; 64];
        let mut size: u32 = probe.len() as u32;
        if GetLogicalProcessorInformation(probe.as_mut_ptr(), &mut size) != 0 && size == 0 {
            return (None, threads);
        }
        if size as usize > 64 * 1024 * 1024 {
            return (None, threads); // 이상치 방어
        }
        let mut buf = vec![0u8; size as usize];
        let mut size2 = size;
        if GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut size2) == 0 {
            return (None, threads);
        }
        let stride = std::mem::size_of::<LpiEntry>();
        if stride == 0 || (size2 as usize) < stride {
            return (None, threads);
        }
        let count = size2 as usize / stride;
        let ptr = buf.as_ptr() as *const LpiEntry;
        let mut cores = 0usize;
        for i in 0..count {
            let e = &*ptr.add(i);
            if e.relationship == 0 {
                cores += 1; // RelationProcessorCore
            }
        }
        if cores > 0 {
            Some(cores)
        } else {
            None
        }
    };
    (cores, threads)
}

/// ("Windows x64 · build 26100", x64 여부) — 실패 시 None.
pub fn os_info() -> Option<(String, bool)> {
    unsafe {
        let mut v: OsVersionInfoW = std::mem::zeroed();
        v.dw_os_version_info_size = std::mem::size_of::<OsVersionInfoW>() as u32;
        if RtlGetVersion(&mut v) != 0 || v.dw_platform_id != 2 {
            return None; // 2 = VER_PLATFORM_WIN32_NT
        }
        let x64 = matches!(arch_code(), Some(9)); // PROCESSOR_ARCHITECTURE_AMD64
        let arch = match arch_code() {
            Some(9) => "x64",
            Some(12) => "Arm64",
            Some(0) => "x86",
            _ => "아키텍처 확인 불가",
        };
        Some((
            format!(
                "Windows {arch} · NT {}.{} · build {}",
                v.dw_major_version, v.dw_minor_version, v.dw_build_number
            ),
            x64,
        ))
    }
}
