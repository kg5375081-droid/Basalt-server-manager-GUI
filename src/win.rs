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
    fn GetSystemTimes(
        idle: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> i32;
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
            return None;
        }
        let n = (size as usize + 3) / 4;
        let mut buf = vec![0u32; n];
        let mut size2 = size;
        let r = GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut u8,
            &mut size2,
            0,
            2,
            3,
            0,
        );
        if r != 0 {
            return None;
        }
        let row_sz = size_of::<MibTcpRowOwnerPid>();
        let max_rows = (buf.len() * 4 - 4) / row_sz;
        let count = (buf[0] as usize).min(max_rows);
        let rows =
            std::slice::from_raw_parts(buf.as_ptr().add(1) as *const MibTcpRowOwnerPid, count);
        for row in rows {
            let p = ((row.local_port & 0xFFFF) as u16).swap_bytes();
            if p == port && row.pid != 0 {
                return Some(row.pid);
            }
        }
        None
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
