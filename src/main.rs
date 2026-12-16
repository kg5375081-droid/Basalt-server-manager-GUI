#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// v1.3.0: 테스트 함수가 늘어난 빌드에서 #[test] 매크로 전개가 기본 128을 초과했다
// (rc_tests.rs:3 재현). 빌드 안정성 목적 — 코드 구조와 무관한 컴파일러 스위치.
#![recursion_limit = "4096"]

mod basalt;
mod bench;
mod cfgjson;
mod hw;
mod presets;
mod status;
mod win;
#[cfg(test)]
mod rc_tests;
#[cfg(test)]
mod v13_tests;
#[cfg(test)]
mod rc2_tests;

use basalt::*;
use gpui::prelude::*;
use gpui::*;
use presets::Preset;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// ---------------- 팔레트 ----------------
// ---------- 테마 팔레트 (v1.3.1: 3종 런타임 전환 · 사이드바 하단 메뉴) ----------
#[derive(Clone, Copy)]
struct Palette {
    sidebar: u32,
    bg: u32,
    card: u32,
    inset: u32,
    border: u32,
    text: u32,
    text_sub: u32,
    accent: u32,
    green: u32,
    red: u32,
    amber: u32,
    purple: u32,
    blue: u32,
}

const PALETTES: [(&str, Palette); 3] = [
    (
        "기관실 (따뜻한 황동)",
        Palette {
            sidebar: 0x12110c,
            bg: 0x17160f,
            card: 0x201e14,
            inset: 0x100f09,
            border: 0x54492a,
            text: 0xe9e3cf,
            text_sub: 0x9a9179,
            accent: 0xd9a92f,
            green: 0x46c98f,
            red: 0xe05252,
            amber: 0xd9a92f,
            purple: 0xb98fd4,
            blue: 0x8fa8bf,
        },
    ),
    (
        "실험실 노트 (라이트)",
        Palette {
            sidebar: 0xe6e0d0,
            bg: 0xece7da,
            card: 0xf4f0e6,
            inset: 0xfbf8f0,
            border: 0xc9c2ae,
            text: 0x22344a,
            text_sub: 0x7d7663,
            accent: 0x2c5b8a,
            green: 0x3a7d5c,
            red: 0xb23a2e,
            amber: 0x8a6d1f,
            purple: 0x6f5a8e,
            blue: 0x2c5b8a,
        },
    ),
    (
        "뉴트럴 (무채색)",
        Palette {
            sidebar: 0x111111,
            bg: 0x141414,
            card: 0x1c1c1c,
            inset: 0x0e0e0e,
            border: 0x303030,
            text: 0xf1f1f1,
            text_sub: 0x8f8f8f,
            accent: 0xe0a33e,
            green: 0x5dbb83,
            red: 0xd9605f,
            amber: 0xe0a33e,
            purple: 0x9a8fb0,
            blue: 0xe0a33e,
        },
    ),
];

static THEME_ID: AtomicU32 = AtomicU32::new(2);

fn pal() -> &'static Palette {
    &PALETTES[THEME_ID.load(Ordering::Relaxed).min(2) as usize].1
}

fn set_theme_id(i: u32) {
    let i = i.min(2);
    THEME_ID.store(i, Ordering::Relaxed);
    save_setting("theme", &i.to_string());
}

fn col(hex: u32, a: f32) -> Hsla {
    Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
    .into()
}

// ---------------- 백그라운드 이벤트 ----------------
enum Ev {
    Status(PollKey, Option<Value>),
    /// `/slots` 판독 결과 (본문 성공 시 슬롯 목록, 실패 시 사유 문자열). 서버 상태와
    /// 독립 채널이라 실패해도 자원·상태 표시는 유지된다.
    Slots(PollKey, Result<Vec<status::Slot>, String>),
    Res(Option<f64>, Option<(f64, f64)>, Option<(f64, f64, f64)>),
    LogReset(Option<PathBuf>),
    LogAppend(Vec<String>),
    Finished(u64, Result<(), String>),
    LaunchProof(u64, LaunchProof),
    Deps(String, Vec<String>),
    Hw(hw::Detect),
}

#[derive(Clone)]
struct PollKey {
    epoch: u64,
    host: String,
    port: String,
}

struct Shared {
    poll_epoch: u64,
    paths: Paths,
    host: String,
    port: String,
    log_path: Option<PathBuf>,
    log_pos: u64,
    wake: bool,
}

impl Shared {
    fn poll_key(&self) -> PollKey {
        PollKey { epoch: self.poll_epoch, host: self.host.clone(), port: self.port.clone() }
    }

    fn invalidate_polls(&mut self) {
        self.poll_epoch = self.poll_epoch.wrapping_add(1);
        self.wake = true;
    }

    fn accepts(&self, ev: &Ev, busy: bool) -> bool {
        match ev {
            Ev::Status(key, _) | Ev::Slots(key, _) => {
                !busy && self.poll_epoch == key.epoch && self.host == key.host && self.port == key.port
            }
            _ => true,
        }
    }
}

fn spawn_workers(tx: Sender<Ev>, sh: Arc<Mutex<Shared>>, busy: Arc<AtomicBool>) {
    // 상태 폴링 (4초 / wake 즉시)
    {
        let (tx, sh, busy) = (tx.clone(), sh.clone(), busy.clone());
        thread::spawn(move || loop {
            let key = sh.lock().unwrap().poll_key();
            let port_n = key.port.parse::<u16>().unwrap_or(0);
            if !busy.load(Ordering::Relaxed) {
                let snap = poll_status(&key.host, port_n);
                let slots_ok = snap.is_some();
                if tx.send(Ev::Status(key.clone(), snap)).is_err() {
                    return;
                }
                // 같은 주기에서 /slots를 추가 조회한다(새 폴링 루프 금지). 상태 조회가
                // 실패한 라운드에는 슬롯도 묻지 않는다. 실패는 사유만 전달 — 상태·자원은 유지.
                if slots_ok {
                    let res = match basalt::http_get(&key.host, port_n, "/slots") {
                        Some(body) => status::parse_slots(&body),
                        None => Err("슬롯 정보를 가져오지 못했어요".to_owned()),
                    };
                    if tx.send(Ev::Slots(key, res)).is_err() {
                        return;
                    }
                }
            }
            let until = Instant::now() + Duration::from_secs(4);
            while Instant::now() < until {
                thread::sleep(Duration::from_millis(150));

                let wake = {
                    let mut g = sh.lock().unwrap();
                    if g.wake {
                        g.wake = false;
                        true
                    } else {
                        false
                    }
                };
                if wake {
                    break;
                }
            }
        });
    }
    // 자원 (2초, GPU는 4초)
    {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut prev = win::cpu_times().unwrap_or((0.0, 0.0));
            let mut tick = 0u32;
            let mut gpu: Option<(f64, f64, f64)> = None;
            loop {
                let cur = win::cpu_times().unwrap_or(prev);
                let cpu = Some(win::cpu_busy_frac(prev, cur) * 100.0);
                prev = cur;
                let ram = win::memory().map(|(t, a)| ((t - a) / 1073741824., t / 1073741824.));
                if tick % 2 == 0 {
                    gpu = read_gpu();
                }
                tick += 1;
                if tx.send(Ev::Res(cpu, ram, gpu)).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(2000));
            }
        });
    }
    // 로그 테일 (1.2초)
    {
        use std::io::{Read, Seek, SeekFrom};
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(1200));
            let (path, pos) = {
                let g = sh.lock().unwrap();
                (g.log_path.clone(), g.log_pos)
            };
            let Some(p) = path else { continue };
            let Ok(mut f) = std::fs::File::open(&p) else {
                continue;
            };
            let Ok(md) = f.metadata() else { continue };
            let len = md.len();
            if len < pos {
                let mut g = sh.lock().unwrap();
                if g.log_path.as_ref() != Some(&p) {
                    continue;
                }
                g.log_pos = 0;
                if tx.send(Ev::LogReset(Some(p.clone()))).is_err() {
                    return;
                }
                continue;
            }
            if len > pos {
                if f.seek(SeekFrom::Start(pos)).is_err() {
                    continue;
                }
                let mut bytes = Vec::new();
                if f.take(len - pos).read_to_end(&mut bytes).is_err() {
                    continue;
                }
                let chunk = String::from_utf8_lossy(&bytes);
                let lines: Vec<String> = chunk.lines().map(|l| l.to_string()).collect();
                {
                    let mut g = sh.lock().unwrap();
                    if g.log_path.as_ref() != Some(&p) {
                        continue;
                    }
                    g.log_pos = pos + bytes.len() as u64;
                }
                if !lines.is_empty() && tx.send(Ev::LogAppend(lines)).is_err() {
                    return;
                }
            }
        });
    }
}

fn read_gpu() -> Option<(f64, f64, f64)> {
    let o = run_hidden(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )
    .ok()?;
    if !o.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let parts: Vec<f64> = s
        .lines()
        .next()?
        .split(',')
        .map(|p| p.trim().parse().ok())
        .collect::<Option<_>>()?;
    if parts.len() < 3 {
        return None;
    }
    Some((parts[0], parts[1] / 1024.0, parts[2] / 1024.0))
}

// ---------------- 모델 ----------------
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Base,
    Host,
    Port,
    Ctx,
    Vram,
    Req,
    Hermes,
    Preset,
    ManualGpu,
    ManualRam,
    ManualDriver,
    BenchFlags,
    BenchGpu,
    BenchGpuMode,
    BenchTimeout,
}

#[derive(Clone, Copy)]
enum ConfirmKind {
    Start,
    Stop,
    Restart,
    /// v1.3.0 P0-a: 주석 있는 설정을 편집 저장할 때 주석 손실 동의 (원본은 자동 백업)
    SaveStrip,
    /// v1.3.0 rc2 P0-a: 정상본(마지막 정상 설정) 복원이 주석 있는 현재 파일을 덮기 직전의 고지
    RestoreStrip,
}

/// v1.3.0 rc2 P0-a: 주석 손실 동의는 "이 파일·이 내용·이 동작" 1회용 티켓.
/// save_cfg 직전에만 소비되고, 내용 편집·설치 경로 변경·다른 동작이면 더 이상 맞지
/// 않는다. 후보본처럼 세션 불리언(strip_ok)을 켜면 두 번째 저장부터 게이트가 영구히
/// 꺼졌다(제안서 P0-1).
#[derive(Clone, PartialEq)]
struct StripTicket {
    file: PathBuf,
    content: Value,
    action: u8, // 1=설정만 저장 2=저장+시작 3=저장+재시작
}

/// save_cfg의 주석 게이트 순수 판정 결과.
enum SaveGate {
    /// 주석 검사 불능(실존 파일 읽기 실패) — 저장을 중단한다 (rc2 P3카드).
    Abort,
    Proceed,
    Ask,
}

/// 주석 게이트 판정(순수 함수 — 파일·내용·동작 바인딩).
/// 티켓이 파일+내용+동작 모두 일치할 때만 Proceed(호출자가 소비). 그 외에는 내용이
/// 바뀌고 디스크 사본에 주석이 있으면 Ask — 승인은 매번 새로 받는다.
/// `probe_failed`는 "파일이 실존하는데 읽기 실패" — 주석 유무를 알 수 없어
/// 그랜트가 있어도 Abort다(모르는 상태에 동의 이력으로 쓰는 건 후보본이 했던
/// '검사 실패 = 주석 없음'과 같은 실수). 파일 없음은 probe_failed=false·raw=None
/// 으로 통과한다 — 생성 저장이며 지울 주석이 없다.
fn decide_save_gate(
    grant: Option<&StripTicket>,
    file: &Path,
    action: u8,
    updated: &Value,
    original: &Value,
    raw: Option<&str>,
    probe_failed: bool,
) -> SaveGate {
    if probe_failed {
        return SaveGate::Abort;
    }
    if grant.is_some_and(|g| g.file == file && g.content == *updated && g.action == action) {
        return SaveGate::Proceed;
    }
    if updated != original && raw.is_some_and(|r| cfgjson::has_comments(r)) {
        return SaveGate::Ask;
    }
    SaveGate::Proceed
}

/// 확인 모달 → save_cfg 동작 코드. 후보본은 시작·재시작 모두 2였고, 동의 후 재개 시
/// 구별이 사라져 재시작이 Start로 재개됐다(포트 사용 중 실패). 왕복으로 고정한다.
fn save_action_for(kind: &ConfirmKind) -> u8 {
    match kind {
        ConfirmKind::Stop => 0,
        ConfirmKind::Restart => 3,
        _ => 2,
    }
}

/// 동의 후 재개할 확인 모달 (None = 모달 없이 바로 저장 재개 = 저장만).
/// 회귀 고정: strip_resume_kind(save_action_for(Restart)) == Some(Restart).
fn strip_resume_kind(action: u8) -> Option<ConfirmKind> {
    match action {
        2 => Some(ConfirmKind::Start),
        3 => Some(ConfirmKind::Restart),
        _ => None,
    }
}

/// 정상본 복원이 현재 파일의 주석을 지우는지도 모르고 덮는지 (복원 전 고지 조건).
/// - 파손 파일은 recover_corrupted가 `.broken-*`로 원문을 남기므로 조용한 손실이 아니다.
/// - 복원 내용이 디스크(주석 제거 파싱)와 같으면 save_config가 쓰기를 건너뛴다 —
///   지우지도 않으면서 경고만 띄우는 우회로를 막는다.
fn restore_strip_warn(lg: &Value, corrupted: bool, disk: Option<&Value>, raw: Option<&str>) -> bool {
    if corrupted {
        return false;
    }
    disk.is_some_and(|d| d != lg) && raw.is_some_and(|r| cfgjson::has_comments(r))
}

// ---------------- 복구 지점 확정 바인딩 (v1.3.0 rc2 P0-2) ----------------
//
// 후보본(v1.3.0 초기)은 `pending_good`을 알맹이 없는 설정 Value 하나로 두고,
// 호스트·포트만 맞는 Ready 응답이면 모델 확인 없이 복구 지점으로 확정했다.
// 그 결과 ① 다른 모델이 Ready인데도 방금 저장한 설정이 '정상'으로 기록되고,
// ② 설정에 없는 서버(이전 요청·무관한 응답)의 Ready가 확정을 트리거하며,
// ③ 설치 경로 전환 후에도 대기 중이던 시도가 남을 수 있었다.
// 아래 바인딩은 확정 자격을 "이 기동 시도가 · 이 설치에서 · 이 엔드포인트로 ·
// 이 모델 이름으로 준비 완료"로 좁힌다. 자격 미달 응답은 기존 복구 지점을
// 그대로 둔다(보존이 기본 — 어떤 경로로도 last_good를 건드리지 않는다).

/// 대기 상한(초). 대형 모델 로딩을 감안해 넉넉히 잡되, 그 이후의 Ready는
/// 더 이상 "방금 저장한 설정"의 증거가 아니므로 시도를 폐기한다.
const GOOD_WAIT_TTL: f64 = 900.0;

/// 이번 기동 시도가 관측한 리스너 신원 증거(재검수 t_077b570a P0).
/// 기동 워커가 대상 포트의 리스너를 처음 관측한 순간에 각인한다:
/// wrapper는 GUI가 spawn한 직계 자식(basalt.exe/pythonw 래퍼) pid,
/// listener는 그 시점 포트를 듣는 pid. basalt.exe는 Python 래퍼이고
/// 실제 엔진은 그 자손으로 떠서 래퍼와 리스너가 다른 게 정상 — 확정
/// 시점에 현재 리스너를 래퍼 혈연과 재대조해 '이전 시도 서버의 지연
/// 응답'과 '다른 프로세스의 같은 포트·모델 점유'를 걸러낸다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LaunchProof {
    wrapper: u32,
    listener: u32,
}

/// 저장·기동 시점의 맥락에 묶인 1회용 대기 티켓 (P0-1의 StripTicket와 같은 규약).
#[derive(Clone)]
struct PendingGood {
    attempt: u64,           // 기동 시도 식별자 (로그 추적용 — 새 시도가 이 슬롯을 대체)
    base: PathBuf,          // 저장 시점의 설치 경로
    host: String,
    port: String,
    cfg: Value,             // 방금 저장한 설정 (확정 시 그대로 복구 지점이 됨)
    expects: Vec<String>,   // 기대 모델 이름(정규화): 별칭·파일명·stem 전부
    set_at: f64,
    /// 이번 시도가 관측한 리스너 신원. 미각인(=None) 동안에는 확정 금지 —
    /// 신원 증명이 안 되면 복구 지점을 갱신하지 않는다(재검수 t_077b570a)
    launch: Option<LaunchProof>,
    warned: bool,           // 같은 사유 로그를 4초마다 반복하지 않기 위한 플래그
}

#[derive(Debug, PartialEq, Eq)]
enum GoodVerdict {
    Confirm,     // 설치·엔드포인트·모델·리스너 신원 전부 일치 — 확정 자격 있음
    Ignore,      // 무관한 엔드포인트의 응답 — 대기도 건드리지 않는다
    KeepWaiting, // Ready지만 모델이 기대와 다름(또는 미보고) — 대기 유지·기존 보존
    Unproven,    // 모델은 일치하나 리스너 신원을 증명 못 함 — 확정 금지·대기 유지
    Foreign,     // 응답 포트의 현재 리스너가 이번 시도가 세운 프로세스가 아님
    Drop,        // 타임아웃 또는 설치 전환 — 시도 폐기·기존 보존
}

/// 별칭은 경로나 파일명이 아니다. 확장자를 생략한 이름은 설정 파일 경로에서만 만든다.
fn expected_models(cfg: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |name: &str| {
        let n = name.trim().to_lowercase();
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    };
    if let Some(models) = cfg.get("models").and_then(Value::as_array) {
        for entry in models {
            if let Some(alias) = entry.get("alias").and_then(Value::as_str) {
                add(alias);
            }
            if let Some(path) = entry.get("model").and_then(Value::as_str) {
                let file = path.trim().rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
                add(&file);
                if let Some(stem) = file.strip_suffix(".basalt").or_else(|| file.strip_suffix(".gguf")) {
                    add(stem);
                }
            }
        }
    }
    out
}

/// Ready 응답이 대기 중인 시도의 복구 지점 확정 자격을 순수 판정한다.
/// 판정 외 어떤 상태도 바꾸지 않는다 — 보존(기본)과 갱신(Confirm 허용 시)의
/// 분리는 호출자 몫이다.
fn judge_good(
    pg: &PendingGood,
    now: f64,
    cur_base: &Path,
    ev_host: &str,
    ev_port: &str,
    ev_model: &str,
    cur_listener: Option<u32>,
    lineage_ok: bool,
) -> GoodVerdict {
    if now - pg.set_at > GOOD_WAIT_TTL {
        return GoodVerdict::Drop;
    }
    if cur_base != pg.base {
        return GoodVerdict::Drop;
    }
    if ev_host.trim() != pg.host.trim() || ev_port.trim() != pg.port.trim() {
        return GoodVerdict::Ignore;
    }
    let base = ev_model.trim().to_lowercase();
    if base.is_empty() {
        // 모델 이름을 보고하지 않는 응답으로는 '기대 모델로 준비됨'을
        // 증명할 수 없다 — 확정 근거 없음으로 대기를 유지한다.
        return GoodVerdict::KeepWaiting;
    }
    if pg.expects.contains(&base) {
        // 재검수(t_077b570a) P0: 모델이 일치해도 '누가 답했는지'가 증명되지
        // 않으면 확정하지 않는다 — 이전 시도 서버의 지연 응답이나 다른
        // 프로세스의 같은 포트·모델 점유를 걸러낸다. 증거는 이번 시도
        // 워커가 각인한 LaunchProof(래퍼 pid + 관측 리스너 pid)와, 확정
        // 시점의 현재 리스너 대조 + 래퍼→리스너 혈연 확인(lineage_ok).
        let Some(pr) = pg.launch else {
            return GoodVerdict::Unproven; // 이번 시도의 리스너가 아직 관측되지 않음
        };
        match cur_listener {
            None => GoodVerdict::Unproven, // 현재 점유자 조회 불가 — 증명 없이는 금지
            Some(l) if l != pr.listener => GoodVerdict::Foreign,
            Some(_) if !lineage_ok => GoodVerdict::Unproven,
            Some(_) => GoodVerdict::Confirm,
        }
    } else {
        GoodVerdict::KeepWaiting
    }
}

/// 포트 대기 루프의 1회 판정 (순수 — 프로세스 없이 테스트 가능).
/// 우선순위는 기존 동작을 유지한다: 자식 종료가 관측되면 리스너가 보여도
/// 실패로 본다(죽은 래퍼 시도의 '열린 포트'는 우리 서버의 증거가 아니다).
#[derive(Debug, PartialEq, Eq)]
enum PortWait {
    Opened(u32),
    Failed(String),
    Wait,
}

fn decide_port_wait(
    child_exit: Option<&str>,
    observed: Option<u32>,
    port: u16,
    budget_left: bool,
) -> PortWait {
    if let Some(code) = child_exit {
        return PortWait::Failed(format!(
            "서버가 시작 중 종료되었습니다 ({code}). 로그를 확인하세요."
        ));
    }
    if let Some(pid) = observed {
        return PortWait::Opened(pid);
    }
    if budget_left {
        return PortWait::Wait;
    }
    // 재검수(t_077b570a) P0: 소진은 Ok가 아니라 명시적 실패다. 모델 로딩은
    // 포트가 열린 뒤 /status의 Loading 단계로 관측되므로(로딩 중에도 서버는
    // 수신 중), 포트 미개방은 '느린 로딩'이 아니라 서버가 수신을 시작하지
    // 못한 것 — 실패로 확정하고 복구 후보를 폐기한다.
    PortWait::Failed(format!(
        "서버가 약 30초 동안 수신 포트({port})를 열지 않아 기동 실패로 처리합니다. 로그를 확인하세요."
    ))
}

/// 워커 통지 수용 판정 (순수): 통지 id가 현재 활성 시도와 맞아야 반영된다.
/// 이전 세대 워커의 지연 통지가 현재 상태(busy·티켓)를 덮는 것을 막는다.
fn accept_worker_event(id: u64, active: u64) -> bool {
    id == active
}

/// 리스너 신원 각인 (순수 변형): 대기 티켓이 정확히 이 시도의 것일 때만
/// 증거를 채운다. 세대 교체 후 도착한 구 워커 통지는 false로 폐기된다.
fn stamp_launch(pg: &mut Option<PendingGood>, id: u64, proof: LaunchProof) -> bool {
    match pg {
        Some(p) if p.attempt == id => {
            p.launch = Some(proof);
            true
        }
        _ => false,
    }
}

/// 기동 실패(Err) 통지 때 대기 티켓을 폐기할지 판정 (순수): 정확히 이
/// 시도의 티켓일 때만. 다른 세대의 지연 Err가 새 티켓을 죽이지 못한다.
fn finished_clears_ticket(pg: &Option<PendingGood>, id: u64, ok: bool) -> bool {
    !ok && pg.as_ref().is_some_and(|p| p.attempt == id)
}

/// rc2 P1-1 재검증(t_82e8768c): 연결 대상이 바뀔 때(연결 해제·모델 전환·호스트
/// 변경·재기동) 구 세션 상태를 한 곳에서 함께 비운다. load_trace/load_prog/
/// load_started/slots/slots_err는 반드시 묶음으로 초기화해야 한다 — 하나라도
/// 남으면 이전 서버 세션의 '경과 시간'이나 슬롯 유령이 이어진다(후보본은
/// watch_key 경로에서 load_started를, 해제 경로에서 load_started/slots를 남겼다).
/// gpu/cpu 추이는 로컬 자원 측정의 이력이라 세션 상태가 아니다 — 감시 대상
/// (host:port|모델)이 바뀔 때만 지우고 연결 해제에서는 유지하므로 별도 플래그.
fn purge_session_state(
    load_trace: &mut status::LoadTrace,
    load_prog: &mut Option<(f64, Option<f64>)>,
    load_started: &mut f64,
    slots: &mut Vec<status::Slot>,
    slots_err: &mut Option<String>,
    gpu_trend: &mut status::Trend,
    cpu_trend: &mut status::Trend,
    clear_trends: bool,
) {
    load_trace.reset();
    *load_prog = None;
    *load_started = 0.0;
    slots.clear();
    *slots_err = None;
    if clear_trends {
        gpu_trend.reset();
        cpu_trend.reset();
    }
}

#[derive(Clone)]
enum Modal {
    Confirm { kind: ConfirmKind },
    EditRow { idx: usize, alias_mode: bool },
    CfgEdit { path: String, label: String },
    Note { text: String },
    PresetDetail { code: String },
    PresetApply { code: String, target: usize },
    PresetSave,
    RawLog { text: String },
    Restore { sel: usize },
    // v1.2 3단계: 측정·최적화·복구 확인 모달
    Optimize { sugg: Vec<bench::Suggestion> },
    LastGoodRestore,
    // v1.3.0: GUI 백업을 보관함으로 이동하기 전 확인 (자동 삭제 없음)
    Archive { idx: usize },
}

pub struct Dash {
    base: String,
    host: String,
    port: String,
    ctx: String,
    vram: String,
    req: String,
    hermes_path: String,
    adv_open: bool,
    pick_rx: Option<Receiver<String>>,
    pick_pending: bool,
    pick_import: bool,
    preset_open: bool,
    catalog: Vec<Preset>,
    personal: Vec<Preset>,
    favorites: Vec<String>,
    p_filter: presets::Filters,
    filter_menu: Option<usize>,
    nav_collapsed: bool,
    p_target: usize,
    backups: Vec<PathBuf>,
    tools_open: bool,
    scanning: bool,
    original: Value,
    edit_error: String,
    focus: Option<Field>,
    blink: bool,
    scroll: ScrollHandle,
    root_focus: FocusHandle,
    focus_try: u32,
    tick_n: u32,
    cfg: Value,
    rows: Vec<ModelRow>,
    up: bool,
    status_label: String,
    uptime: Option<f64>,
    model_name: String,
    engine: String,
    dc: f64,
    dc_n: usize,
    pf: f64,
    pf_n: usize,
    best_pf: f64,
    best_dc: f64,
    cpu: Option<f64>,
    ram: Option<(f64, f64)>,
    gpu: Option<(f64, f64, f64)>,
    logs: VecDeque<String>,
    tail_skip: usize,
    busy: bool,
    deps_msg: String,
    deps_lines: Vec<String>,
    modal: Option<Modal>,
    was_up: Option<bool>,
    rx: Receiver<Ev>,
    tx: Sender<Ev>,
    shared: Arc<Mutex<Shared>>,
    busy_flag: Arc<AtomicBool>,
    slot_handles: Vec<FocusHandle>,
    caret: Vec<usize>,
    marked: Vec<String>,
    edit_buf: String,
    // ---- v1.2 2단계: 사양 감지와 추천 ----
    hw: Option<hw::Detect>, // None = 아직 감지 전('확인 불가'로 표시)
    hw_open: bool,          // 사양·추천 카드 열림
    hw_manual: bool,        // false = 이 PC 자동 감지 / true = 다른 PC 수동 입력(분리)
    hw_goal: usize,         // hw::GOALS 인덱스
    hw_arch: usize,         // 수동 입력 아키텍처: 0=sm_120 / 1=sm_89 / 2=확인 불가
    hw_show_excl: bool,     // 제외 목록 펼침
    m_gpu: String,          // 수동: 카드별 VRAM GiB "32, 16" (총합 금지 — 순서 = GPU 순서)
    m_ram: String,          // 수동: RAM GiB
    m_drv: String,          // 수동: 드라이버 분기 (예: 591.86)
    // ---- v1.2 3단계: 로컬 측정 · 자동 최적화 · 복구 ----
    bench_open: bool,
    bench_tool: usize,      // 0 = basalt-bench / 1 = basalt-probe
    bench_model: usize,     // rows 인덱스
    bench_flags: String,    // 슬롯 12: '--' 이후 엔진 플래그 (문서 화이트리스트만)
    bench_gpu: String,      // 슬롯 13: 번호 나열 또는 'all'
    bench_gpu_mode: String, // 슬롯 14: peer / split (비우면 자동)
    bench_timeout: String,  // 슬롯 15: 시간 제한 초
    bench_out: String,      // 측정 출력 창 (원시 로그 — 해석 실패 시 이것만 남는다)
    bench_lines: usize,
    bench_run: Option<Arc<AtomicBool>>, // 취소 플래그 (방금 자기가 만든 프로세스만 겨냥)
    bench_pid: u32,
    bench_hist: Vec<bench::Entry>,
    brx: Receiver<bench::Event>,
    btx: Sender<bench::Event>,
    pending_good: Option<PendingGood>, // 방금 저장·기동한 설정의 대기 티켓 (응답 검증 후 확정)
    good_attempt: u64,                 // 기동 시도 식별자 카운터 (P0-2)
    active_attempt: u64,               // 가장 최근 의뢰한 워커 세대 — 통지 대조용 (t_077b570a)
    last_good: Option<bench::LastGood>, // 마지막 정상 설정 (복귀 지점)
    // ---- v1.3.0: 서버 현황 · 진단 · 백업 관리 ----
    snap: Option<status::Snap>,        // /v1/status 해석 결과 (단계·자원·속도)
    last_ok_at: f64,                   // 마지막 상태 갱신 시각 (0 = 아직 없음)
    slots: Vec<status::Slot>,          // /slots 슬롯별 컨텍스트 (합산 표시 금지)
    slots_err: Option<String>,         // /slots 실패 사유 (상태·자원 표시는 유지)
    gpu_trend: status::Trend,          // 최근 60초 GPU 사용률 (메모리 전용)
    cpu_trend: status::Trend,          // 최근 60초 CPU 사용률
    load_trace: status::LoadTrace,     // 로딩 진행률 표본 (속도·잔여 계산용)
    load_prog: Option<(f64, Option<f64>)>, // (퍼센트, 예상 잔여 초)
    load_started: f64,                 // 로딩 진입 시각 (0이 아니면 로딩 중)
    watch_key: String,                 // 엔드포인트+모델 키 — 바뀌면 그래프·경고 초기화
    diag_open: bool,                   // 상세 진단 펼침
    // v1.3.0 rc2 P0-a: 주석 손실 동의는 1회용 티켓(파일·내용·동작 바인딩). 후보본의 세션
    // 불리언은 두 번째 저장부터 게이트를 영구히 꺼뜨렸고(제안서 P0-1), 취소·실패·경로
    // 변경에서 폐기돼야 한다.
    strip_pending: Option<StripTicket>, // 동의 대기 중 — SaveStrip 모달에 제시된 티켓
    strip_grant: Option<StripTicket>,  // 동의 완료 — 다음 1회 저장에서만 소비
    bak_a: Option<usize>,              // 백업 비교 선택 A
    bak_b: Option<usize>,              // 백업 비교 선택 B
    kept_note: Option<String>,         // 보관함 이동 결과 안내
    bak_all: bool,                     // 백업 목록 '전체 보기' 펼침 상태
}

impl Dash {
    fn select_section(&mut self, index: usize, window: &mut Window) {
        self.preset_open = index == 1;
        self.hw_open = index == 2;
        self.bench_open = index == 3;
        self.tools_open = index == 4;
        self.filter_menu = None;
        self.focus = None;
        window.focus(&self.root_focus);
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn show_raw(&mut self, index: usize) {
        if let Some(e) = self.bench_hist.get(index) {
            let mut lines = vec![
                format!("{}   ·   {}   ·   {:.1}초", e.tool, e.model, e.secs),
                format!(
                    "종료 코드 {}   ·   저장된 마지막 {}줄",
                    e.exit
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "없음".into()),
                    e.raw_tail.len()
                ),
            ];
            if let Some(summary) = e.decode_summary() {
                lines.push(summary);
            }
            lines.extend(e.raw_tail.iter().cloned());
            self.modal = Some(Modal::RawLog {
                text: lines.join("\n"),
            });
        }
    }

    fn new(cx: &mut App) -> Dash {
        let settings = load_settings();
        // v1.3.1: 저장된 테마 복원 (0=기관실 1=노트 2=중립 · 기본 중립)
        if let Some(t) = settings
            .get("theme")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u32>().ok())
        {
            THEME_ID.store(t.min(2), Ordering::Relaxed);
        }
        // v1.3.1b: 사이드바 접힘(아이콘 레일) 상태 복원
        let nav_collapsed = settings
            .get("nav_collapsed")
            .and_then(Value::as_str)
            == Some("1");
        let saved = settings
            .get("root")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_default();
        let base_path = if is_basalt_root(&saved) {
            saved
        } else {
            detect_basalt().unwrap_or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from("D:\\Basalt"))
            })
        };
        let paths = Paths::new(&base_path);
        let (cfg, note) = load_config(&paths);
        let srv = cfg.get("server").cloned().unwrap_or(serde_json::json!({}));
        let eng = cfg.get("engine").cloned().unwrap_or(serde_json::json!({}));
        let req = settings
            .get("requirements")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut logs = VecDeque::new();
        if let Some(n) = note {
            logs.push_back(format!("[GUI] {n}"));
        }
        // v1.3.0 rc2 P3카드: 복구 지점도 규격 검증 후 불러온다. 손상·비-v2 파일은
        // 사유와 함께 거부한다 — 기존 설정도 복구 파일도 그대로 두며, 후보본처럼
        // 조용히 무시하면 사용자는 '마지막 정상 복원'이 왜 없는지 알 방법이 없다.
        let (last_good0, rec_reject) = bench::load_recovery_report(&base_path);
        if let Some(e) = &rec_reject {
            logs.push_back(format!("[GUI] {e}"));
        }
        let rows = build_rows(&paths, &cfg);
        // v1.2: 내장 카탈로그 + 개인 프리셋 (모두 데이터로만 로드; 손상 항목은 로그로 남긴다)
        let (catalog, mut preset_warns) = presets::parse_catalog(presets::CATALOG_JSON);
        let (store, mut personal_warns) = presets::load_personal(&personal_dir());
        preset_warns.append(&mut personal_warns);
        for w in preset_warns {
            logs.push_back(format!("[GUI] {w}"));
        }
        let personal = store.presets;
        let favorites = store.favorites;
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared {
            poll_epoch: 0,
            paths: paths.clone(),
            host: srv
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("127.0.0.1")
                .to_string(),
            port: srv
                .get("port")
                .map(|p| p.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "8080".into()),
            log_path: None,
            log_pos: 0,
            wake: false,
        }));
        let busy_flag = Arc::new(AtomicBool::new(false));
        spawn_workers(tx.clone(), shared.clone(), busy_flag.clone());
        // v1.2 2단계: 화면 시작 시 이 PC 사양 백그라운드 감지 1회 (읽기 조회만 — 결과 Ev::Hw로 수신)
        {
            let tx0 = tx.clone();
            thread::spawn(move || {
                let d = hw::detect();
                let _ = tx0.send(Ev::Hw(d));
            });
        }
        // v1.2 3단계: 측정 이벤트 채널 + 로컬 이력 (개인 폴더 · 외부 전송 없음)
        let (btx, brx) = channel::<bench::Event>();
        let bench_hist = bench::load_history(&basalt::personal_dir().join("bench-history.json"));
        Dash {
            base: base_path.to_string_lossy().into_owned(),
            host: srv
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("127.0.0.1")
                .to_string(),
            port: srv
                .get("port")
                .map(|p| p.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "8080".into()),
            ctx: eng
                .get("max-context")
                .map(|v| v.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "".into()),
            vram: eng
                .get("vram-reserve-mib")
                .map(|v| v.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "".into()),
            req,
            hermes_path: settings
                .get("hermes")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            adv_open: false,
            pick_rx: None,
            pick_pending: false,
            pick_import: false,
            preset_open: false,
            catalog,
            personal,
            favorites,
            p_filter: presets::Filters::default(),
            filter_menu: None,
            nav_collapsed,
            p_target: 0,
            backups: Vec::new(),
            original: cfg.clone(),
            tools_open: !is_basalt_root(&base_path),
            scanning: false,
            edit_error: String::new(),
            focus: None,
            blink: true,
            scroll: ScrollHandle::new(),
            root_focus: cx.focus_handle(),
            focus_try: 0,
            tick_n: 0,
            cfg,
            rows,
            up: false,
            status_label: "확인 중…".into(),
            uptime: None,
            model_name: String::new(),
            engine: String::new(),
            dc: 0.0,
            dc_n: 0,
            pf: 0.0,
            pf_n: 0,
            best_pf: 0.0,
            best_dc: 0.0,
            cpu: None,
            ram: None,
            gpu: None,
            logs,
            tail_skip: 0,
            busy: false,
            deps_msg: "검사를 누르면 Python 패키지 버전을 확인합니다.".into(),
            deps_lines: Vec::new(),
            modal: None,
            was_up: None,
            rx,
            tx,
            shared,
            busy_flag,
            slot_handles: (0..16).map(|_| cx.focus_handle()).collect(),
            caret: vec![0; 16],
            marked: vec![String::new(); 16],
            edit_buf: String::new(),
            hw: None,
            hw_open: false,
            hw_manual: false,
            hw_goal: 0,
            hw_arch: 0,
            hw_show_excl: false,
            m_gpu: String::new(),
            m_ram: String::new(),
            m_drv: String::new(),
            bench_open: false,
            bench_tool: 0,
            bench_model: 0,
            bench_flags: String::new(),
            bench_gpu: String::new(),
            bench_gpu_mode: String::new(),
            bench_timeout: "900".into(),
            bench_out: String::new(),
            bench_lines: 0,
            bench_run: None,
            bench_pid: 0,
            bench_hist,
            brx,
            btx,
            pending_good: None,
            good_attempt: 0,
            active_attempt: 0,
            // v1.3.0 P0-c/rc2 P3카드: 설치 경로별 복구 지점을 디스크에서 복원 (재실행 후에도
            // 유지). 규격 검증 실패는 None + 로그 사유 (위 logs에서 이미 고지됨).
            last_good: last_good0,
            snap: None,
            last_ok_at: 0.0,
            slots: Vec::new(),
            slots_err: None,
            gpu_trend: status::Trend::default(),
            cpu_trend: status::Trend::default(),
            load_trace: status::LoadTrace::default(),
            load_prog: None,
            load_started: 0.0,
            watch_key: String::new(),
            diag_open: false,
            strip_pending: None,
            strip_grant: None,
            bak_a: None,
            bak_b: None,
            kept_note: None,
            bak_all: false,
        }
    }

    // ---------------- 유틸 ----------------
    fn paths(&self) -> Paths {
        self.shared.lock().unwrap().paths.clone()
    }

    fn form(&self) -> Form {
        Form {
            host: self.host.clone(),
            port: self.port.clone(),
            ctx: self.ctx.clone(),
            vram: self.vram.clone(),
        }
    }

    fn push_log(&mut self, s: &str) {
        self.logs.push_back(s.to_string());
        while self.logs.len() > 4000 {
            self.logs.pop_front();
        }
        self.tail_skip = 0;
    }

    fn set_busy(&mut self, b: bool, msg: &str) {
        let mut g = self.shared.lock().unwrap();
        // 완료 시점에 세대를 바꿔 재시작 직전·도중 요청을 모두 무효화한다.
        if !b {
            g.invalidate_polls();
        }
        self.busy = b;
        self.busy_flag.store(b, Ordering::Relaxed);
        if !msg.is_empty() {
            self.status_label = msg.to_string();
        }
        g.wake = true;
    }

    fn displayed_input(&self, slot: usize) -> String {
        let value = self.slot_text(slot);
        if self.slot_of_focus() != Some(slot) {
            return value.to_owned();
        }
        let mut out = value.to_owned();
        let mut pos = self.caret[slot].min(utf16len(value));
        let cursor = if self.blink { "▏" } else { " " };
        splice_utf16(
            &mut out,
            pos..pos,
            &format!("{}{cursor}", self.marked[slot]),
            &mut pos,
        );
        out
    }

    fn slot_text(&self, s: usize) -> &str {
        match s {
            0 => &self.base,
            1 => &self.host,
            2 => &self.port,
            3 => &self.ctx,
            4 => &self.vram,
            5 => &self.req,
            7 => &self.hermes_path,
            8 => &self.p_filter.q,
            9 => &self.m_gpu,
            10 => &self.m_ram,
            11 => &self.m_drv,
            12 => &self.bench_flags,
            13 => &self.bench_gpu,
            14 => &self.bench_gpu_mode,
            15 => &self.bench_timeout,
            _ => &self.edit_buf,
        }
    }
    fn slot_text_mut(&mut self, s: usize) -> &mut String {
        match s {
            0 => &mut self.base,
            1 => &mut self.host,
            2 => &mut self.port,
            3 => &mut self.ctx,
            4 => &mut self.vram,
            5 => &mut self.req,
            7 => &mut self.hermes_path,
            8 => &mut self.p_filter.q,
            9 => &mut self.m_gpu,
            10 => &mut self.m_ram,
            11 => &mut self.m_drv,
            12 => &mut self.bench_flags,
            13 => &mut self.bench_gpu,
            14 => &mut self.bench_gpu_mode,
            15 => &mut self.bench_timeout,
            _ => &mut self.edit_buf,
        }
    }

    fn launch_hermes(&mut self) {
        match launch_hermes_proc(&self.hermes_path) {
            Ok(p) => self.push_log(&format!("[GUI] Hermes 실행 요청: {p}")),
            Err(e) => self.modal = Some(Modal::Note { text: e }),
        }
    }

    /// 이 PC 사양 재감지 (백그라운드 스레드 — 드라이버 상태 읽기만 하고 서버·엔진에 손대지 않는다).
    fn re_hw(&mut self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let d = hw::detect();
            let _ = tx.send(Ev::Hw(d));
        });
    }

    // ---------------- 동작 ----------------
    fn do_auto_path(&mut self) {
        match detect_basalt() {
            Some(p) => {
                self.base = p.to_string_lossy().into_owned();
                self.do_apply_path();
            }
            None => {
                self.modal = Some(Modal::Note {
                    text: "고정 위치에서 Basalt 설치(bin\\basalt.exe)를 찾지 못했어요.\n\
                           경로 입력창에 설치 폴더를 직접 입력하고 '적용'을 눌러주세요."
                        .into(),
                });
            }
        }
    }

    fn do_apply_path(&mut self) {
        if self.busy || self.scanning || self.bench_run.is_some() {
            return;
        }
        let raw = self
            .base
            .trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/']);
        let pb = PathBuf::from(raw);
        if !is_basalt_root(&pb) {
            self.modal = Some(Modal::Note {
                text: format!(
                    "Basalt 설치가 아니에요:\n{}\n\nbin\\basalt.exe가 있는 설치 폴더를 지정해주세요.",
                    pb.display()
                ),
            });
            return;
        }
        self.base = pb.to_string_lossy().into_owned();
        if self.paths().base == pb {
            save_setting("root", &self.base);
            self.push_log("[GUI] 현재 설치 경로를 확인했습니다.");
            return;
        }
        let paths = Paths::new(&pb);
        let (cfg, note) = load_config(&paths);
        let srv = cfg.get("server").cloned().unwrap_or(serde_json::json!({}));
        let eng = cfg.get("engine").cloned().unwrap_or(serde_json::json!({}));
        {
            let mut g = self.shared.lock().unwrap();
            g.invalidate_polls();
            g.paths = paths.clone();
            g.host = srv
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("127.0.0.1")
                .to_string();
            g.port = srv
                .get("port")
                .map(|p| p.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "8080".into());
            g.log_path = None;
            g.log_pos = 0;
        }
        save_setting("root", &paths.base.to_string_lossy());
        self.base = paths.base.to_string_lossy().into_owned();
        self.host = g_host(&srv);
        self.port = g_num(&srv, "port", "8080");
        self.ctx = g_num(&eng, "max-context", "");
        self.vram = g_num(&eng, "vram-reserve-mib", "");
        self.original = cfg.clone();
        self.cfg = cfg;
        self.rows = build_rows(&paths, &self.cfg);
        if let Some(n) = note {
            self.push_log(&format!("[GUI] {n}"));
        }
        self.push_log(&format!(
            "[GUI] Basalt 경로 적용: {}  (다음 실행 시에도 유지됨)",
            self.base
        ));
        self.deps_lines.clear();
        self.deps_msg = "설치 경로 변경됨 · 다시 검사하세요.".into();
        self.pending_good = None;
        // v1.3.0 rc2 P0-2: 설치를 옮기면 이전 설치의 복구 지점을 끌고 다니지 않는다.
        // 대신 새 설치의 복구 지점을 디스크에서 다시 읽는다 — A→B→A로 되돌아오면
        // A에서 확인됐던 정상본이 재실행 없이도 되살아난다 (없으면 None).
        // rc2 P3카드: 검증 후 로드 — 거부되면 사유를 로그에 남기고 기존 설정은 그대로다.
        let (lg, reject) = bench::load_recovery_report(&paths.base);
        self.last_good = lg;
        if let Some(lg) = &self.last_good {
            self.push_log(&format!("[GUI] 이 설치의 복구 지점 불러옴 · {}", lg.stamp()));
        }
        if let Some(e) = reject {
            self.push_log(&format!("[GUI] {e}"));
        }
        // v1.3.0 rc2 P0-a: 설치가 바뀌면 주석 동의는 무효 — 이전 설치에 대한 동의가 새
        // 설치의 주석 파일을 덮는 데 쓰여선 안 된다(제안서 '다른 설치' 수용 기준).
        self.strip_pending = None;
        self.strip_grant = None;
        self.bench_model = 0;
        self.p_target = 0;
        self.was_up = None;
        self.up = false;
        self.status_label = "확인 중…".into();
        self.shared.lock().unwrap().wake = true;
    }

    fn apply_hermes(&mut self) -> bool {
        let hp = self.hermes_path.trim().trim_matches('"').to_owned();
        if !hp.is_empty() && !is_hermes_dir(Path::new(&hp)) {
            self.modal = Some(Modal::Note {
                text: "hermes.exe가 있는 폴더를 선택하세요. 비워 두면 자동으로 찾습니다.".into(),
            });
            return false;
        }
        self.hermes_path = hp;
        save_setting("hermes", &self.hermes_path);
        self.push_log("[GUI] Hermes 경로를 저장했습니다.");
        true
    }

    fn save_cfg(&mut self, action: u8) -> Result<bool, String> {
        let paths = self.paths();
        if !is_basalt_root(&paths.base)
            || Path::new(self.base.trim().trim_matches('"')) != paths.base
        {
            return Err("먼저 Basalt 설치 경로를 확인하고 적용하세요.".into());
        }
        let updated = edited_config(&self.cfg, &self.rows, &self.form())?;
        // v1.3.0 P0-a/rc2: 원본에 `//` 주석이 있고 실제로 바꿀 내용이 있으면 저장 전
        // 동의를 받는다. 동의는 이 파일·이 내용·이 동작 1회뿐 — 취소·실패·경로 변경에서
        // 티켓이 폐기되므로 두 번째 저장·다른 설치는 매번 다시 동의받는다(P0-1 회귀 방지).
        // 동의하면 저장 직전 원본(주석 포함)이 백업된 뒤 저장된다(save_config가 무조건 백업).
        // v1.3.0 rc2 P3카드: 주석 검사 실패는 저장 중단. 실존 파일의 읽기 실패
        // (잠금·권한)는 주석 유무를 판단할 근거 자체가 없다. 없는 파일(NotFound)만
        // '주석 없음'으로 본다 — 생성 저장 경로이며 지울 주석이 없다.
        let raw_res = fs::read_to_string(&paths.config);
        let probe_failed = raw_res
            .as_ref()
            .err()
            .is_some_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        let raw = raw_res.ok();
        match decide_save_gate(
            self.strip_grant.as_ref(),
            &paths.config,
            action,
            &updated,
            &self.original,
            raw.as_deref(),
            probe_failed,
        ) {
            SaveGate::Abort => {
                return Err("설정 파일을 읽을 수 없어 주석 검사를 할 수 없습니다 — 저장을 중단합니다 (원본은 그대로예요).".into())
            }
            SaveGate::Ask => {
                self.strip_pending = Some(StripTicket {
                    file: paths.config.clone(),
                    content: updated.clone(),
                    action,
                });
                self.strip_grant = None;
                self.modal = Some(Modal::Confirm {
                    kind: ConfirmKind::SaveStrip,
                });
                return Ok(false);
            }
            SaveGate::Proceed => {
                // 1회용 티켓을 여기서 소비(취소 후 남은 낡은 티켓도 함께 폐기). 여기서
                // 소비된 뒤 저장이 실패하면 다음 저장은 다시 동의받는다.
                self.strip_grant = None;
            }
        }
        let changed = save_config(&paths, &self.original, &updated)?;
        self.original = updated.clone();
        self.cfg = updated;
        self.host = g_host(&self.cfg["server"]);
        self.port = g_num(&self.cfg["server"], "port", "8080");
        if !self.up {
            self.use_saved_endpoint();
        }
        Ok(changed)
    }

    fn use_saved_endpoint(&self) {
        let mut g = self.shared.lock().unwrap();
        g.host = g_host(&self.original["server"]);
        g.port = g_num(&self.original["server"], "port", "8080");
        g.invalidate_polls();
    }

    fn do_save_only(&mut self) {
        match self.save_cfg(1) {
            Ok(true) => self.push_log("[GUI] 설정 저장 완료 · 다음 서버 시작 시 적용됩니다."),
            Ok(false) => {
                if self.modal.is_none() {
                    self.push_log("[GUI] 변경된 설정이 없습니다.")
                }
            }
            Err(text) => self.modal = Some(Modal::Note { text }),
        }
    }

    fn confirm_ok(&mut self) {
        let Some(Modal::Confirm { kind }) = self.modal.take() else {
            return;
        };
        if self.busy {
            return;
        }
        // v1.2 3단계: 측정이 GPU를 사용하는 중이면 서버 시작/중지와 겹치게 두지 않는다.
        if self.bench_run.is_some() {
            self.modal = Some(Modal::Note {
                text: "로컬 측정이 진행 중이에요.\n\n측정은 엔진을 새로 띄워 GPU를 쓰기 때문에 서버 시작·중지와 겹치면 안 됩니다.\n측정을 마치거나 취소한 뒤 다시 시도하세요.".into(),
            });
            return;
        }
        // v1.3.0 P0-a/rc2: 주석 손실 동의 → 대기 중 티켓을 1회용 그랜트로 바꾸고 "원래
        // 동작"으로 재개한다(시작=Start, 재시작=Restart, 저장만=즉시 저장). 후보본처럼
        // 무조건 Start로 재개하면 재시작이 서버를 세우지 않는 시작이 되어 포트 충돌이 난다.
        // (이 분기는 시작/중지 판정보다 먼저 처리해야 재시작 오작동이 없다.)
        if matches!(kind, ConfirmKind::SaveStrip) {
            if let Some(t) = self.strip_pending.take() {
                self.strip_grant = Some(t.clone());
                match strip_resume_kind(t.action) {
                    Some(k) => self.modal = Some(Modal::Confirm { kind: k }),
                    None => self.do_save_only(),
                }
            }
            return;
        }
        // v1.3.0 rc2 P0-a: 복원 전 주석 고지의 동의 — 그랜트를 남기지 않고 이번 복원만
        // 바로 실행한다(복원 자체가 단일 동작이라 확인과 실행이 한 쌍).
        if matches!(kind, ConfirmKind::RestoreStrip) {
            let paths = self.paths();
            self.do_restore_last_good(&paths);
            return;
        }
        let (host, port, paths) = {
            let g = self.shared.lock().unwrap();
            (
                g.host.clone(),
                g.port.parse::<u16>().unwrap_or(0),
                g.paths.clone(),
            )
        };
        let start = !matches!(kind, ConfirmKind::Stop);
        let stop = !matches!(kind, ConfirmKind::Start);
        if start {
            // v1.3.0 rc2 P0-a: 시작(2)과 재시작(3)을 구분해 저장 — 동의 후 재개할 동작을
            // 티켓에 남기려면 이 구분이 저장 시점에 있어야 한다.
            if let Err(text) = self.save_cfg(save_action_for(&kind)) {
                self.modal = Some(Modal::Note { text });
                return;
            }
            // 주석 동의 게이트에서 중단됐으면 시작하지 않는다 (모달이 SaveStrip으로 대기)
            if matches!(
                self.modal,
                Some(Modal::Confirm {
                    kind: ConfirmKind::SaveStrip
                })
            ) {
                return;
            }
            // 방금 저장한 설정 — 이 시도 식별자·설치 경로·엔드포인트·기대 모델로
            // 준비 완료가 확인돼야 '마지막 정상 설정'으로 확정된다 (P0-2).
        }
        // 재검수(t_077b570a): attempt는 워커 통지(Finished/LaunchProof)에도
        // 실리는 1회용 식별자 — 시작·중지 전체에서 증가시켜 통지 세대 대조와
        // 티켓 바인딩에 쓴다.
        self.good_attempt += 1;
        self.active_attempt = self.good_attempt;
        let attempt = self.good_attempt;
        if start {
            self.pending_good = Some(PendingGood {
                attempt,
                base: paths.base.clone(),
                host: self.host.clone(),
                port: self.port.clone(),
                cfg: self.cfg.clone(),
                expects: expected_models(&self.cfg),
                set_at: win::now_unix(),
                launch: None,
                warned: false,
            });
        } else {
            self.pending_good = None;
        }
        let new_port = self.port.trim().parse::<u16>().unwrap_or(0);
        self.set_busy(
            true,
            match kind {
                ConfirmKind::Start => "시작 중…",
                ConfirmKind::Stop => "중지 중…",
                ConfirmKind::Restart => "재시작 중…",
                // SaveStrip/RestoreStrip은 위에서 반환되어 여기 도달하지 않지만 매치 완전성용
                ConfirmKind::SaveStrip => "",
                ConfirmKind::RestoreStrip => "",
            },
        );
        let tx = self.tx.clone();
        let shared = self.shared.clone();
        thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                if start && (!stop || new_port != port) && win::listener_pid(new_port).is_some() {
                    return Err(format!("포트 {new_port}가 이미 사용 중입니다."));
                }
                if stop {
                    stop_server(&paths, &host, port)?;
                    let _ = tx.send(Ev::LogAppend(vec!["[GUI] 서버 중지 완료".into()]));
                }
                if start {
                    let (lp, mut child) = start_server(&paths)?;
                    let mut g = shared.lock().unwrap();
                    g.log_path = Some(lp.clone());
                    g.log_pos = 0;
                    let _ = tx.send(Ev::LogReset(Some(lp)));
                    drop(g);
                    // 재검수(t_077b570a) P0: 이 대기 루프의 목적은 '포트 리스너
                    // 관측' 하나다. 모델 로딩은 포트가 열린 뒤 /status의 Loading
                    // 단계로 관측되므로(로딩 중에도 서버는 수신 중) 이 루프가
                    // 느린 로딩을 실패로 몰지 않는다. 반대로 소진은 포트
                    // 미개방 = 기동 실패다 — 예전처럼 Ok로 끝나면 실패한 기동이
                    // 복구 대기 티켓에 '성공'으로 남았다. 이제 소진은 명시적
                    // 실패로 끝내고(자식 정리) 티켓은 Finished(Err) 경로에서
                    // 폐기된다(복구 지점 미갱신).
                    let mut observed: Option<u32> = None;
                    for i in 0..120u64 {
                        let exit = child.try_wait().ok().flatten().map(|s| s.to_string());
                        if let Ok(Some(pid)) = win::checked_listener(new_port) {
                            observed = Some(pid);
                        }
                        match decide_port_wait(exit.as_deref(), observed, new_port, i + 1 < 120) {
                            PortWait::Wait => thread::sleep(Duration::from_millis(250)),
                            PortWait::Opened(pid) => {
                                let _ = tx.send(Ev::LaunchProof(
                                    attempt,
                                    LaunchProof { wrapper: child.id(), listener: pid },
                                ));
                                break;
                            }
                            PortWait::Failed(msg) => {
                                if exit.is_none() {
                                    // 뒤늦게 포트를 열 좀비 서버가 다음 시도를
                                    // 막지 못하게, 이번에는 내가 기동한 것만
                                    // 정리한다(남의 서버에는 손대지 않는다).
                                    if kill_tree(child.id()).is_err() {
                                        return Err(format!(
                                            "{msg} (참고: 시도한 프로세스 정리에도 실패했습니다 — 수동 확인이 필요합니다)"
                                        ));
                                    }
                                }
                                return Err(msg);
                            }
                        }
                    }
                }
                Ok(())
            })();
            let _ = tx.send(Ev::Finished(attempt, result));
        });
    }

    fn scan_deps(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.deps_msg = "검사 중…".into();
        save_setting("requirements", self.req.trim());
        let paths = self.paths();
        let reqf = req_file_of(&self.req, &paths);
        let venv = paths.venv_py.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let rep0 = scan_deps(&reqf, &venv);
            let _ = tx.send(Ev::Deps(rep0.summary, rep0.lines));
        });
    }

    fn install_deps(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.deps_msg = "설치 중…".into();
        let paths = self.paths();
        let reqf = req_file_of(&self.req, &paths);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let msgs = install_deps(&reqf, &paths);
            let _ = tx.send(Ev::LogAppend(msgs));
            let report = scan_deps(&reqf, &paths.venv_py);
            let _ = tx.send(Ev::Deps(report.summary, report.lines));
        });
    }

    fn open_base(&mut self) {
        let p = self.paths().base;
        open_in_explorer(&p);
    }

    fn open_logs(&mut self) {
        let p = self.paths().logs_dir;
        let _ = std::fs::create_dir_all(&p);
        open_in_explorer(&p);
    }

    fn toggle_row(&mut self, i: usize) {
        if let Some(r) = self.rows.get_mut(i) {
            r.enabled = !r.enabled;
        }
    }

    fn open_edit(&mut self, i: usize, alias_mode: bool, window: &mut Window) {
        let Some(r) = self.rows.get(i) else { return };
        let value = if alias_mode {
            r.alias.clone()
        } else {
            r.temp.clone()
        };
        self.edit_buf = value;
        let caret = utf16len(&self.edit_buf);
        self.caret[SLOT_MODAL] = caret;
        self.edit_error.clear();
        self.focus = None;
        self.marked[SLOT_MODAL].clear();
        self.modal = Some(Modal::EditRow { idx: i, alias_mode });
        let h = self.slot_handles[SLOT_MODAL].clone();
        window.focus(&h);
    }

    fn commit_edit(&mut self) {
        let value = self.edit_buf.trim().to_string();
        match self.modal.clone() {
            Some(Modal::CfgEdit { path, .. }) => {
                if let Err(e) = validate_option(&path, &value) {
                    self.edit_error = e;
                    return;
                }
                apply_cfg_edit(&mut self.cfg, &path, &value);
            }
            Some(Modal::EditRow { idx, alias_mode }) => {
                if alias_mode {
                    if value.is_empty() {
                        self.edit_error = "별칭을 입력하세요.".into();
                        return;
                    }
                    self.rows[idx].alias = value.clone();
                } else {
                    if let Err(e) = temperature(&value) {
                        self.edit_error = e;
                        return;
                    }
                    self.rows[idx].temp = value.clone();
                }
            }
            Some(Modal::PresetSave) => {
                if value.is_empty() {
                    self.edit_error = "프리셋 이름을 입력하세요.".into();
                    return;
                }
                self.save_personal_draft(&value);
                return;
            }
            _ => return,
        }
        self.modal = None;
        self.marked[SLOT_MODAL].clear();
    }

    fn open_cfg_edit(&mut self, path: &str, label: &str, window: &mut Window) {
        self.edit_buf = cfg_get_path(&self.cfg, path);
        let caret = utf16len(&self.edit_buf);
        self.caret[SLOT_MODAL] = caret;
        self.edit_error.clear();
        self.focus = None;
        self.marked[SLOT_MODAL].clear();
        self.modal = Some(Modal::CfgEdit {
            path: path.to_string(),
            label: label.to_string(),
        });
        let h = self.slot_handles[SLOT_MODAL].clone();
        window.focus(&h);
    }

    fn toggle_cfg_bool(&mut self, path: &str) {
        let on = cfg_get_path(&self.cfg, path) == "true";
        let next = if on {
            "false"
        } else if cfg_get_path(&self.cfg, path) == "false" {
            ""
        } else {
            "true"
        };
        apply_cfg_edit(&mut self.cfg, path, next);
    }

    // ---------------- v1.2 프리셋 ----------------
    fn all_presets(&self) -> Vec<Preset> {
        self.personal
            .iter()
            .chain(self.catalog.iter())
            .cloned()
            .collect()
    }

    fn find_preset(&self, code: &str) -> Option<Preset> {
        self.personal
            .iter()
            .chain(self.catalog.iter())
            .find(|p| p.code == code)
            .cloned()
    }

    fn default_target(&self, p: &Preset) -> usize {
        if !p.pack.is_empty() {
            if let Some(i) = self
                .rows
                .iter()
                .position(|r| base_name(&r.path).to_lowercase() == p.pack.to_lowercase())
            {
                return i;
            }
        }
        self.rows.iter().position(|r| r.enabled).unwrap_or(0)
    }

    fn dedup_code(&self, code: String) -> String {
        let exists = |c: &str| {
            self.personal
                .iter()
                .chain(self.catalog.iter())
                .any(|x| x.code == c)
        };
        if !exists(&code) {
            return code;
        }
        for i in 2.. {
            let c = format!("{code}-{i}");
            if !exists(&c) {
                return c;
            }
        }
        unreachable!()
    }

    fn persist_personal(&mut self) {
        let store = presets::PersonalStore {
            presets: self.personal.clone(),
            favorites: self.favorites.clone(),
        };
        if let Err(e) = presets::save_personal(&personal_dir(), &store) {
            self.push_log(&format!("[GUI] {e}"));
        }
    }

    fn toggle_fav(&mut self, code: &str) {
        if let Some(i) = self.favorites.iter().position(|c| c == code) {
            self.favorites.remove(i);
        } else if self.find_preset(code).is_some() {
            self.favorites.push(code.to_string());
        }
        self.persist_personal();
    }

    fn clone_preset(&mut self, code: &str) {
        let Some(p) = self.find_preset(code) else {
            return;
        };
        let mut np = p.clone();
        np.title = format!("{} (복사)", p.title.chars().take(55).collect::<String>());
        np.kind = presets::KIND_PERSONAL.to_string();
        np.personal = true;
        np.code = self.dedup_code(format!("copy-{}", code));
        self.personal.insert(0, np);
        self.persist_personal();
        self.push_log("[GUI] 프리셋을 개인 프리셋으로 복제했습니다.");
    }

    fn open_preset_apply(&mut self, code: String) {
        if self.rows.is_empty() {
            self.modal = Some(Modal::Note {
                text: "모델 목록이 비어 있어요.\n\n'경로 및 패키지'에서 Basalt 경로와 models 폴더를 확인해주세요.".into(),
            });
            return;
        }
        let t = self
            .find_preset(&code)
            .map(|p| self.default_target(&p))
            .unwrap_or(0);
        self.p_target = t;
        self.modal = Some(Modal::PresetApply { code, target: t });
    }

    fn apply_preset_now(&mut self, code: &str, target: usize) {
        let Some(p) = self.find_preset(code) else {
            return;
        };
        let plan = {
            let Some(row) = self.rows.get(target) else {
                return;
            };
            presets::plan_apply(
                &p,
                &self.cfg,
                &row.path,
                row.entry.as_ref(),
                row.enabled,
                &row.temp,
            )
        };
        match presets::apply_plan(&plan, &mut self.rows, target) {
            Ok(()) => {
                self.p_target = target;
                self.modal = None;
                self.push_log(&format!(
                    "[GUI] 프리셋 '{}'를 편집 초안에 반영했습니다 — '설정 저장' 전까지는 파일에 쓰지 않습니다.",
                    p.title
                ));
            }
            Err(e) => self.modal = Some(Modal::Note { text: e }),
        }
    }

    fn open_personal_save(&mut self, window: &mut Window) {
        if self.rows.is_empty() {
            self.modal = Some(Modal::Note {
                text: "저장할 모델 초안이 없어요. 모델을 먼저 선택하세요.".into(),
            });
            return;
        }
        self.edit_buf = String::new();
        self.edit_error.clear();
        self.caret[SLOT_MODAL] = 0;
        self.marked[SLOT_MODAL].clear();
        if !self.rows.get(self.p_target).is_some_and(|r| r.enabled) {
            self.p_target = self.rows.iter().position(|r| r.enabled).unwrap_or(0);
        }
        self.modal = Some(Modal::PresetSave);
        let h = self.slot_handles[SLOT_MODAL].clone();
        window.focus(&h);
    }

    fn save_personal_draft(&mut self, name: &str) {
        if self.rows.is_empty() {
            self.modal = None;
            return;
        }
        let t = self.p_target.min(self.rows.len() - 1);
        let row = &self.rows[t];
        let mut entry = row
            .entry
            .clone()
            .unwrap_or_else(|| serde_json::json!({"gpu": "0"}));
        entry["model"] = serde_json::json!(row.path);
        let mut p = match presets::capture_personal(name, &self.cfg, &entry, &row.temp) {
            Ok(p) => p,
            Err(e) => {
                self.edit_error = e;
                return;
            }
        };
        p.code = self.dedup_code(p.code);
        self.personal.insert(0, p.clone());
        self.persist_personal();
        self.modal = None;
        self.push_log(&format!(
            "[GUI] 개인 프리셋 '{}'을(를) 개인 프리셋 파일에만 저장했습니다 (서버 설정 파일은 그대로입니다).",
            p.title
        ));
    }

    fn export_personal(&mut self) {
        if self.personal.is_empty() {
            self.modal = Some(Modal::Note {
                text: "내보낼 개인 프리셋이 없어요.\n\n프리셋 패널에서 '개인 저장'으로 초안을 저장한 뒤 내보내세요.".into(),
            });
            return;
        }
        let dir = personal_dir().join("preset-export");
        let mut n = 0usize;
        let mut err = String::new();
        for p in self.personal.clone() {
            match presets::export_preset(&dir, &p) {
                Ok(_) => n += 1,
                Err(e) => err = e,
            }
        }
        if n == 0 {
            self.modal = Some(Modal::Note {
                text: format!("내보내기 실패: {err}"),
            });
            return;
        }
        self.push_log(&format!(
            "[GUI] 개인 프리셋 {n}개를 내보냈습니다: {}",
            dir.display()
        ));
        open_in_explorer(&dir);
    }

    fn import_personal(&mut self, folder: &str) {
        let (ok, bad) = presets::import_dir(Path::new(folder));
        let mut n = 0usize;
        for mut p in ok {
            p.code = self.dedup_code(p.code);
            self.personal.insert(0, p);
            n += 1;
        }
        if n > 0 {
            self.persist_personal();
        }
        self.push_log(&format!(
            "[GUI] 프리셋 가져오기: {n}개 추가 · {b}개 건너뜀",
            b = bad.len()
        ));
        for b in bad.iter().take(5) {
            self.push_log(&format!("[GUI] 가져오기 건너뜀: {b}"));
        }
    }

    // ---------------- v1.2 백업 복원 ----------------
    fn open_restore(&mut self) {
        if self.busy {
            return;
        }
        let b = list_backups(&self.paths());
        if b.is_empty() {
            self.modal = Some(Modal::Note {
                text: "백업이 없어요.\n\n이 GUI에서 설정을 저장할 때 이전 설정이 자동으로 백업으로 남습니다.".into(),
            });
            return;
        }
        self.backups = b;
        self.reset_restore_view();
        self.modal = Some(Modal::Restore { sel: 0 });
    }

    /// rc2 P1-2 재검증: 복원 모달의 보조 상태를 한 곳에서 초기화한다. 닫기(버튼/Esc)
    /// 이후 A/B 마크·'전체 보기'·보관 안내가 다음 열림까지 남으면 이전 결과가
    /// 현재 결과처럼 보인다(스킬 규약: 이벤트 후 상태 초기화).
    fn reset_restore_view(&mut self) {
        self.bak_a = None;
        self.bak_b = None;
        self.bak_all = false;
        self.kept_note = None;
    }

    fn restore_now(&mut self, sel: usize) {
        let Some(bpath) = self.backups.get(sel).cloned() else {
            return;
        };
        let name = bpath
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let paths = self.paths();
        match restore_backup(&paths, &self.original, &bpath) {
            Ok(()) => {
                let (cfg, note) = load_config(&paths);
                self.original = cfg.clone();
                self.cfg = cfg;
                self.rows = build_rows(&paths, &self.cfg);
                self.host = g_host(&self.cfg["server"]);
                self.port = g_num(&self.cfg["server"], "port", "8080");
                self.ctx = g_num(&self.cfg["engine"], "max-context", "");
                self.vram = g_num(&self.cfg["engine"], "vram-reserve-mib", "");
                if let Some(n) = note {
                    self.push_log(&format!("[GUI] {n}"));
                }
                self.modal = None;
                self.push_log(&format!("[GUI] 백업 복원 완료: {name}  (복원 전 설정도 백업으로 남겼습니다 · 재시작 시 적용)"));
            }
            Err(e) => self.modal = Some(Modal::Note { text: e }),
        }
    }

    /// v1.3.0: GUI 백업을 보관함(personal_dir()/kept)으로 이동한다. 삭제는 하지 않는다.
    fn archive_now(&mut self, idx: usize) {
        let Some(bpath) = self.backups.get(idx).cloned() else {
            self.modal = Some(Modal::Restore { sel: 0 });
            return;
        };
        let name = bpath
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let kept = basalt::personal_dir().join("kept");
        let paths = self.paths();
        self.kept_note = match move_to_kept(&kept, &bpath) {
            Ok(()) => {
                self.push_log(&format!("[GUI] 백업 보관함 이동: {name}"));
                Some(format!("보관함으로 옮겼어요: {}", kept.display()))
            }
            Err(e) => Some(format!("{e} — 원본 백업은 그대로 두었어요.")),
        };
        self.backups = list_backups(&paths);
        self.bak_a = None;
        self.bak_b = None;
        // rc2 P1-2카드: 선택 상태를 0으로 초기화하지 않는다. 목록이 하나 줄었으니
        // 조작 지점 근처의 유효 인덱스로 커서를 남긴다.
        let sel = if self.backups.is_empty() {
            0
        } else {
            idx.min(self.backups.len() - 1)
        };
        self.modal = Some(Modal::Restore { sel });
    }

    // ---------------- v1.2 3단계: 로컬 측정 · 자동 최적화 · 복구 ----------------

    fn bench_hist_path() -> std::path::PathBuf {
        basalt::personal_dir().join("bench-history.json")
    }

    /// 측정 실행. 엔진을 새로 띄워 GPU를 쓰므로 서버 응답 중/백그라운드 작업 중에는
    /// 절대 시작하지 않는다 (운영 서버와 겹치는 일이 없게 — 사용자가 먼저 서버를 중지해야 함).
    /// 자식 프로세스는 '지금 이 클릭'이 만든 것 하나만 겨냥한다(PID 기록 후 트리 킬).
    fn run_bench(&mut self) {
        if self.bench_run.is_some() {
            self.bench_out = "이미 측정이 진행 중이에요.".into();
            return;
        }
        if self.busy {
            self.bench_out =
                "다른 GUI 작업(서버 시작/중지)이 진행 중이에요 — 끝난 뒤 실행하세요.".into();
            return;
        }
        let tool = if self.bench_tool == 1 {
            bench::TOOL_PROBE
        } else {
            bench::TOOL_BENCH
        };
        let model_rel = match self.rows.get(self.bench_model) {
            Some(r) => r.path.clone(),
            None => {
                self.bench_out = "모델 목록이 비어 있어요 — 먼저 모델 팩을 추가하세요.".into();
                return;
            }
        };
        let paths = self.paths();
        let job = match bench::validate_job(
            &paths,
            &basalt::personal_dir(),
            tool,
            &model_rel,
            &self.bench_gpu,
            &self.bench_gpu_mode,
            &self.bench_flags,
            &self.bench_timeout,
        ) {
            Ok(j) => j,
            Err(e) => {
                self.bench_out = format!("측정을 시작할 수 없어요\n\n{e}");
                return;
            }
        };
        let active_port = self.shared.lock().unwrap().port.parse().unwrap_or(0);
        let saved_port = g_num(&self.original["server"], "port", "8080")
            .parse()
            .unwrap_or(0);
        for port in [active_port, saved_port] {
            match win::checked_listener(port) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    self.bench_out =
                        format!("포트 {port} 사용 중 · 서버가 완전히 중지된 뒤 측정하세요.");
                    return;
                }
                Err(e) => {
                    self.bench_out = e;
                    return;
                }
            }
        }
        if let Err(e) = bench::guard_server_busy(
            self.up || self.was_up != Some(false) || self.pending_good.is_some(),
            self.busy,
        ) {
            self.bench_out = e;
            return;
        }
        self.bench_lines = 0;
        self.bench_pid = 0;
        self.bench_out = format!(
            "{} 준비 · 대상: {}\n명령: {}\n(모델 로딩에 몇 분 걸릴 수 있어요 — 로그에 진행이 표시됩니다)\n\n",
            if tool == bench::TOOL_PROBE { "basalt-probe" } else { "basalt-bench" },
            job.model_name,
            job.args_display.join(" ")
        );
        let tx = self.btx.clone();
        let hw = bench::device_key(
            self.hw.as_ref().map(|h| &h.spec),
            job.gpu.as_deref().unwrap_or("0"),
        );
        self.bench_run = Some(bench::start(&job, hw, tx));
        self.push_log(&format!(
            "[GUI] 로컬 측정 시작: {} · {}",
            tool, job.model_name
        ));
    }

    fn cancel_bench(&mut self) {
        if let Some(f) = &self.bench_run {
            f.store(true, Ordering::Relaxed);
            self.bench_out
                .push_str("[GUI] 취소 요청 — 방금 시작한 측정 프로세스만 종료합니다…\n");
        }
    }

    /// probe 제안을 편집 초안 self.cfg에만 반영한다. 파일 저장은 하지 않는다 —
    /// '설정 저장'을 눌러야 디스크에 간다. 최악의 경우 '마지막 정상 설정 복원'으로 되돌린다.
    fn apply_optimize(&mut self) {
        let sugg = match &self.modal {
            Some(Modal::Optimize { sugg }) => sugg.clone(),
            _ => return,
        };
        self.modal = None;
        let n = bench::apply_suggestions(&mut self.cfg, &sugg);
        if n == 0 {
            self.push_log("[GUI] 반영할 제안이 없어요 (또는 현재 값과 같아요).");
        } else {
            self.push_log(&format!(
                "[GUI] 최적화 제안 {n}건을 편집 초안에 반영했습니다 (저장 전) · '설정 저장' 후 서버 재시작부터 적용 · 잘못되면 '마지막 정상 설정 복원'을 쓰세요"
            ));
        }
    }

    /// '마지막 정상 설정' 복귀. 정상 경로는 save_config(외부 변경 감지 + 자동 백업)를 타고,
    /// 디스크 파일이 파손돼 save_config가 원천 거절되는 상황에서는 recover_corrupted로
    /// 긴급 복귀한다(파손 파일은 .broken-...로 보존, 삭제 없음).
    /// v1.3.0 rc2 P0-a: 복원 게이트. 후보본은 파손 여부만 갈랐을 뿐, 주석 있는 현재 파일을
    /// 재직렬화 내용으로 무고지 덮어 저장 동의 게이트를 우회했다. 지금은 파일이 주석 있는
    /// 정상본이고 복원이 실제로 내용을 바꿀 때만 고지 모달을 먼저 띄운다(동의 → 실행).
    fn restore_last_good(&mut self) {
        let Some(lg) = self.last_good.clone() else {
            self.modal = None;
            return;
        };
        self.modal = None;
        let paths = self.paths();
        let raw = fs::read_to_string(&paths.config).ok();
        let (disk, derr) = load_config(&paths);
        if restore_strip_warn(
            &lg.value,
            basalt::is_corrupted(&paths),
            derr.is_none().then_some(&disk),
            raw.as_deref(),
        ) {
            self.modal = Some(Modal::Confirm {
                kind: ConfirmKind::RestoreStrip,
            });
            return;
        }
        self.do_restore_last_good(&paths);
    }

    /// 고지(또는 고지 불필요 판정)를 통과한 뒤의 실제 복원.
    fn do_restore_last_good(&mut self, paths: &Paths) {
        let Some(lg) = self.last_good.clone() else {
            return;
        };
        let res = if basalt::is_corrupted(paths) {
            basalt::recover_corrupted(paths, &lg.value).map(Some)
        } else {
            save_config(paths, &self.original, &lg.value).map(|_| None)
        };
        match res {
            Ok(kept) => {
                self.original = lg.value.clone();
                self.cfg = lg.value.clone();
                self.rows = build_rows(&paths, &self.cfg);
                self.host = g_host(&self.cfg["server"]);
                self.port = g_num(&self.cfg["server"], "port", "8080");
                self.ctx = g_num(&self.cfg["engine"], "max-context", "");
                self.vram = g_num(&self.cfg["engine"], "vram-reserve-mib", "");
                let msg = match kept {
                    Some(k) if !k.is_empty() => format!(
                        "파손된 설정을 {k}로 보존(삭제 없음)하고 마지막 정상 설정으로 되돌렸습니다. 서버 재시작부터 적용됩니다."
                    ),
                    _ => "마지막 정상 설정으로 되돌렸습니다 (현재 설정은 백업으로 남겼습니다). 서버 재시작부터 적용됩니다.".to_string(),
                };
                self.push_log(&format!("[GUI] {msg}"));
                self.modal = Some(Modal::Note { text: msg });
            }
            Err(e) => {
                self.modal = Some(Modal::Note {
                    text: format!("복원 실패\n\n{e}"),
                });
            }
        }
    }

    fn open_bench_logs(&mut self) {
        let dir = basalt::personal_dir().join("bench-logs");
        let _ = std::fs::create_dir_all(&dir);
        open_in_explorer(&dir);
    }

    /// 최근 성공한 probe 이력에서 제안 목록을 꺼낸다 (최신 probe 성공 1건).
    fn open_optimize_modal(&mut self) {
        let Some(row) = self.rows.get(self.bench_model) else {
            return;
        };
        let model = base_name(&row.path);
        let gpu = self.bench_gpu.trim();
        let key = bench::device_key(
            self.hw.as_ref().map(|h| &h.spec),
            if gpu.is_empty() { "0" } else { gpu },
        );
        let e = self.bench_hist.iter().rev().find(|e| {
            e.ok()
                && e.tool == bench::TOOL_PROBE
                && !e.suggestions.is_empty()
                && e.model.eq_ignore_ascii_case(model)
                && !key.is_empty()
                && e.gpu == key
        });
        match e {
            Some(e) => {
                let sugg = e.suggestions.clone();
                self.modal = Some(Modal::Optimize { sugg });
            }
            None => {
                self.bench_out = "선택한 모델과 같은 PC·GPU에서 확인된 probe 제안이 없습니다. 자동 감지 결과와 측정 이력을 확인하세요.".into();
            }
        }
    }

    /// Windows 기본 폴더 선택 대화상자(PowerShell) — 결과 채널은 tick()에서 줍는다.
    fn pick_folder(&mut self, desc: &str, import: bool) {
        if self.pick_pending {
            return;
        }
        let (ptx, prx) = std::sync::mpsc::channel();
        self.pick_rx = Some(prx);
        self.pick_pending = true;
        self.pick_import = import;
        let desc = desc.replace('\'', "''");
        thread::spawn(move || {
            use std::os::windows::process::CommandExt as _;
            let ps = format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description='{desc}'; if($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK){{[Console]::Out.Write($d.SelectedPath)}}");
            let out = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", &ps])
                .creation_flags(0x08000000)
                .output();
            let s = match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                Err(_) => String::new(),
            };
            let _ = ptx.send(s);
        });
    }

    fn start_hermes_pick(&mut self) {
        self.pick_folder("Hermes 설정 폴더 선택", false);
    }

    fn slot_of_focus(&self) -> Option<usize> {
        if matches!(
            self.modal,
            Some(Modal::EditRow { .. }) | Some(Modal::CfgEdit { .. }) | Some(Modal::PresetSave)
        ) {
            return Some(SLOT_MODAL);
        }
        if self.modal.is_some() {
            return None;
        }
        match self.focus {
            Some(Field::Base) => Some(0),
            Some(Field::Host) => Some(1),
            Some(Field::Port) => Some(2),
            Some(Field::Ctx) => Some(3),
            Some(Field::Vram) => Some(4),
            Some(Field::Req) => Some(5),
            Some(Field::Hermes) => Some(7),
            Some(Field::Preset) => Some(8),
            Some(Field::ManualGpu) => Some(9),
            Some(Field::ManualRam) => Some(10),
            Some(Field::ManualDriver) => Some(11),
            Some(Field::BenchFlags) => Some(12),
            Some(Field::BenchGpu) => Some(13),
            Some(Field::BenchGpuMode) => Some(14),
            Some(Field::BenchTimeout) => Some(15),
            None => None,
        }
    }

    fn focus_slot(&mut self, slot: usize, window: &mut Window) {
        self.focus = match slot {
            0 => Some(Field::Base),
            1 => Some(Field::Host),
            2 => Some(Field::Port),
            3 => Some(Field::Ctx),
            4 => Some(Field::Vram),
            5 => Some(Field::Req),
            7 => Some(Field::Hermes),
            8 => Some(Field::Preset),
            9 => Some(Field::ManualGpu),
            10 => Some(Field::ManualRam),
            11 => Some(Field::ManualDriver),
            12 => Some(Field::BenchFlags),
            13 => Some(Field::BenchGpu),
            14 => Some(Field::BenchGpuMode),
            15 => Some(Field::BenchTimeout),
            _ => self.focus,
        };
        self.caret[slot] = utf16len(self.slot_text(slot));
        if let Some(h) = self.slot_handles.get(slot) {
            let h = h.clone();
            window.focus(&h);
        }
    }

    // ---------------- 키보드 (v1.1: 문자 입력은 handle_input 경로가 담당,
    // 여기서는 Esc/Enter(확인)/Tab(이동)/Ctrl+V(붙여넣기)만 처리) ----------------
    fn handle_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut App) {
        if ks.modifiers.control || ks.modifiers.platform {
            if ks.key == "v" {
                let Some(slot) = self.slot_of_focus() else {
                    return;
                };
                if let Some(t) = cx
                    .read_from_clipboard()
                    .and_then(|i| i.text().map(|t| t.to_string()))
                {
                    let clean: String = t.chars().filter(|c| !c.is_control()).collect();
                    if clean.is_empty() {
                        return;
                    }
                    let mut caret = self.caret[slot].min(utf16len(self.slot_text(slot)));
                    let mut s = self.slot_text(slot).to_string();
                    splice_utf16(&mut s, caret..caret, &clean, &mut caret);
                    self.caret[slot] = caret;
                    *self.slot_text_mut(slot) = s;
                }
            }
            return;
        }
        // Esc는 항상 최우선: 모달 닫기 → 포커스 해제
        if ks.key == "escape" {
            if self.modal.is_some() {
                // v1.3.0 rc2 P0-a: 확인 모달 취소는 대기/발급된 주석 동의도 폐기한다 —
                // 취소된 동의가 다음 저장에 몰래 쓰이는 경로 차단(수용 기준 '취소 시 폐기').
                if matches!(self.modal, Some(Modal::Confirm { .. })) {
                    self.strip_pending = None;
                    self.strip_grant = None;
                }
                // rc2 P1-2 재검증: 복원/보관 모달을 Esc로 닫으면 비교 선택·
                // '전체 보기'·보관 안내도 함께 정리(버튼 닫기와 동일 초기화).
                if matches!(self.modal, Some(Modal::Restore { .. }) | Some(Modal::Archive { .. })) {
                    self.reset_restore_view();
                }
                self.modal = None;
                self.marked.iter_mut().for_each(|m| m.clear());
                window.blur();
                self.focus = None;
                return;
            }
            if self.filter_menu.take().is_some() {
                return;
            }
            if self.focus.take().is_some() {
                window.blur();
            }
            return;
        }
        if matches!(ks.key.as_str(), "enter" | "return") {
            match &self.modal {
                Some(Modal::EditRow { .. } | Modal::CfgEdit { .. } | Modal::PresetSave) => {
                    self.commit_edit()
                }
                Some(Modal::Confirm { .. }) => self.confirm_ok(),
                Some(Modal::Note { .. } | Modal::RawLog { .. }) => self.modal = None,
                Some(Modal::PresetDetail { .. }) => self.modal = None,
                Some(Modal::PresetApply { code, target }) => {
                    let (c, t) = (code.clone(), *target);
                    self.apply_preset_now(&c, t);
                }
                Some(Modal::Restore { sel }) => {
                    let s = *sel;
                    self.restore_now(s);
                }
                // v1.2 3단계: 제안 초안 반영 / 마지막 정상 설정 복원 (모두 확인 모달 경유)
                Some(Modal::Optimize { .. }) => self.apply_optimize(),
                Some(Modal::LastGoodRestore) => self.restore_last_good(),
                Some(Modal::Archive { idx }) => {
                    let i = *idx;
                    self.archive_now(i);
                }
                None => match self.focus {
                    Some(Field::Base) => self.do_apply_path(),
                    Some(Field::Hermes) => {
                        self.apply_hermes();
                    }
                    Some(Field::Req) => self.scan_deps(),
                    _ => {}
                },
            }
            return;
        }
        if self.slot_of_focus().is_some() {
            if ks.key == "tab" && self.modal.is_none() {
                let mut order: Vec<usize> = if self.tools_open {
                    vec![1, 2, 3, 4, 0, 7, 5]
                } else {
                    vec![1, 2, 3, 4]
                };
                if self.preset_open {
                    order.push(8);
                }
                if self.hw_open && self.hw_manual {
                    order.extend([9, 10, 11]);
                }
                if self.bench_open {
                    order.extend([12, 13, 14, 15]);
                }
                let cur = self.slot_of_focus().unwrap();
                let pos = order.iter().position(|&s| s == cur).unwrap_or(0);
                let step = if ks.modifiers.shift {
                    order.len() - 1
                } else {
                    1
                };
                self.focus_slot(order[(pos + step) % order.len()], window);
                return;
            }
            // v1.1 수정: 백스페이스/딜리트/화살표는 WM_CHAR로 오지 않아
            // 여기서 직접 처리해야 한다 (기존엔 여기서 전부 삼켜졌음).
            let slot = self.slot_of_focus().unwrap_or(0);
            if matches!(
                ks.key.as_str(),
                "backspace" | "delete" | "left" | "right" | "home" | "end"
            ) {
                if matches!(ks.key.as_str(), "backspace" | "delete")
                    && !self.marked[slot].is_empty()
                {
                    self.marked[slot].clear();
                    return;
                }
                let len = utf16len(self.slot_text(slot));
                let mut caret = self.caret[slot].min(len);
                match ks.key.as_str() {
                    "backspace" if caret > 0 => {
                        let mut s = self.slot_text(slot).to_string();
                        splice_utf16(&mut s, caret - 1..caret, "", &mut caret);
                        *self.slot_text_mut(slot) = s;
                    }
                    "delete" if caret < len => {
                        let mut s = self.slot_text(slot).to_string();
                        splice_utf16(&mut s, caret..caret + 1, "", &mut caret);
                        *self.slot_text_mut(slot) = s;
                    }
                    "left" | "right" => {
                        let units: Vec<_> = self.slot_text(slot).encode_utf16().collect();
                        let left = ks.key == "left";
                        caret = if left {
                            caret.saturating_sub(1)
                        } else {
                            (caret + 1).min(len)
                        };
                        if caret < len && (0xdc00..=0xdfff).contains(&units[caret]) {
                            if left {
                                caret = caret.saturating_sub(1);
                            } else {
                                caret += 1;
                            }
                        }
                    }
                    "home" => caret = 0,
                    "end" => caret = len,
                    _ => {}
                }
                self.caret[slot] = caret;
                return;
            }
        }
    }

    // ---------------- 틱 ----------------
    fn tick(&mut self) -> bool {
        let mut changed = self.focus.is_some() || self.modal.is_some() || self.pick_pending;
        self.tick_n = self.tick_n.wrapping_add(1);
        self.blink = self.tick_n % 5 < 3;
        // '폴더…' 대화상자 결과 수신 (대화로가 닫히면 채널이 닫힌다)
        if self.pick_pending {
            let done = match self.pick_rx.as_ref().map(|rx| rx.try_recv()) {
                None => true,
                Some(Ok(s)) => {
                    let import = self.pick_import;
                    self.pick_import = false;
                    if s.is_empty() {
                        self.push_log(if import {
                            "[GUI] 가져올 폴더 선택 취소됨"
                        } else {
                            "[GUI] Hermes 폴더 선택 취소됨"
                        });
                    } else if import {
                        self.import_personal(&s);
                    } else {
                        self.hermes_path = s.clone();
                        self.apply_hermes();
                    }
                    true
                }
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => true,
                Some(Err(_)) => false,
            };
            if done {
                self.pick_pending = false;
                self.pick_rx = None;
            }
        }
        // v1.2 3단계: 측정 워커 이벤트 (로그 스트림 / 시작 / 종료) — 모든 분기에서 소진
        while let Ok(ev) = self.brx.try_recv() {
            changed = true;
            match ev {
                bench::Event::Started { pid } => {
                    self.bench_pid = pid;
                    self.bench_out
                        .push_str(&format!("[프로세스 시작 · PID {pid}]\n"));
                }
                bench::Event::Lines(ls) => {
                    for l in ls {
                        self.bench_lines += 1;
                        self.bench_out.push_str(&l);
                        self.bench_out.push('\n');
                    }
                    // 출력 창 상한: 오래된 줄은 버리되 총 줄수는 유지한다.
                    let over = self.bench_out.chars().count() as i64 - 20_000;
                    if over > 0 {
                        let cut = self
                            .bench_out
                            .char_indices()
                            .nth(over as usize)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        self.bench_out.drain(..cut);
                        self.bench_out.insert_str(0, "…(오래된 줄 숨김)…\n");
                    }
                }
                bench::Event::Done(r) => {
                    self.bench_run = None;
                    self.bench_pid = 0;
                    let entry = bench::Entry::from_result(&r);
                    let line = if matches!(r.outcome, bench::Outcome::Ok) {
                        let summary = entry.decode_summary().unwrap_or_else(|| {
                            if r.parsed.raw_only() {
                                "실행 완료 · 인식한 지표 없음. 원시 로그 보기에서 확인하세요."
                                    .into()
                            } else {
                                "제안 확인 가능".into()
                            }
                        });
                        format!("성공 · {:.1}초 · {summary}", r.secs)
                    } else {
                        r.outcome.label().to_string()
                    };
                    self.bench_out.push_str(&format!("\n=== {line} ===\n"));
                    match bench::add_history(&Self::bench_hist_path(), entry) {
                        Ok(h) => self.bench_hist = h,
                        Err(e) => self.push_log(&format!("[GUI] 실측 이력 저장 실패: {e}")),
                    }
                    self.push_log(&format!("[GUI] 로컬 측정 종료: {line}"));
                }
            }
        }
        while let Ok(ev) = self.rx.try_recv() {
            if !self.shared.lock().unwrap().accepts(&ev, self.busy) {
                continue;
            }
            changed = true;
            // P0-2: Ready 응답을 기다리지 않고 지나가는 이벤트에서도 대기 만료를
            // 확인한다 — 서버가 아예 응답하지 않는 시도가 무기한 남지 않는다.
            let good_expired = self
                .pending_good
                .as_ref()
                .is_some_and(|pg| win::now_unix() - pg.set_at > GOOD_WAIT_TTL);
            if good_expired {
                if let Some(pg) = self.pending_good.take() {
                    self.push_log(&format!(
                        "[GUI] 시도 #{}: 복구 지점 대기 시간 초과 — 기존 복구 지점 유지",
                        pg.attempt
                    ));
                }
            }
            match ev {
                Ev::Status(PollKey { host, port, .. }, Some(d)) => {
                    let now = win::now_unix();
                    let s = status::parse_status_value(&d, true);
                    // 서버/모델이 바뀌면 이전 그래프·경고·진행률 표본을 초기화한다.
                    let key = format!("{host}:{port}|{}", s.model);
                    if key != self.watch_key {
                        self.watch_key = key;
                        // rc2 P1-1 재검증: 후보본은 이 경로에서 load_started를
                        // 안 비워 Loading(A)→Loading(B) 직행 시 경과 시간이
                        // 새 모델로 이어졌다. 묶음 소거로 회귀 방지.
                        purge_session_state(
                            &mut self.load_trace,
                            &mut self.load_prog,
                            &mut self.load_started,
                            &mut self.slots,
                            &mut self.slots_err,
                            &mut self.gpu_trend,
                            &mut self.cpu_trend,
                            true,
                        );
                    }
                    self.status_label = s.phase.label();
                    self.last_ok_at = now;
                    self.snap = Some(s.clone());
                    match &s.phase {
                        status::Phase::Loading { .. } => {
                            if self.load_started == 0.0 {
                                self.load_started = now;
                            }
                            let percent = match &s.phase {
                                status::Phase::Loading { percent, .. } => *percent,
                                _ => None,
                            };
                            self.load_prog = self.load_trace.push(now, percent);
                        }
                        _ => {
                            self.load_trace.reset();
                            self.load_prog = None;
                            self.load_started = 0.0;
                        }
                    }
                    self.dc_n = 0;
                    self.pf_n = 0;
                    self.dc = 0.;
                    self.pf = 0.;
                    self.up = true;
                    // v1.3.0 rc2 P0-2: 복구 지점 확정은 기동 시도 바인딩
                    // (설치 경로·엔드포인트·기대 모델)과 대조한 뒤에만. 무관한
                    // 응답·다른 모델의 Ready·만료는 기존 복구 지점을 그대로 둔다.
                    // 저장 실패를 성공으로 표시하지 않는다 (last_good 미갱신).
                    if s.phase.is_ready() {
                        if let Some(pg) = self.pending_good.clone() {
                            // 재검수(t_077b570a) P0: 모델이 일치해도 '이 포트에
                            // 지금 답하는 프로세스가 이번 기동이 세운 것'이라는
                            // 신원 증명이 있어야 확정한다 — 이전 시도 서버의
                            // 지연 응답, 다른 프로그램의 같은 포트·모델 점유를
                            // 걸러낸다. 엔드포인트가 맞을 때만 조회해 syscalls를
                            // 낭비하지 않는다(Ignore/Drop은 판정기에서 먼저 탈락).
                            let endpoint_match = host.trim() == pg.host.trim()
                                && port.trim() == pg.port.trim();
                            let listener = endpoint_match
                                .then(|| {
                                    port.trim().parse::<u16>().ok().and_then(|p| {
                                        win::checked_listener(p).ok().flatten()
                                    })
                                })
                                .flatten();
                            let lineage = match (listener, pg.launch) {
                                (Some(l), Some(pr)) => {
                                    l == pr.wrapper
                                        || win::proc_ancestors(l)
                                            .is_some_and(|ch| ch.contains(&pr.wrapper))
                                }
                                _ => false,
                            };
                            match judge_good(
                                &pg,
                                now,
                                &self.paths().base,
                                &host,
                                &port,
                                &s.model,
                                listener,
                                lineage,
                            ) {
                                GoodVerdict::Ignore => {}
                                GoodVerdict::KeepWaiting => {
                                    if !pg.warned {
                                        let mut p = pg.clone();
                                        p.warned = true;
                                        self.pending_good = Some(p);
                                        self.push_log(&format!(
                                            "[GUI] 시도 #{}: Ready 응답의 모델 '{}'은(는) 방금 저장한 설정의 모델이 아닙니다 — 복구 지점 갱신 보류 (기존 복구 지점 유지)",
                                            pg.attempt,
                                            if s.model.is_empty() { "(미보고)" } else { &s.model }
                                        ));
                                    }
                                }
                                GoodVerdict::Drop => {
                                    self.pending_good = None;
                                    self.push_log(&format!(
                                        "[GUI] 시도 #{}: 복구 지점 대기 폐기 (만료 또는 설치 전환) — 기존 복구 지점 유지",
                                        pg.attempt
                                    ));
                                }
                                GoodVerdict::Unproven => {
                                    if !pg.warned {
                                        let mut p = pg.clone();
                                        p.warned = true;
                                        self.pending_good = Some(p);
                                        self.push_log(&format!(
                                            "[GUI] 시도 #{}: 응답 모델은 일치하지만 이 포트의 리스너가 이번 기동에서 증명되지 않았습니다 — 복구 지점 갱신 보류 (기존 복구 지점 유지)",
                                            pg.attempt
                                        ));
                                    }
                                }
                                GoodVerdict::Foreign => {
                                    if !pg.warned {
                                        let mut p = pg.clone();
                                        p.warned = true;
                                        self.pending_good = Some(p);
                                        self.push_log(&format!(
                                            "[GUI] 시도 #{}: 응답 포트의 현재 리스너는 이번 시도가 세운 프로세스가 아닙니다(다른 프로그램 점유 또는 이전 시도 잔존) — 복구 지점 갱신 보류 (기존 복구 지점 유지)",
                                            pg.attempt
                                        ));
                                    }
                                }
                                GoodVerdict::Confirm => {
                                    let lg = bench::LastGood {
                                        value: pg.cfg.clone(),
                                        at: now,
                                        why: "방금 저장한 설정의 모델로 서버 준비 완료 확인 · 리스너 신원 확인됨".into(),
                                    };
                                    match bench::save_recovery(&self.paths().base, &lg) {
                                        Ok(()) => {
                                            self.pending_good = None;
                                            self.last_good = Some(lg);
                                            self.push_log(&format!(
                                                "[GUI] 복구 지점 갱신 (시도 #{}): 방금 저장한 설정으로 서버가 응답함 · 리스너 신원 확인됨",
                                                pg.attempt
                                            ));
                                        }
                                        Err(e) => {
                                            // 저장이 실패하면 성공으로 표시하지 않는다 —
                                            // 기존 복구 지점 유지, 다음 Ready에서 재시도.
                                            self.push_log(&format!(
                                                "[GUI] 복구 지점 저장 실패 (기존 복구 지점 유지): {e}"
                                            ));
                                            let mut p = pg.clone();
                                            p.warned = true;
                                            self.pending_good = Some(p);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    self.model_name = s.model.clone();
                    self.engine = d
                        .get("engine")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    // 엔진 키는 uptime_s (구버전 호환: uptime_secs 병행 읽기)
                    self.uptime = d
                        .get("uptime_s")
                        .or_else(|| d.get("uptime_secs"))
                        .and_then(Value::as_f64);
                    if let Some(lt) = d.get("last_timings") {
                        let age = s.last_at.map(|a| now - a).unwrap_or(9999.0);
                        if age < 180.0 {
                            if let (Some(v), Some(n)) = (
                                lt.get("prompt_per_second").and_then(Value::as_f64),
                                lt.get("prompt_n").and_then(Value::as_f64),
                            ) {
                                if n >= 1.0 && v > 0.0 {
                                    self.pf = v;
                                    self.pf_n = n as usize;
                                }
                            }
                            if let (Some(v), Some(n)) = (
                                lt.get("predicted_per_second").and_then(Value::as_f64),
                                lt.get("predicted_n").and_then(Value::as_f64),
                            ) {
                                if n >= 1.0 && v > 0.0 {
                                    self.dc = v;
                                    self.dc_n = n as usize;
                                }
                            }
                        }
                    }
                    self.best_pf = self.best_pf.max(self.pf);
                    self.best_dc = self.best_dc.max(self.dc);
                    if self.was_up == Some(false) {
                        self.push_log("[GUI] 서버 응답 확인 (실행 중)");
                    }
                    self.was_up = Some(true);
                }
                Ev::Slots(_, res) => match res {
                    Ok(v) => {
                        self.slots = v;
                        self.slots_err = None;
                    }
                    // 실패해도 슬롯 목록 자체는 마지막 성공본을 유지하고 사유만 띄운다
                    // (서버 상태·자원 표시는 이 채널과 독립 — 그대로 유지됨).
                    Err(e) => self.slots_err = Some(e),
                },
                Ev::Status(_, None) => {
                    let listener =
                        win::listener_pid(self.shared.lock().unwrap().port.parse().unwrap_or(0))
                            .is_some();
                    self.status_label = if listener { "응답 없음" } else { "중지됨" }.into();
                    self.snap = Some(status::Snap {
                        phase: if listener {
                            status::Phase::Waking
                        } else {
                            status::Phase::Stopped
                        },
                        ..status::Snap {
                            phase: status::Phase::Stopped, // base 전용 — 위 명시 값이 덮어씀
                            model: String::new(),
                            uptime_s: None,
                            running: None,
                            queued: None,
                            last_prompt_tok_s: None,
                            last_gen_tok_s: None,
                            last_at: None,
                            machine: None,
                            ctx_native: None,
                        }
                    });
                    self.engine.clear();
                    self.model_name.clear();
                    self.best_dc = 0.;
                    self.best_pf = 0.;
                    self.dc_n = 0;
                    self.pf_n = 0;
                    // rc2 P1-1카드: 연결 해제에서도 로딩 시작 시각과 슬롯 목록을
                    // 초기화한다. 후보본은 표본만 지우고 load_started/slots를 남겨
                    // 재연결 시 이전 서버의 '경과 시간'과 슬롯 유령이 이어졌다.
                    // 로컬 자원 추이는 해제와 무관하게 유지(clear_trends=false).
                    purge_session_state(
                        &mut self.load_trace,
                        &mut self.load_prog,
                        &mut self.load_started,
                        &mut self.slots,
                        &mut self.slots_err,
                        &mut self.gpu_trend,
                        &mut self.cpu_trend,
                        false,
                    );
                    if self.status_label == "중지됨" && self.up {
                        self.use_saved_endpoint();
                    }
                    self.up = false;
                    self.uptime = None;
                    if self.was_up == Some(true) {
                        self.push_log("[GUI] 서버 응답 없음");
                    }
                    self.was_up = Some(false);
                }
                Ev::Res(cpu, ram, gpu) => {
                    self.cpu = cpu;
                    self.ram = ram;
                    self.gpu = gpu;
                    // 60초 추이 (메모리 전용): GPU 사용률은 서버 machine 값 우선, 없으면 로컬 측정
                    let now = win::now_unix();
                    if let Some(c) = cpu {
                        self.cpu_trend.push(now, c);
                    }
                    let gutil = self
                        .snap
                        .as_ref()
                        .and_then(|s| s.machine.as_ref())
                        .and_then(|m| m.gpu_util)
                        .or_else(|| gpu.map(|(u, _, _)| u));
                    if self.up {
                        if let Some(u) = gutil {
                            self.gpu_trend.push(now, u);
                        }
                    }
                }
                Ev::LogReset(p) => {
                    self.logs.clear();
                    self.tail_skip = 0;
                    if let Some(p) = &p {
                        self.logs
                            .push_back(format!("[GUI] 서버 로그: {}", p.display()));
                    }
                }
                Ev::LogAppend(lines) => {
                    if self.tail_skip > 0 {
                        self.tail_skip += lines.len();
                    }
                    for l in lines {
                        self.logs.push_back(l);
                    }
                    while self.logs.len() > 4000 {
                        self.logs.pop_front();
                    }
                    if self.tail_skip > 0 {
                        let max_skip = self.logs.len().saturating_sub(LOG_ROWS);
                        self.tail_skip = self.tail_skip.min(max_skip);
                    }
                }
                Ev::LaunchProof(id, proof) => {
                    // 이번 시도 티켓에 리스너 신원 각인 — 확정 판정이 참조할 증거.
                    if stamp_launch(&mut self.pending_good, id, proof) {
                        self.push_log(&format!(
                            "[GUI] 리스너 신원 기록 · 래퍼 pid {} → 포트 수신 pid {}",
                            proof.wrapper, proof.listener
                        ));
                    } else {
                        self.push_log(&format!(
                            "[GUI] 오래된 리스너 통지 #{id} 폐기 (대기 티켓 없음/세대 불일치)"
                        ));
                    }
                }
                Ev::Finished(id, result) => {
                    // 재검수(t_077b570a): 워커 통지는 현재 시도와 번호가 맞을
                    // 때만 상태에 반영한다 — 이전 세대 워커의 지연 통지가
                    // busy/티켓을 덮지 못한다.
                    if !accept_worker_event(id, self.active_attempt) {
                        self.push_log(&format!(
                            "[GUI] 오래된 작업 통지 #{id} 폐기 · 현재 시도 #{}",
                            self.active_attempt
                        ));
                        continue;
                    }
                    self.set_busy(false, "확인 중…");
                    self.was_up = None;
                    if finished_clears_ticket(&self.pending_good, id, result.is_ok()) {
                        let attempt = self
                            .pending_good
                            .as_ref()
                            .map(|p| p.attempt)
                            .unwrap_or(0);
                        self.pending_good = None;
                        self.push_log(&format!(
                            "[GUI] 시도 #{attempt}: 기동 실패로 복구 후보 폐기 · 이전 복구 지점 그대로 유지"
                        ));
                    }
                    match result {
                        Ok(()) => {
                            self.up = false;
                            self.use_saved_endpoint();
                        }
                        Err(text) => {
                            self.push_log(&text);
                            self.modal = Some(Modal::Note { text });
                        }
                    }
                }
                Ev::Deps(msg, lines) => {
                    self.scanning = false;
                    self.deps_msg = msg;
                    self.deps_lines = lines;
                }
                Ev::Hw(d) => {
                    self.hw = Some(d);
                }
            }
        }
        changed
    }
}

fn validate_option(path: &str, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let n = text
        .parse::<u32>()
        .ok()
        .filter(|_| text.bytes().all(|b| b.is_ascii_digit()));
    match path {
        "engine.vision" if matches!(text, "off" | "dynamic" | "cpu") || n.is_some() => Ok(()),
        "engine.vision" => Err("off, dynamic, cpu 또는 GPU 번호를 입력하세요.".into()),
        "engine.max-running" if !matches!(n, Some(1..=64)) => {
            Err("동시 실행 수는 1~64 사이의 정수입니다.".into())
        }
        "engine.expert-cache" if text == "auto" => Ok(()),
        _ if n.is_some() => Ok(()),
        _ => Err("0 이상의 정수를 입력하세요.".into()),
    }
}

fn g_host(v: &Value) -> String {
    v.get("host")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1")
        .to_string()
}

fn g_num(v: &Value, key: &str, def: &str) -> String {
    v.get(key)
        .map(|p| p.to_string().trim_matches('"').to_string())
        .unwrap_or_else(|| def.into())
}

// ---------------- 위젯 ----------------
/// 여러 줄 텍스트를 개행별로 쪼개는 헬퍼 (gpui 0.2.2에 whitespace_pre_wrap 없음)
fn multiline(text: &str, size: f32, color: u32, bold: bool) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .text_size(px(size))
        .font_weight(if bold {
            FontWeight(700.0)
        } else {
            FontWeight(400.0)
        })
        .text_color(col(color, 1.0))
        .child(text.to_string())
        .into_any_element()
}

/// 카드 외곽 — 폭 인자 없음(C5): 절대폭은 gpui 렌더 배율 흔들림에 깨지므로
/// 호출자가 부모 실측 채움 전략을 지정한다.
/// 열(세로) 컨텍스트: `.w_full().max_w(px(1440.))` / 행(가로) 컨텍스트: `.flex_1().min_w_0()`.
fn card_body(title: String, children: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .gap_2()
        .bg(col(pal().card, 1.0))
        .border_1()
        .border_color(col(pal().border, 1.0))
        .rounded(px(12.0))
        .px_4()
        .py_3()
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight(700.0))
                .text_color(col(pal().text, 1.0))
                .child(title),
        )
        .children(children)
}

/// 상태 알약(칩) — 서버 현황 상단 행용. 색은 상태 강도를 따른다.
fn chip(text: String, color: u32) -> AnyElement {
    div()
        .px_2()
        .py_1()
        .rounded(px(999.0))
        .bg(col(color, 0.14))
        .border_1()
        .border_color(col(color, 0.45))
        .text_size(px(12.0))
        .text_color(col(color, 1.0))
        .flex_shrink_0()
        .child(text)
        .into_any_element()
}

/// 최근 60초 추이를 텍스트 스파크라인으로 (레이아웃 리스크 없는 최소 표시).
fn spark(t: &status::Trend) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if t.pts.is_empty() {
        return "—".into();
    }
    t.pts
        .iter()
        .map(|&(_, v)| {
            let idx = (((v / 100.0).clamp(0.0, 1.0)) * 7.0).round() as usize;
            BARS[idx.min(7)]
        })
        .collect()
}

fn lb(t: &str) -> AnyElement {
    div()
        .text_size(px(12.0))
        .text_color(col(pal().text_sub, 1.0))
        .child(t.to_string())
        .into_any_element()
}

fn btn(
    id: impl std::fmt::Display,
    label: String,
    color: u32,
    width: f32,
    enabled: bool,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(ElementId::from(SharedString::from(format!(
            "{id}::{label}::{enabled}"
        ))))
        // v1.3.1b: width <= 0 은 부모 폭 채움(w_full) — 사이드바 비율 폭과 호환
        .when(width > 0., |d| d.w(px(width)))
        .when(width <= 0., |d| d.w_full())
        .flex_shrink_0()
        .h(px(36.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(col(color, if enabled { 0.16 } else { 0.07 }))
        .border_1()
        .border_color(col(color, if enabled { 0.65 } else { 0.25 }))
        .rounded(px(10.0))
        .when(enabled, |d| d.cursor_pointer())
        .on_click(move |e, w, c| {
            if enabled {
                on(e, w, c);
                w.refresh();
            }
        })
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight(700.0))
                .text_color(col(color, if enabled { 1.0 } else { 0.35 }))
                .child(label),
        )
        .into_any_element()
}

// ---------------- v1.2: 프리셋 목록용 소형 버튼(행마다 고유 id) ----------------
fn fit_w(label: &str) -> f32 {
    let mut w = 28.0f32;
    for c in label.chars() {
        w += if (c as u32) > 0x2e80 { 13.5 } else { 7.5 };
    }
    w
}

fn pbtn(
    id: String,
    label: String,
    color: u32,
    active: bool,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(ElementId::from(SharedString::from(id)))
        .w(px(fit_w(&label)))
        .flex_shrink_0()
        .h(px(26.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(col(color, if active { 0.22 } else { 0.08 }))
        .border_1()
        .border_color(col(color, if active { 0.8 } else { 0.3 }))
        .rounded(px(8.0))
        .cursor_pointer()
        .on_click(on)
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight(600.0))
                .text_color(col(color, if active { 1.0 } else { 0.75 }))
                .child(label),
        )
        .into_any_element()
}

// ---------------- 실제 텍스트 입력 (v1.1) ----------------
// 슬롯: 0=base 1=host 2=port 3=ctx 4=vram 5=req 6=모달(온도/별칭)
const SLOT_MODAL: usize = 6;
const LOG_ROWS: usize = 8;

fn utf16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn splice_utf16(s: &mut String, r: std::ops::Range<usize>, ins: &str, caret: &mut usize) {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut a = r.start.min(units.len());
    let mut b = r.end.min(units.len()).max(a);
    if a > 0 && a < units.len() && (0xdc00..=0xdfff).contains(&units[a]) {
        a -= 1;
    }
    if b < units.len() && (0xdc00..=0xdfff).contains(&units[b]) {
        b += 1;
    }
    if r.is_empty() {
        b = a;
    }
    let mut out = String::new();
    out.push_str(&String::from_utf16_lossy(&units[..a]));
    out.push_str(ins);
    out.push_str(&String::from_utf16_lossy(&units[b..]));
    *s = out;
    *caret = a + utf16len(ins);
}

fn cfg_get_path(cfg: &Value, path: &str) -> String {
    let mut cur = cfg;
    for k in path.split('.') {
        match cur.get(k) {
            Some(v) => cur = v,
            None => return String::new(),
        }
    }
    match cur {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// 도트 경로(예: engine.max-running)에 값 쓰기. 숫자/불린 자동 판별,
/// 빈 문자열이면 키 제거. 중간 객체가 없으면 생성.
fn apply_cfg_edit(cfg: &mut Value, path: &str, value: &str) {
    let keys: Vec<&str> = path.split('.').collect();
    if value.is_empty() && cfg_get_path(cfg, path).is_empty() {
        return;
    }
    let mut cur = cfg;
    for k in &keys[..keys.len() - 1] {
        if !cur.get(*k).map(|v| v.is_object()).unwrap_or(false) {
            cur[*k] = serde_json::json!({});
        }
        match cur.get_mut(*k) {
            Some(v) => cur = v,
            None => return,
        }
    }
    let last = keys[keys.len() - 1];
    if value.is_empty() {
        if let Some(o) = cur.as_object_mut() {
            o.remove(last);
        }
        return;
    }
    let v = if path == "engine.vision" {
        serde_json::json!(value)
    } else if value == "true" {
        serde_json::json!(true)
    } else if value == "false" {
        serde_json::json!(false)
    } else if let Ok(i) = value.parse::<i64>() {
        serde_json::json!(i)
    } else if let Ok(f) = value.parse::<f64>() {
        serde_json::json!(f)
    } else {
        serde_json::json!(value)
    };
    cur[last] = v;
}

/// 포커스된 필드에 gpui 플랫폼 입력 이벤트(WM_CHAR/IME)를 전달하는 핸들러.
struct FieldHandler {
    dash: Entity<Dash>,
    slot: usize,
}

impl InputHandler for FieldHandler {
    fn selected_text_range(
        &mut self,
        _force_reversed: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        let d = self.dash.read(cx);
        let len = utf16len(d.slot_text(self.slot));
        let c = d.caret[self.slot].min(len);
        Some(UTF16Selection {
            range: c..c,
            reversed: false,
        })
    }

    fn marked_text_range(
        &mut self,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        let d = self.dash.read(cx);
        let m = d.marked[self.slot].clone();
        if m.is_empty() {
            None
        } else {
            let s = utf16len(d.slot_text(self.slot));
            Some(s..s + utf16len(&m))
        }
    }

    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let d = self.dash.read(cx);
        let units: Vec<u16> = d.slot_text(self.slot).encode_utf16().collect();
        let a = range_utf16.start.min(units.len());
        let b = range_utf16.end.min(units.len()).max(a);
        Some(String::from_utf16_lossy(&units[a..b]))
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        let dash = self.dash.clone();
        let slot = self.slot;
        let is_commit_enter = matches!(text, "\r" | "\n");
        let is_tab = text == "\t";
        let is_delete_signal = text.is_empty();
        if !is_commit_enter && !is_tab && !is_delete_signal && text.chars().all(|c| c.is_control())
        {
            return;
        }
        dash.update(cx, |d, _cx| {
            if d.slot_of_focus() != Some(slot) {
                return;
            }
            let text_len = utf16len(d.slot_text(slot));
            let target = match replacement_range {
                Some(r) => r,
                None => {
                    let ml = utf16len(&d.marked[slot]);
                    if ml > 0 {
                        text_len..text_len + ml
                    } else {
                        let c = d.caret[slot].min(text_len);
                        // 백스페이스 신호: (None, "")
                        if text.is_empty() && c > 0 {
                            c - 1..c
                        } else {
                            c..c
                        }
                    }
                }
            };
            d.marked[slot].clear();
            if is_commit_enter {
                if slot == SLOT_MODAL {
                    d.commit_edit();
                }
                return;
            }
            if is_tab {
                return;
            }
            let mut s = d.slot_text(slot).to_string();
            splice_utf16(&mut s, target, text, &mut d.caret[slot]);
            *d.slot_text_mut(slot) = s;
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.dash.update(cx, |d, _cx| {
            let base = utf16len(d.slot_text(self.slot));
            let start = match range_utf16 {
                Some(r) => r.start,
                None => base,
            };
            d.marked[self.slot] = new_text.to_string();
            d.caret[self.slot] = new_selected_range
                .map(|r| r.end)
                .unwrap_or(start + utf16len(new_text));
        });
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.dash.update(cx, |d, _cx| {
            d.marked[self.slot].clear();
        });
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }
}

/// 0크기 페인트 전용 요소: 이 필드가 포커스되면 윈도우 입력을 FieldHandler로 연결.
struct InputBridge {
    fh: FocusHandle,
    dash: Entity<Dash>,
    slot: usize,
}

impl IntoElement for InputBridge {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for InputBridge {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(format!("bridge-{}", self.slot).into()))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let lid = window.request_layout(Style::default(), [], cx);
        (lid, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.handle_input(
            &self.fh,
            FieldHandler {
                dash: self.dash.clone(),
                slot: self.slot,
            },
            cx,
        );
    }
}

fn field_box(
    id: &'static str,
    value: String,
    focused: bool,
    width: f32,
    slot: usize,
    fh: FocusHandle,
    dash: Entity<Dash>,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(ElementId::from(id))
        .track_focus(&fh)
        .w(px(width))
        .overflow_hidden()
        .whitespace_nowrap()
        .h(px(30.0))
        .flex()
        .items_center()
        .px_2()
        .bg(col(pal().inset, 1.0))
        .border_1()
        .border_color(col(if focused { pal().accent } else { pal().border }, 1.0))
        .rounded(px(8.0))
        .cursor_text()
        .on_click(move |e, w, c| {
            on(e, w, c);
            w.refresh();
        })
        .child(
            div()
                .text_size(px(12.5))
                .text_color(col(pal().text, 1.0))
                .child(value),
        )
        .child(InputBridge { fh, dash, slot })
        .into_any_element()
}

fn meter(name: &'static str, val_text: String, frac: f32, color: u32) -> AnyElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(60.0))
                .text_size(px(12.0))
                .text_color(col(pal().text, 1.0))
                .child(name.to_string()),
        )
        .child(
            div()
                .flex_1()
                .h(px(14.0))
                .rounded(px(7.0))
                .bg(col(pal().inset, 1.0))
                .child(
                    div()
                        .h_full()
                        .rounded(px(7.0))
                        .bg(col(color, 1.0))
                        .w(relative(frac.clamp(0.0, 1.0))),
                ),
        )
        .child(
            div()
                .w(px(156.0))
                .text_size(px(12.0))
                .text_color(col(pal().text_sub, 1.0))
                .child(val_text),
        )
        .into_any_element()
}

/// 보관함 이동을 파일시스템 조작만으로 수행하는 순수 함수 (rc2 P1-2카드).
/// 개인 폴더를 건드리지 않는 테스트가 루트를 주입할 수 있게 분리한다.
/// 규칙: ① 보관함에 동명 파일이 있으면 덮지 않고 거부 — Windows의 fs::rename은
/// REPLACE_EXISTING이라 미리 확인하지 않으면 지난 보관본이 한 클릭에 사라진다.
/// ② 다른 볼륨이면 rename이 실패하므로(ERROR_NOT_SAME_DEVICE) 복사→크기 확인→
/// 원본 삭제. D:\ 설치 백업을 C:\ 보관함으로 옮기는 것이 기본 경로인데 후보본은
/// 여기서 항상 "이동 실패"였다. 어떤 단계에서 실패해도 원본은 보존하고 사유를 돌려준다.
fn move_to_kept(kept_dir: &Path, src: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .map(|n| n.to_os_string())
        .ok_or_else(|| "백업 파일 이름이 없습니다".to_owned())?;
    fs::create_dir_all(kept_dir).map_err(|e| format!("보관함 폴더 만들기 실패: {e}"))?;
    let dest = kept_dir.join(&name);
    if dest.exists() {
        return Err(format!(
            "보관함에 동명 파일이 이미 있어요 ({}) — 보관본과 원본 모두 그대로 둡니다",
            name.to_string_lossy()
        ));
    }
    if fs::rename(src, &dest).is_err() {
        // 볼륨 차이 등: 복사 경로로 폴백. 실패 시 dest 잔해를 치우고 원본은 건드리지 않는다.
        if let Err(e) = fs::copy(src, &dest) {
            let _ = fs::remove_file(&dest);
            return Err(format!("복사 실패: {e}"));
        }
        let src_sz = fs::metadata(src).map(|m| m.len()).unwrap_or(u64::MAX);
        let dst_sz = fs::metadata(&dest).map(|m| m.len()).unwrap_or(u64::MAX ^ 1);
        if src_sz != dst_sz {
            let _ = fs::remove_file(&dest);
            return Err(format!("복사 후 크기 불일치 (원본 {src_sz} · 사본 {dst_sz})"));
        }
        if let Err(e) = fs::remove_file(src) {
            return Err(format!(
                "원본 삭제 실패: {e} — 보관함 사본은 남고 원본도 그대로입니다 (중복 확인 필요)"
            ));
        }
    }
    Ok(())
}

fn modal_card(
    title: &str,
    color: u32,
    body: Vec<AnyElement>,
    buttons: Vec<AnyElement>,
) -> AnyElement {
    div()
        .absolute()
        .occlude()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(col(pal().inset, 0.72))
        .child(
            div()
                .w(px(if title == "원시 로그" {
                    820.0
                } else {
                    570.0
                }))
                .flex()
                .flex_col()
                .gap_3()
                .p_5()
                .bg(col(pal().card, 1.0))
                .border_1()
                .border_color(col(color, 0.7))
                .rounded(px(14.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight(700.0))
                        .text_color(col(color, 1.0))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("scroll-{title}")))
                        .w_full()
                        .max_h(px(440.))
                        .overflow_y_scroll()
                        .child(div().w_full().flex().flex_col().gap_1().children(body)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .children(buttons),
                ),
        )
        .into_any_element()
}

fn status_dot(up: bool) -> AnyElement {
    div()
        .id(ElementId::from(SharedString::from("dot-status")))
        .tooltip(tip(if up {
            "서버 실행 중"
        } else {
            "서버 응답 확인 전"
        }))
        .size(px(11.0))
        .rounded_full()
        .bg(col(if up { pal().green } else { pal().red }, 1.0))
        .into_any_element()
}

// ---------------- v1.1.2: 도움말 (? 팝업 + 호버 툴팁) ----------------
const HELP:&str="1. 모델 이름 왼쪽을 눌러 사용할 모델을 선택하세요.\n2. 별칭과 온도는 해당 값을 눌러 편집합니다.\n3. ‘서버 시작’은 설정을 저장한 뒤 서버를 실행합니다.\n4. 실행 중 변경한 설정은 ‘재시작’으로 적용하세요.\n\n‘경로 및 패키지’에서 Basalt와 Hermes 폴더를 지정할 수 있습니다.\nHermes는 별도 프로그램이며 연결 주소는 Hermes에서 설정합니다.\n창을 닫아도 실행 중인 서버는 유지됩니다.";

struct TipView {
    text: SharedString,
}

impl Render for TipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1p5()
            .bg(col(pal().inset, 1.0))
            .border_1()
            .border_color(col(pal().accent, 0.65))
            .rounded(px(8.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(col(pal().text, 1.0))
                    .child(self.text.clone()),
            )
    }
}

fn theme_chip(cx: &mut Context<Dash>, idx: u32, label: &str) -> AnyElement {
    let cur = THEME_ID.load(Ordering::Relaxed) == idx;
    div()
        .id(SharedString::from(format!("theme-{idx}")))
        .h(px(30.))
        .w(px(40.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .border_1()
        .border_color(col(if cur { pal().accent } else { pal().border }, 1.))
        .bg(col(PALETTES[idx as usize].1.accent, if cur { 0.30 } else { 0.10 }))
        .text_color(col(pal().text, 1.))
        .text_size(px(11.5))
        .font_weight(FontWeight(if cur { 700. } else { 500. }))
        .tooltip(tip(PALETTES[idx as usize].0))
        .on_click(cx.listener(move |_, _, win, _| {
            set_theme_id(idx);
            win.refresh();
        }))
        .child(label.to_string())
        .into_any_element()
}

fn tip(text: impl Into<String> + 'static) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into().into();
    move |_window, cx| {
        let t = text.clone();
        cx.new(|_| TipView { text: t }).into()
    }
}

/// 세부설정 키의 기능 설명. 근거: D:\Basalt\docs\configuration\index.md (엔진 공식 문서).
fn cfg_desc(path: &str) -> &'static str {
    match path {
        "engine.vision"=>"off · dynamic · cpu · GPU 번호 중 하나를 입력하세요.",
        "engine.resident-experts" =>
            "VRAM에 못 들어가는 전문가(Experts)를 페이지 고정 RAM에 상주시켜 스위칭을 빠르게 해요. RAM이 모자라면 파일 매핑으로 돌아갑니다 (Flash-Next 전용).",
        "engine.expert-cache" =>
            "VRAM에 상주시킬 전문가 블록(슬롯) 수. auto = 가중치·세션·예약 후 남는 만큼 자동 산정, 숫자 = 그 값 고정(용량 부족하면 시작이 거부될 수 있어요).",
        "engine.spec" =>
            "한 번에 검증할 최대 토큰 수입니다. 0 또는 1로 끕니다.",
        "engine.max-running" =>
            "동시 처리 요청 슬롯 수 (최대 64). 1이면 요청을 하나씩 직렬 처리하고, 슬롯은 KV 풀을 나눠 써요.",
        "engine.ram-reserve-mib" =>
            "시스템 나머지를 위해 비워둘 RAM(MiB). 전문가 계층은 이 값을 뺀 나머지를 사용해요. 0 = 예약 없음 (기본 2048).",
        "server.request-lines" =>
            "콘솔/로그에 요청별 요약 줄(속도·토큰 등)을 찍어요.",
        _ => "",
    }
}

// ---------------- 렌더 ----------------
impl Render for Dash {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 부팅 직후 창에 포커스 경로가 없어 키보드 이벤트가 드롭되던 버그 대응:
        // 두 번째 렌더(첫 페인트 이후)에 루트를 1회 포커싱한다.
        self.focus_try = self.focus_try.saturating_add(1);
        if self.focus_try == 2 && self.focus.is_none() && self.modal.is_none() {
            window.focus(&self.root_focus);
        }
        // [vw 파생 절대폭 금지 — 레이아웃 폭은 전부 부모 실측 채움]
        // gpui 0.2.2(Windows)는 viewport_size()를 DPI와 무관하게 물리 px로 반환하고,
        // 렌더 배율은 최대화/복원/DPI 이벤트 직후 창 배율(여기 1.25)과 1.0 사이에서
        // 흔들린다(C5 실측: 복원 직후 콘텐츠가 폭의 80%=1/1.25만 채우고 우측·하단이
        // 미도색 흰 띠, 리사이즈하면 정상 이식으로 self-heal).
        // 따라서 vw에서 파생된 어떤 레이아웃 절대폭도 렌더 배율 상태에 따라 깨진다 —
        // 미보정은 ×배율 초과 넘침(v1.2.0), ÷배율 보정은 렌더 1.0 상태에서 흰 띠(v1.2.1).
        // 정답은 계산이 아니라 절대폭 의존 제거: 루트는 size_full(), 카드는 부모
        // 실측 채움(w_full/flex_1 + max_w 상한)을 쓴다. v1.3.1b부터는 vw 자체를
        // 쓰지 않는다 — 사이드바는 % 비율(min/max 클램프) + 사용자 접힘으로 대응한다.
        let scale = window.scale_factor();
        // 사이드바 높이: row 교차축은 무한 제약을 주어 h_full이 죽어 하단부가 창 밖으로 밀려난다
        // (v1.3.0까지 잠재 결함). 뷰포트 실측으로 definite 높이를 준다 — flex_1이 다시 작동.
        let vh = if scale > 0.0 {
            px(f32::from(window.viewport_size().height) / scale)
        } else {
            window.viewport_size().height
        };
        // v1.3.1b: 사이드바 폭 연속 대응 — 이진 급락 대신 비율 clamp(12.5%, 하한 150 / 상한 232).
        // vw 파생 절대폭은 금지(v1.2.x 흰 띠 교훈: 렌더 배율 흔들림) — %는 부모 실측
        // 충전이고 min/max는 레이아웃 엔진이 클램프하므로 렌더 배율과 무관하다.
        let rail = self.nav_collapsed;
        let compact = rail;
        let rows = &self.rows;
        let modal = self.modal.clone();
        let vision = cfg_get_path(&self.cfg, "engine.vision");
        let busy = self.busy || self.bench_run.is_some();
        let up = self.up;
        let focus = self.focus;
        let entity = cx.entity();

        // 헤더
        let uptime_txt = self
            .uptime
            .map(|s| format!(" · {}", fmt_uptime(s)))
            .unwrap_or_default();
        let sub_info = format!(
            "{}{}{}{}",
            {
                let g = self.shared.lock().unwrap();
                format!("{}:{}", g.host, g.port)
            },
            if self.engine.is_empty() {
                String::new()
            } else {
                format!("  ·  엔진 {}", self.engine)
            },
            if self.model_name.is_empty() {
                String::new()
            } else {
                format!("  ·  {}", self.model_name)
            },
            uptime_txt,
        );
        let header = div()
            .w_full()
            .max_w(px(1440.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight(800.0))
                    .text_color(col(pal().text, 1.0))
                    .child("Basalt 서버 관리자"),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight(700.0))
                    .px_2()
                    .py_0p5()
                    .bg(col(pal().purple, 0.18))
                    .text_color(col(pal().purple, 1.0))
                    .rounded(px(6.0))
                    .child("v1.3.1b"),
            )
            .child(status_dot(up))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight(700.0))
                    .text_color(col(if up { pal().green } else { pal().red }, 1.0))
                    .child(self.status_label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.0))
                    .text_color(col(pal().text_sub, 1.0))
                    .child(sub_info),
            )
            .child(
                div()
                    .id(ElementId::from(SharedString::from("hlp-btn")))
                    .tooltip(tip("사용법 / 도움말 보기"))
                    .w(px(26.0))
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(col(pal().accent, 0.65))
                    .cursor_pointer()
                    .text_size(px(14.0))
                    .font_weight(FontWeight(700.0))
                    .text_color(col(pal().accent, 1.0))
                    .child("?")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.modal = Some(Modal::Note {
                            text: HELP.to_string(),
                        });
                        cx.notify();
                    })),
            );

        let tools = if self.tools_open {
            // 경로 카드
            let mut path_children = vec![lb(
                "Basalt 경로  (bin\\basalt.exe가 있는 설치 폴더) — Enter 키로 적용",
            )];
            path_children.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .id(ElementId::from(SharedString::from("tip-fbase")))
                    .tooltip(tip(
                        "bin\\basalt.exe가 있는 설치 폴더 — 입력 후 Enter 또는 [적용]",
                    ))
                    .child(field_box(
                        "f-base",
                        self.displayed_input(0),
                        focus == Some(Field::Base),
                        520.0,
                        0,
                        self.slot_handles[0].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Base);
                            this.caret[0] = utf16len(&this.base);
                            let h = this.slot_handles[0].clone();
                            window.focus(&h);
                        }),
                    ))
                    .child(btn(
                        "b-autopath",
                        "자동 찾기".into(),
                        pal().accent,
                        100.0,
                        !busy && !self.scanning,
                        cx.listener(|this, _, _, _| this.do_auto_path()),
                    ))
                    .child(btn(
                        "b-apply",
                        "적용".into(),
                        pal().green,
                        80.0,
                        !busy && !self.scanning,
                        cx.listener(|this, _, _, _| this.do_apply_path()),
                    ))
                    .into_any_element(),
            );
            path_children.push(lb("Hermes 폴더 · 비우면 자동 탐색"));
            path_children.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .id(ElementId::from(SharedString::from("tip-fhermes")))
                .tooltip(tip("hermes.exe가 있는 폴더를 직접 지정 — 'Hermes 실행' 버튼이 이 경로를 사용, 비우면 자동 탐색"))
                .child(field_box(
                    "f-hermes",
                    self.displayed_input(7),
                    focus == Some(Field::Hermes),

                    520.0,
                    7,
                    self.slot_handles[7].clone(),
                    entity.clone(),
                    cx.listener(move |this, _, window, _| {
                        this.focus = Some(Field::Hermes);
                        this.caret[7] = utf16len(&this.hermes_path);
                        let h = this.slot_handles[7].clone();
                        window.focus(&h);
                    }),
                ))
                .when(!self.hermes_path.trim().is_empty(), |d| {
                    d.child(btn(
                        "b-hermesx",
                        "✕".into(),
                        pal().red,
                        34.0,
                        true,
                        cx.listener(|this, _, _, cx2| {
                            this.hermes_path.clear();
                            save_setting("hermes", "");
                            this.push_log("[GUI] Hermes 경로 해제 — 자동 탐색 사용");
                            cx2.notify();
                        }),
                    ))
                })
                .child(btn(
                    "b-hermespick",
                    "폴더…".into(),
                    pal().accent,
                    80.0,
                    !self.pick_pending,
                    cx.listener(|this, _, _, _| this.start_hermes_pick()),
                ))
                .child(btn("hermes-apply","적용".into(),pal().green,80.,true,cx.listener(|this,_,_,_|{this.apply_hermes();})))
                .into_any_element(),
        );

            path_children
        } else {
            Vec::new()
        };

        let active = if self.preset_open {
            1
        } else if self.hw_open {
            2
        } else if self.bench_open {
            3
        } else if self.tools_open {
            4
        } else {
            0
        };
        // v1.3.1: 내비 목록만 스크롤 영역으로 분리 — 하단 버튼·테마 메뉴는 항상 보이게 고정
        let mut nav_scroll = div()
            .id("nav-scroll")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll();
        nav_scroll = nav_scroll.child(btn(
            "nav-toggle",
            if rail { "☰" } else { "☰   접기" }.into(),
            pal().text_sub,
            -1.,
            true,
            cx.listener(|this, _, _, _| {
                this.nav_collapsed = !this.nav_collapsed;
                save_setting(
                    "nav_collapsed",
                    if this.nav_collapsed { "1" } else { "0" },
                );
            }),
        ));
        for (i, (glyph, label, short)) in [
            ("◎", "서버 현황", "서버"),
            ("◈", "프리셋", "목록"),
            ("✦", "스펙 추천", "추천"),
            ("↹", "벤치마크", "측정"),
            ("⌸", "경로 및 패키지", "경로"),
        ]
        .into_iter()
        .enumerate()
        {
            let chosen = active == i;
            nav_scroll = nav_scroll.child(
                div()
                    .id(SharedString::from(format!("nav-{i}")))
                    .h(px(42.))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(col(
                        if chosen { pal().accent } else { pal().card },
                        if chosen { 0.2 } else { 0.38 },
                    ))
                    .text_color(col(if chosen { pal().accent } else { pal().text }, 1.))
                    .text_size(px(if compact { 12. } else { 13. }))
                    .font_weight(FontWeight(if chosen { 700. } else { 500. }))
                    .hover(|d| d.bg(col(pal().accent, 0.13)))
                    .tooltip(tip(label))
                    .on_click(cx.listener(move |this, _, win, cx| {
                        this.select_section(i, win);
                        cx.notify();
                    }))
                    .child(if compact {
                        short.to_string()
                    } else {
                        format!("{glyph}   {label}")
                    }),
            );
        }
        let side = |glyph: &str, label: &str, short: &str| {
            if compact {
                short.to_string()
            } else {
                format!("{glyph}   {label}")
            }
        };
        let nav = div()
            .id("navigation")
            // v1.3.1b: 창폭 12.5% 비율(150~232 clamp) / 접힘 시 아이콘 레일 56px
            .when(!rail, |d| {
                d.w(DefiniteLength::Fraction(0.125))
                    .min_w(px(150.))
                    .max_w(px(232.))
            })
            .when(rail, |d| d.w(px(56.)))
            .h(vh)
            .flex_shrink_0()
            .flex()
            .flex_col()
            .p_2()
            .gap_2()
            .bg(col(pal().sidebar, 1.))
            .border_r_1()
            .border_color(col(pal().border, 1.))
            .child(nav_scroll)
            .child(btn(
                "b-restore",
                side("↺", "백업 복원", "복원"),
                pal().amber,
                -1.,
                !busy,
                cx.listener(|this, _, _, _| this.open_restore()),
            ))
            .child(btn(
                "b-openbase",
                side("⌔", "설치 폴더", "폴더"),
                pal().text_sub,
                -1.,
                true,
                cx.listener(|this, _, _, _| this.open_base()),
            ))
            .child(btn(
                "b-openlogs",
                side("▤", "서버 로그 폴더", "로그"),
                pal().text_sub,
                -1.,
                true,
                cx.listener(|this, _, _, _| this.open_logs()),
            ))
            .child(btn(
                "b-hermes",
                side("◉", "Hermes 실행", "AI"),
                pal().purple,
                -1.,
                true,
                cx.listener(|this, _, _, _| this.launch_hermes()),
            ))
            .child(
                div()
                    .h(px(1.))
                    .my_1()
                    .flex_shrink_0()
                    .bg(col(pal().border, 1.)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(col(pal().text_sub, 1.))
                    .child("테마"),
            )
            .child(
                // GPUI flex 행은 항목을 컨테이너 폭으로 축소하지 않는다 — 고정폭 + 절상으로
                // 좁은 창/컴팩트 모드에서도 구분선을 넘지 않고 줄바꿈된다 (v1.3.1a).
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .flex_shrink_0()
                    .child(theme_chip(cx, 0, "기관"))
                    .child(theme_chip(cx, 1, "노트"))
                    .child(theme_chip(cx, 2, "중립")),
            );
        let adv_btn = btn(
            "toggle-adv",
            if self.adv_open {
                "고급 설정 닫기"
            } else {
                "고급 설정"
            }
            .into(),
            pal().accent,
            130.,
            true,
            cx.listener(|this, _, _, cx| {
                this.adv_open = !this.adv_open;
                cx.notify();
            }),
        );
        // 제어 카드
        let mut ctl_children = vec![];
        ctl_children.push(
            div()
                .w_full()
                .max_w(px(1440.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(btn(
                    "b-start",
                    "서버 시작".into(),
                    pal().green,
                    110.0,
                    !busy && !up,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Start,
                        })
                    }),
                ))
                .child(btn(
                    "b-stop",
                    "중지".into(),
                    pal().red,
                    80.0,
                    !busy && up,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Stop,
                        })
                    }),
                ))
                .child(btn(
                    "b-restart",
                    "재시작".into(),
                    pal().amber,
                    90.0,
                    !busy && up,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Restart,
                        })
                    }),
                ))
                .child(btn(
                    "b-save",
                    "설정 저장".into(),
                    pal().accent,
                    105.0,
                    !busy,
                    cx.listener(|this, _, _, _| this.do_save_only()),
                ))
                .into_any_element(),
        );
        // 모델 카드
        let mut model_children = Vec::new();
        let model_rows: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mark = if r.enabled { "☑" } else { "☐" };
                let mark_color = if r.enabled { pal().green } else { pal().text_sub };
                let file = base_name(&r.path).to_string();
                let alias_disp = format!("별칭  {}", r.alias);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .bg(col(pal().inset, if r.enabled { 0.8 } else { 0.4 }))
                    .rounded(px(8.0))
                    .child(
                        div()
                            .id(ElementId::from(SharedString::from(format!("mtoggle{i}"))))
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .cursor_pointer()
                            .tooltip(tip(r.path.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_row(i);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(col(mark_color, 1.0))
                                    .child(mark),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_size(px(12.5))
                                    .text_color(col(pal().text, 1.0))
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(file),
                            ),
                    )
                    .child(
                        div()
                            .id(ElementId::from(SharedString::from(format!("malias{i}"))))
                            .w(px(285.0))
                            .tooltip(tip(r.alias.clone()))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .text_color(col(pal().accent, 1.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_edit(i, true, window);
                                cx.notify();
                            }))
                            .child(alias_disp),
                    )
                    .child(
                        div()
                            .id(ElementId::from(SharedString::from(format!("temp{i}"))))
                            .w(px(100.0))
                            .text_size(px(12.5))
                            .text_color(col(pal().amber, 1.0))
                            .cursor_pointer()
                            .tooltip(tip("클릭하여 온도 수정 · 비워 두면 기본값 사용"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_edit(i, false, window);
                                cx.notify();
                            }))
                            .child(format!(
                                "온도  {}",
                                if r.temp.is_empty() { "기본" } else { &r.temp }
                            )),
                    )
                    .child(
                        div()
                            .w(px(80.0))
                            .text_size(px(12.0))
                            .text_color(col(pal().text_sub, 1.0))
                            .child(if r.size == 0.0 {
                                "파일 없음".into()
                            } else {
                                format!("{:.1} GB", r.size)
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        model_children.extend(model_rows);
        if rows.is_empty() {
            model_children.push(
                div()
                    .text_size(px(12.0))
                    .text_color(col(pal().text_sub, 1.0))
                    .child("models 폴더에서 .basalt 파일을 찾지 못했어요. 경로를 확인해주세요.")
                    .into_any_element(),
            );
        }

        // 의존성 카드
        let dep_children = if self.tools_open {
            vec![
                lb("Python 패키지 목록 경로 · 비우면 설치 폴더의 requirements.txt 사용"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(field_box(
                        "f-req",
                        self.displayed_input(5),
                        focus == Some(Field::Req),
                        520.0,
                        5,
                        self.slot_handles[5].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Req);
                            this.caret[5] = utf16len(&this.req);
                            let h = this.slot_handles[5].clone();
                            window.focus(&h);
                        }),
                    ))
                    .child(btn(
                        "b-rescan",
                        "검사".into(),
                        pal().accent,
                        90.0,
                        !self.scanning,
                        cx.listener(|this, _, _, _| this.scan_deps()),
                    ))
                    .child(btn(
                        "b-install",
                        "설치".into(),
                        pal().amber,
                        90.0,
                        !self.scanning,
                        cx.listener(|this, _, _, _| this.install_deps()),
                    ))
                    .into_any_element(),
                multiline(&self.deps_msg, 11.5, pal().text_sub, false),
                {
                    let dl = self.deps_lines.clone();
                    let cell = |s: &String| {
                        let c = if s.starts_with('\u{2714}') {
                            pal().green
                        } else if s.starts_with('\u{26a0}') {
                            pal().amber
                        } else {
                            pal().red
                        };
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(col(c, 1.0))
                                    .child(s.clone()),
                            )
                            .into_any_element()
                    };
                    let col_of = |idx: Vec<usize>| -> AnyElement {
                        let mut col = div().flex().flex_col().gap_px().flex_1().min_w_0();
                        for i in idx {
                            col = col.child(cell(&dl[i]));
                        }
                        col.into_any_element()
                    };
                    let left: Vec<usize> = (0..dl.len()).step_by(2).collect();
                    let right: Vec<usize> = (1..dl.len()).step_by(2).collect();
                    div()
                        .flex()
                        .gap_2()
                        .w_full()
                        .flex_shrink_0()
                        .child(col_of(left))
                        .when(!right.is_empty(), |d| d.child(col_of(right)))
                        .into_any_element()
                },
            ]
        } else {
            Vec::new()
        };

        // 서버 설정 카드
        let cfg_children = vec![div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("호스트"))
                    .child(field_box(
                        "f-host",
                        self.displayed_input(1),
                        focus == Some(Field::Host),
                        140.0,
                        1,
                        self.slot_handles[1].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Host);
                            this.caret[1] = utf16len(&this.host);
                            let h = this.slot_handles[1].clone();
                            window.focus(&h);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("포트"))
                    .child(field_box(
                        "f-port",
                        self.displayed_input(2),
                        focus == Some(Field::Port),
                        90.0,
                        2,
                        self.slot_handles[2].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Port);
                            this.caret[2] = utf16len(&this.port);
                            let h = this.slot_handles[2].clone();
                            window.focus(&h);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("컨텍스트 · 토큰"))
                    .child(field_box(
                        "f-ctx",
                        self.displayed_input(3),
                        focus == Some(Field::Ctx),
                        110.0,
                        3,
                        self.slot_handles[3].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Ctx);
                            this.caret[3] = utf16len(&this.ctx);
                            let h = this.slot_handles[3].clone();
                            window.focus(&h);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("VRAM 예약 · MiB"))
                    .child(field_box(
                        "f-vram",
                        self.displayed_input(4),
                        focus == Some(Field::Vram),
                        110.0,
                        4,
                        self.slot_handles[4].clone(),
                        entity.clone(),
                        cx.listener(move |this, _, window, _| {
                            this.focus = Some(Field::Vram);
                            this.caret[4] = utf16len(&this.vram);
                            let h = this.slot_handles[4].clone();
                            window.focus(&h);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("Vision"))
                    .child(btn(
                        "b-vision",
                        if vision.is_empty() {
                            "기본 (off)".into()
                        } else {
                            vision
                        },
                        pal().accent,
                        150.0,
                        true,
                        cx.listener(|this, _, window, _| {
                            this.open_cfg_edit("engine.vision", "Vision", window)
                        }),
                    )),
            )
            .child(div().flex_1())
            .child(adv_btn)
            .into_any_element()];

        // 자원 카드
        let vram_txt = self
            .gpu
            .map(|(_, u, t)| format!("{u:.1} / {t:.1} GiB"))
            .unwrap_or_else(|| "—".into());
        let vram_frac = self
            .gpu
            .map(|(_, u, t)| if t > 0.0 { (u / t) as f32 } else { 0.0 })
            .unwrap_or(0.0);
        let res_children = vec![
            meter(
                "CPU",
                self.cpu
                    .map(|c| format!("{c:.0}%"))
                    .unwrap_or_else(|| "—".into()),
                self.cpu.unwrap_or(0.0) as f32 / 100.0,
                pal().accent,
            ),
            meter(
                "RAM",
                self.ram
                    .map(|(u, t)| format!("{u:.1} / {t:.1} GiB"))
                    .unwrap_or_else(|| "—".into()),
                self.ram
                    .map(|(u, t)| if t > 0.0 { (u / t) as f32 } else { 0.0 })
                    .unwrap_or(0.0),
                pal().amber,
            ),
            meter(
                "GPU",
                self.gpu
                    .map(|(v, _, _)| format!("{v:.0}%"))
                    .unwrap_or_else(|| "—".into()),
                self.gpu.map_or(0., |(v, _, _)| v as f32 / 100.),
                pal().purple,
            ),
            meter("VRAM", vram_txt, vram_frac, pal().green),
            meter(
                "Prefill",
                if self.pf_n > 0 {
                    format!("{:.0} tok/s ({}p)", self.pf, self.pf_n)
                } else {
                    "대기".into()
                },
                if self.best_pf > 0.0 {
                    (self.pf / self.best_pf) as f32
                } else {
                    0.0
                },
                pal().accent,
            ),
            meter(
                "Decode",
                if self.dc_n > 0 {
                    format!("{:.1} tok/s ({}t)", self.dc, self.dc_n)
                } else {
                    "대기".into()
                },
                if self.best_dc > 0.0 {
                    (self.dc / self.best_dc) as f32
                } else {
                    0.0
                },
                pal().green,
            ),
        ];

        // v1.3.0 P1: 서버 현황 상단 카드 — 단계/모델/가동/요청 + 로딩 진행 + 자원 추이 + 컨텍스트 슬롯
        let now = win::now_unix();
        let snap = self.snap.clone();
        let phase_color: u32 = match snap.as_ref().map(|s| &s.phase) {
            Some(status::Phase::Ready) => pal().green,
            Some(status::Phase::Loading { .. }) => pal().accent,
            Some(status::Phase::Waking) | Some(status::Phase::Handshake) | Some(status::Phase::WaitingModel) => pal().amber,
            _ => pal().text_sub,
        };
        let mut stat_children: Vec<AnyElement> = Vec::new();
        {
            let mut row = div().flex().flex_wrap().items_center().gap_3().flex_shrink_0();
            row = row.child(
                div()
                    .text_size(px(15.0))
                    .text_color(col(phase_color, 1.0))
                    .child(self.status_label.clone()),
            );
            if let Some(s) = &snap {
                if !s.model.is_empty() {
                    row = row.child(chip(s.model.clone(), pal().accent));
                }
                if let Some(u) = s.uptime_s {
                    row = row.child(chip(format!("가동 {}", status::fmt_uptime(u)), pal().text_sub));
                }
                row = row.child(chip(
                    format!("실행 {} · 대기 {}", s.running.unwrap_or(0), s.queued.unwrap_or(0)),
                    if s.queued.unwrap_or(0) > 0 { pal().amber } else { pal().green },
                ));
            }
            let age_txt = if self.last_ok_at == 0.0 {
                "조회 전".to_string()
            } else if now - self.last_ok_at > 5.0 {
                format!("연결 끊김 · {}", status::fmt_age(now, self.last_ok_at))
            } else {
                format!("정상 · {}", status::fmt_age(now, self.last_ok_at))
            };
            row = row.child(chip(
                age_txt,
                if self.up && self.last_ok_at > 0.0 && now - self.last_ok_at <= 5.0 { pal().green } else { pal().amber },
            ));
            stat_children.push(row.into_any_element());
        }
        // 로딩 진행: 존재하는 값만, 속도는 증가 표본 충분 시에만 (LoadTrace 규칙)
        if let Some(status::Phase::Loading { kind, percent, gib }) = snap.as_ref().map(|s| s.phase.clone()) {
            let mut parts: Vec<String> = Vec::new();
            if kind.as_deref() == Some("wake") {
                parts.push("절전 해제".into());
            }
            if let Some(g) = gib {
                parts.push(format!("{g:.1} GiB"));
            }
            if self.load_started > 0.0 {
                parts.push(format!("경과 {}", status::fmt_uptime(now - self.load_started)));
            }
            match self.load_prog {
                Some((_, Some(eta))) => parts.push(format!("예상 잔여 {}", status::fmt_uptime(eta))),
                Some((_, None)) => parts.push("속도 표본 수집 중".into()),
                None => parts.push("진행률 수치 없음 · 단계만 표시".into()),
            }
            stat_children.push(meter("모델 로딩", parts.join("  ·  "), percent.unwrap_or(0.0) as f32 / 100.0, pal().accent));
        }
        // 자원 추이(60초 메모리) + 센서 첫값
        {
            let mut row = div().flex().flex_wrap().items_center().gap_3().flex_shrink_0();
            row = row.child(lb(&format!("GPU 추이 60초  {}", spark(&self.gpu_trend))));
            row = row.child(lb(&format!("CPU 추이 60초  {}", spark(&self.cpu_trend))));
            stat_children.push(row.into_any_element());
            if let Some(m) = snap.as_ref().and_then(|s| s.machine.clone()) {
                let mut sens: Vec<String> = Vec::new();
                if let Some(n) = &m.gpu_name {
                    sens.push(n.clone());
                }
                if let Some(t) = m.gpu_temp {
                    sens.push(format!("{t:.0}°C"));
                }
                if let Some(p) = m.gpu_power {
                    sens.push(format!("{p:.0}W"));
                }
                if let (Some(u), Some(t)) = (m.gpu_used_mib, m.gpu_total_mib) {
                    if t > 0.0 {
                        sens.push(format!("VRAM {}/{} MiB", status::fmt_ko(u as u64), status::fmt_ko(t as u64)));
                    }
                }
                if let (Some(u), Some(t)) = (m.ram_used, m.ram_total) {
                    if t > 0.0 {
                        sens.push(format!("RAM {u:.1} / {t:.1} GiB"));
                    }
                }
                if !sens.is_empty() {
                    stat_children.push(lb(&sens.join("  ·  ")));
                }
            }
        }
        // 컨텍스트 (GET /slots) — 슬롯별 비율·잔여량, 합산 금지
        stat_children.push(lb("컨텍스트 (슬롯별 · 합산하지 않음)"));
        if let Some(err) = &self.slots_err {
            stat_children.push(multiline(
                &format!("슬롯 정보를 가져오지 못했어요: {err}\n서버 상태와 자원은 계속 표시합니다."),
                12.0,
                pal().amber,
                false,
            ));
        } else if self.slots.is_empty() {
            stat_children.push(lb(if self.up { "슬롯 정보 대기 중…" } else { "서버가 꺼져 있어요" }));
        } else {
            for sl in self.slots.iter().take(8) {
                let w = sl.warn();
                let busy = if sl.processing { "처리 중" } else { "유휴" };
                // rc2 P1-1카드: 값 0과 '수신되지 않음'을 구분해 표시한다. 누락을
                // 0으로 계산하면 잔여량이 한도 전체로 부풀려져 안심 화면이 된다.
                let line = match (sl.pct(), sl.missing_reason()) {
                    (Some(p), _) => format!(
                        "#{} {busy}  {} / {} ({:.1}%)  잔여 {}  {}",
                        sl.id,
                        sl.ctx_used.map(status::fmt_ko).unwrap_or_else(|| "미수신".into()),
                        status::fmt_ko(sl.n_ctx),
                        p,
                        sl.remaining().map(status::fmt_ko).unwrap_or_default(),
                        w.label(),
                    ),
                    (None, Some(r)) => format!("#{} {busy}  잔여 계산 생략 · {r}", sl.id),
                    (None, None) => format!("#{} {busy}", sl.id),
                };
                stat_children.push(multiline(&line, 12.0, w.color(), false));
            }
            if self.slots.len() > 8 {
                stat_children.push(lb(&format!("… 외 {}개 슬롯", self.slots.len() - 8)));
            }
        }
        stat_children.push(btn(
            "b-diag",
            if self.diag_open { "상세 진단 ▴" } else { "상세 진단 ▾" }.into(),
            pal().text_sub,
            120.0,
            // rc2 P1-1카드: 열람을 차단하지 않는다. 후보본은 다섯 번째 인자(enabled)가
            // false 고정이라 버튼이 회색으로 뜨고 diag_open 토글 자체가 도달 불가였다.
            true,
            cx.listener(|this, _, _, _| this.diag_open = !this.diag_open),
        ));
        if self.diag_open {
            if let Some(s) = &snap {
                if let (Some(p), Some(g)) = (s.last_prompt_tok_s, s.last_gen_tok_s) {
                    let at = s
                        .last_at
                        .map(|t| status::fmt_age(now, t))
                        .unwrap_or_else(|| "시각 모름".into());
                    stat_children.push(lb(&format!(
                        "마지막 요청: 프롬프트 {p:.0} tok/s · 생성 {g:.1} tok/s · 측정 {at} (실시간 값과 구분)"
                    )));
                }
                if let Some(m) = &s.machine {
                    let mut missing: Vec<&str> = Vec::new();
                    if m.gpu_util.is_none() {
                        missing.push("GPU 사용률");
                    }
                    if m.gpu_temp.is_none() {
                        missing.push("온도");
                    }
                    if m.gpu_power.is_none() {
                        missing.push("전력");
                    }
                    if m.ram_total.is_none() {
                        missing.push("RAM");
                    }
                    if !missing.is_empty() {
                        stat_children.push(lb(&format!("센서 없음: {} — 이 항목은 표시하지 않아요", missing.join(", "))));
                    }
                }
                if s.ctx_native.is_none() {
                    stat_children.push(lb("컨텍스트 한도(native) 값이 없어요 — 엔진 버전 차이에 따른 표시 생략"));
                }
            }
            let diags = status::diagnose(self.logs.make_contiguous());
            if diags.is_empty() {
                stat_children.push(lb("최근 로그에서 진단된 오류 없음"));
            }
            for (title, msg) in diags {
                stat_children.push(multiline(&format!("{title}: {msg}"), 12.0, pal().red, false));
            }
            stat_children.push(lb(&format!("원본 로그 위치: {}\\logs", self.paths().base.display())));
        }

        // 로그 카드
        let total = self.logs.len();
        let end = total.saturating_sub(self.tail_skip);
        let start = end.saturating_sub(LOG_ROWS);
        let log_lines: Vec<AnyElement> = self
            .logs
            .iter()
            .skip(start)
            .take(end - start)
            .map(|l| {
                div()
                    .text_size(px(12.0))
                    .text_color(col(pal().text, 0.9))
                    .flex_shrink_0()
                    .h(px(17.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(l.clone())
                    .into_any_element()
            })
            .collect();
        let log_children = vec![div()
            .id("logbox")
            .h(px(160.0))
            .flex()
            .flex_col()
            .gap_px()
            .p_2()
            .bg(col(pal().inset, 1.0))
            .rounded(px(8.0))
            .overflow_hidden()
            .font_family("Consolas")
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                let y = f32::from(ev.delta.pixel_delta(px(48.)).y);
                let step = (y.abs() / 16.).ceil() as usize;
                let old = this.tail_skip;
                if y > 0. {
                    this.tail_skip = (old + step).min(this.logs.len().saturating_sub(LOG_ROWS));
                } else {
                    this.tail_skip = old.saturating_sub(step);
                }
                if old != this.tail_skip {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when(total == 0, |d| {
                d.child(lb(if up {
                    "기존 서버에 연결했습니다. 이전 기록은 로그 폴더에서 확인하세요."
                } else {
                    "여기에서 서버를 시작하면 로그가 표시됩니다."
                }))
            })
            .children(log_lines)
            .into_any_element()];

        // 모달
        let overlay: Option<AnyElement> = modal.map(|m| match m {
            Modal::RawLog { text } => modal_card("원시 로그", pal().accent, text.lines().map(|line|multiline(line,12.,pal().text,false)).collect(),
                vec![btn("raw-folder","로그 폴더".into(),pal().text_sub,112.,true,cx.listener(|this,_,_,_|this.open_bench_logs())),
                btn("raw-close","닫기".into(),pal().accent,84.,true,cx.listener(|this,_,_,_|this.modal=None))]),
            Modal::Note { text } => modal_card(
                "알림",
                pal().accent,
                text.split('\n')
                    .map(|ln| {
                        div()
                            .text_size(px(13.0))
                            .text_color(col(pal().text, 1.0))
                            .child(ln.to_string())
                            .into_any_element()
                    })
                    .collect(),
                vec![btn(
                    "m-ok",
                    "확인".into(),
                    pal().accent,
                    90.0,
                    true,
                    cx.listener(|this, _, _, _| this.modal = None),
                )],
            ),
            Modal::Confirm { kind } => {
                let (title, text, acc) = match kind {
                    ConfirmKind::Start => ("시작 확인", "설정을 저장하고 서버를 시작할까요?", pal().green),
                    ConfirmKind::Stop => (
                        "중지 확인",
                        "Basalt 서버를 중지하시겠습니까?\n이 서버로 Hermes 채팅이 구동 중이면 대화가 끊깁니다.",
                        pal().red,
                    ),
                    ConfirmKind::Restart => (
                        "재시작 확인",
                        "설정을 저장하고 서버를 재시작할까요?\n이 서버로 Hermes 채팅이 구동 중이면 대화가 끊깁니다.",
                        pal().red,
                    ),
                    ConfirmKind::SaveStrip => (
                        "주석 제거 경고",
                        "이 설정 파일에는 // 주석이 있습니다.\nGUI에서 편집해 저장하면 주석이 모두 사라집니다.\n저장 직전 원본은 자동으로 백업됩니다.\n\n그래도 저장할까요? (취소 시 파일은 그대로입니다)",
                        pal().amber,
                    ),
                    // v1.3.0 rc2 P0-a: 복원도 주석을 지운다 — 저장과 형평성 맞게 먼저 고지.
                    ConfirmKind::RestoreStrip => (
                        "주석 손실 고지",
                        "마지막 정상 설정으로 복원하면 현재 파일의 // 주석이 모두 사라집니다.\n현재 파일은 복원 직전 자동 백업으로 남습니다.\n\n그래도 복원할까요? (취소 시 파일은 그대로입니다)",
                        pal().amber,
                    ),
                };
                modal_card(
                    title,
                    acc,
                    text.split('\n')
                        .map(|ln| {
                            div()
                                .text_size(px(13.0))
                                .text_color(col(pal().text, 1.0))
                                .child(ln.to_string())
                                .into_any_element()
                        })
                        .collect(),
                    vec![
                        btn(
                            "m-cancel",
                            "취소".into(),
                            pal().text_sub,
                            90.0,
                            true,
                            // v1.3.0 rc2 P0-a: 확인 모달 취소는 동의 티켓도 폐기 (수용
                            // 기준 '취소·실패·경로 변경 때 폐기').
                            cx.listener(|this, _, _, _| {
                                this.strip_pending = None;
                                this.strip_grant = None;
                                this.modal = None;
                            }),
                        ),
                        btn(
                            "m-yes",
                            "예".into(),
                            acc,
                            90.0,
                            true,
                            cx.listener(|this, _, _, _| this.confirm_ok()),
                        ),
                    ],
                )
            }
            Modal::CfgEdit { path, label } => modal_card(
                &format!("{label} 수정"),
                pal().accent,
                vec![
                    div()
                        .text_size(px(12.0))
                        .text_color(col(pal().text_sub, 1.0))
                        .child(format!(
                            "{path} · 비우면 기본값 사용\n{}",cfg_desc(&path)
                        ))
                        .into_any_element(),
                    div()
                        .id(ElementId::from("f-cfg"))
                        .track_focus(&self.slot_handles[SLOT_MODAL])
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .px_2()
                        .bg(col(pal().inset, 1.0))
                        .border_1()
                        .border_color(col(pal().accent, 1.0))
                        .rounded(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(pal().text, 1.0))
                                .child(self.displayed_input(SLOT_MODAL)),
                        )
                        .child(InputBridge {
                            fh: self.slot_handles[SLOT_MODAL].clone(),
                            dash: entity.clone(),
                            slot: SLOT_MODAL,
                        })
                        .into_any_element(),
                    multiline(if self.edit_error.is_empty(){"확인 후 ‘설정 저장’을 눌러 파일에 반영하세요."}else{&self.edit_error},12.,if self.edit_error.is_empty(){pal().text_sub}else{pal().red},false),
                ],
                vec![
                    btn(
                        "m-cfg-cancel",
                        "취소".into(),
                        pal().text_sub,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.modal = None),
                    ),
                    btn(
                        "m-cfg-ok",
                        "확인".into(),
                        pal().green,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.commit_edit()),
                    ),
                ],
            ),
            Modal::EditRow {
                idx: _,
                alias_mode,

            } => modal_card(
                if alias_mode { "별칭 수정" } else { "온도 수정" },
                pal().accent,
                vec![
                    div()
                        .text_size(px(12.0))
                        .text_color(col(pal().text_sub, 1.0))
                        .child(if alias_mode {
                            "모델 별칭 · Enter로 확인, Esc로 취소"
                        } else {
                            "온도 · 0 이상의 숫자, 비우면 기본값 사용"
                        })
                        .into_any_element(),
                    div()
                        .id(ElementId::from("f-modal"))
                        .track_focus(&self.slot_handles[SLOT_MODAL])
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .px_2()
                        .bg(col(pal().inset, 1.0))
                        .border_1()
                        .border_color(col(pal().accent, 1.0))
                        .rounded(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(pal().text, 1.0))
                                .child(self.displayed_input(SLOT_MODAL)),
                        )
                        .child(InputBridge {
                            fh: self.slot_handles[SLOT_MODAL].clone(),
                            dash: entity.clone(),
                            slot: SLOT_MODAL,
                        })
                        .into_any_element(),
                    multiline(if self.edit_error.is_empty(){"확인 후 ‘설정 저장’을 눌러 파일에 반영하세요."}else{&self.edit_error},12.,if self.edit_error.is_empty(){pal().text_sub}else{pal().red},false),
                ],
                vec![
                    btn(
                        "m-cancel2",
                        "취소".into(),
                        pal().text_sub,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.modal = None),
                    ),
                    btn(
                        "m-ok2",
                        "확인".into(),
                        pal().green,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.commit_edit()),
                    ),
                ],
            ),
            Modal::PresetDetail { code } => match self.find_preset(&code) {
                None => modal_card(
                    "프리셋 상세",
                    pal().red,
                    vec![lb("프리셋을 찾을 수 없어요. 삭제되었을 수 있어요.")],
                    vec![btn("m-pd-x", "닫기".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None))],
                ),
                Some(p) => {
                    let fav = self.favorites.iter().any(|c| *c == p.code);
                    let mut body: Vec<AnyElement> = vec![
                        lb(&format!("모델: {}", if p.model.is_empty() { "(확인 불가)" } else { &p.model })),
                        lb(&format!("파일: {}", if p.pack.is_empty() { "(확인 불가)" } else { &p.pack })),
                        lb(&format!(
                            "GPU: {} GiB · RAM: {} · 방식: {} · 동시 요청: {}",
                            if p.gpus.is_empty() { "확인 불가".to_string() } else { p.gpus.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(" + ") },
                            p.ram.map(|r| format!("{r} GB")).unwrap_or_else(|| "미지정".into()),
                            p.mode,
                            p.parallel
                        )),
                        lb(&format!(
                            "문맥: {}K · KV: {} · 이미지: {}",
                            p.ctx,
                            if p.kv.is_empty() { "미지정".to_string() } else { p.kv.clone() },
                            if p.img { "지원" } else { "미확인" }
                        )),
                    ];
                    if !p.note.is_empty() {
                        body.push(multiline(&format!("메모: {}", p.note), 12.0, pal().text_sub, false));
                    }
                    if !p.guide.is_empty() {
                        body.push(multiline(&format!("안내: {}", p.guide), 12.0, pal().text_sub, false));
                    }
                    if p.kind == presets::KIND_NOW && !p.personal {
                        body.push(multiline("내장 '현재 설정'은 카탈로그 작성 당시 스냅샷입니다 — 이 PC의 실제 설정과 다를 수 있어요.", 12.0, pal().amber, false));
                    }
                    let code_fav = p.code.clone();
                    let code_clone = p.code.clone();
                    modal_card(
                        &format!("프리셋 상세 · {} · {}", p.kind, p.title),
                        pal().accent,
                        body,
                        vec![
                            btn(
                                "m-pd-fav",
                                if fav { "★ 즐겨찾기 해제".into() } else { "☆ 즐겨찾기".into() },
                                pal().amber,
                                130.0,
                                true,
                                cx.listener(move |this, _, _, _| this.toggle_fav(&code_fav)),
                            ),
                            btn(
                                "m-pd-clone",
                                "개인 복제".into(),
                                pal().purple,
                                100.0,
                                true,
                                cx.listener(move |this, _, _, _| this.clone_preset(&code_clone)),
                            ),
                            btn("m-pd-apply", "적용…".into(), pal().green, 90.0, true, cx.listener(move |this, _, _, _| this.open_preset_apply(code.clone()))),
                            btn("m-pd-x2", "닫기".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None)),
                        ],
                    )
                }
            },
            Modal::PresetApply { code, target } => match self.find_preset(&code) {
                None => modal_card(
                    "프리셋 적용",
                    pal().red,
                    vec![lb("프리셋을 찾을 수 없어요.")],
                    vec![btn("m-pa-x", "닫기".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None))],
                ),
                Some(p) => {
                    let n_rows = self.rows.len();
                    let t = target.min(n_rows.saturating_sub(1));
                    let rowinfo = self.rows.get(t).cloned();
                    let plan = match &rowinfo {
                        Some(r) => presets::plan_apply(&p, &self.cfg, &r.path, r.entry.as_ref(), r.enabled, &r.temp),
                        None => presets::ApplyPlan::default(),
                    };
                    let target_name = rowinfo
                        .as_ref()
                        .map(|r| base_name(&r.path).to_string())
                        .unwrap_or_else(|| "(모델 없음)".into());
                    let mut body: Vec<AnyElement> = vec![multiline(
                        &format!("프리셋: {} · {}", p.kind, p.title),
                        13.0,
                        pal().text,
                        true,
                    )];
                    body.push(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(btn("m-pa-prev", "◀".into(), pal().text_sub, 40.0, n_rows > 1, cx.listener(move |this, _, _, _| {
                                if let Some(Modal::PresetApply { target, .. }) = &mut this.modal {
                                    *target = (*target + n_rows - 1) % n_rows.max(1);
                                }
                            })))
                            .child(div().flex_1().min_w_0().child(multiline(&format!("적용 대상  {target_name}"), 12.5, pal().text, false)))
                            .child(btn("m-pa-next", "▶".into(), pal().text_sub, 40.0, n_rows > 1, cx.listener(move |this, _, _, _| {
                                if let Some(Modal::PresetApply { target, .. }) = &mut this.modal {
                                    *target = (*target + 1) % n_rows.max(1);
                                }
                            })))
                            .into_any_element(),
                    );
                    if plan.diff.is_empty() {
                        body.push(lb("바뀌는 값이 없어요 — 지금 초안과 같습니다."));
                    }
                    for d in &plan.diff {
                        body.push(lb(&format!("[{}] {} : {} → {}", d.zone, d.key, d.old, d.new)));
                    }
                    for w in &plan.warnings {
                        body.push(multiline(w, 12.0, pal().amber, false));
                    }
                    body.push(multiline("편집 초안에만 반영됩니다 — '설정 저장'을 누르기 전까지는 파일에 쓰지 않습니다.", 12.0, pal().green, false));
                    let code_ok = p.code.clone();
                    modal_card(
                        "프리셋 적용 · 변경 전후 비교",
                        pal().green,
                        body,
                        vec![
                            btn("m-pa-cancel", "취소".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None)),
                            btn("m-pa-ok", "초안에 반영".into(), pal().green, 120.0, !self.rows.is_empty(), cx.listener(move |this, _, _, _| this.apply_preset_now(&code_ok, t))),
                        ],
                    )
                }
            },
            Modal::PresetSave => modal_card(
                "개인 프리셋 저장",
                pal().purple,
                vec![
                    div().flex().gap_2().items_center()
                        .child(btn("save-prev", "◀".into(), pal().text_sub, 40.0, rows.len()>1, cx.listener(|this,_,_,_| {
                            this.p_target=(this.p_target+this.rows.len()-1)%this.rows.len();
                        })))
                        .child(div().flex_1().min_w_0().child(lb(&format!("대상  {}", rows.get(self.p_target).map(|r| base_name(&r.path)).unwrap_or("미선택")))))
                        .child(btn("save-next", "▶".into(), pal().text_sub, 40.0, rows.len()>1, cx.listener(|this,_,_,_| {
                            this.p_target=(this.p_target+1)%this.rows.len();
                        }))).into_any_element(),
                    lb("선택한 모델의 초안을 개인 프리셋으로 저장합니다."),
                    div()
                        .id(ElementId::from("f-psave"))
                        .track_focus(&self.slot_handles[SLOT_MODAL])
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .px_2()
                        .bg(col(pal().inset, 1.0))
                        .border_1()
                        .border_color(col(pal().accent, 1.0))
                        .rounded(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(pal().text, 1.0))
                                .child(self.displayed_input(SLOT_MODAL)),
                        )
                        .child(InputBridge {
                            fh: self.slot_handles[SLOT_MODAL].clone(),
                            dash: entity.clone(),
                            slot: SLOT_MODAL,
                        })
                        .into_any_element(),
                    multiline(if self.edit_error.is_empty() {"이름을 입력하고 Enter로 확인하세요 (1~60자)."} else { &self.edit_error },12.,if self.edit_error.is_empty(){pal().text_sub}else{pal().red},false),
                ],
                vec![
                    btn("m-ps-cancel", "취소".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None)),
                    btn("m-ps-ok", "저장".into(), pal().purple, 90.0, true, cx.listener(|this, _, _, _| this.commit_edit())),
                ],
            ),
            Modal::Restore { sel } => {
                // rc2 P1-1/P1-2카드: 목록에 유효한 선택이 있으면 조작 버튼을 활성으로
                // 둔다. 후보본은 보관함 이동/A/B/전체 보기 4개가 enabled=false 고정이라
                // 모달이 열려도 조작 자체가 도달 불가였다.
                let has_sel = self.backups.get(sel).is_some();
                let mut body: Vec<AnyElement> = vec![lb(
                    "복원할 백업을 고르세요 · 복원 직전 설정도 백업으로 남습니다 · 서버 재시작부터 적용됩니다",
                )];
                let shown = if self.bak_all { self.backups.len() } else { 10.min(self.backups.len()) };
                for (i, b) in self.backups.iter().enumerate().take(shown) {
                    let name = b.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let mark = match (self.bak_a, self.bak_b) {
                        (Some(a), Some(bx)) if a == i && bx == i => "A·B",
                        (Some(a), _) if a == i => "A",
                        (_, Some(bx)) if bx == i => "B",
                        _ => "",
                    };
                    body.push(
                        div()
                            .id(ElementId::Name(format!("rsrow::{i}").into()))
                            .flex()
                            .items_center()
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .rounded(px(6.0))
                            .bg(if i == sel { col(pal().green, 0.15) } else { col(pal().inset, 0.4) })
                            .on_click(cx.listener(move |this, _, _, _| this.modal = Some(Modal::Restore { sel: i })))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if i == sel { col(pal().green, 1.0) } else { col(pal().text, 0.85) })
                                    .child(format!(
                                        "{}{name}{}",
                                        if i == sel { "▶ " } else { "   " },
                                        if mark.is_empty() { String::new() } else { format!("  [{mark}]") }
                                    )),
                            )
                            .into_any_element(),
                    );
                }
                if !self.bak_all && self.backups.len() > 10 {
                    body.push(lb(&format!("… 최근 10개만 표시 (전체 {}개 · 아래 '전체 보기')", self.backups.len())));
                }
                // 비교 A·B가 둘 다 선택되면 두 백업의 차이를 보여준다 (읽기 전용)
                if let (Some(a), Some(bx)) = (self.bak_a, self.bak_b) {
                    if let (Some(pa), Some(pb)) = (self.backups.get(a), self.backups.get(bx)) {
                        body.push(div().h(px(6.0)).into_any());
                        let na = pa.file_name().unwrap_or_default().to_string_lossy().to_string();
                        let nb = pb.file_name().unwrap_or_default().to_string_lossy().to_string();
                        body.push(multiline(&format!("비교 — A: {na}  /  B: {nb}"), 12.0, pal().purple, false));
                        match (
                            fs::read_to_string(pa).ok().and_then(|t| cfgjson::parse_json(&t).ok()),
                            fs::read_to_string(pb).ok().and_then(|t| cfgjson::parse_json(&t).ok()),
                        ) {
                            (Some(va), Some(vb)) => {
                                let diff = cfgjson::value_diff(&va, &vb);
                                if diff.is_empty() {
                                    body.push(lb("두 백업의 설정 값은 동일합니다."));
                                }
                                for (k, o, n) in diff.iter().take(10) {
                                    body.push(lb(&format!("{k}: {o} → {n}")));
                                }
                                if diff.len() > 10 {
                                    body.push(lb(&format!("… 외 {}건", diff.len() - 10)));
                                }
                            }
                            _ => body.push(multiline("한쪽 백업을 읽을 수 없어 비교할 수 없어요.", 12.0, pal().amber, false)),
                        }
                    }
                }
                if let Some(note) = &self.kept_note {
                    body.push(multiline(note, 12.0, pal().green, false));
                }
                modal_card(
                    "이전 설정 복원",
                    pal().amber,
                    body,
                    vec![
                        btn("m-rs-cancel", "닫기".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| {
                            this.modal = None;
                            this.reset_restore_view();
                        })),
                        btn("m-rs-all", if self.bak_all { "최근 10개" } else { "전체 보기" }.into(), pal().text_sub, 110.0, has_sel, cx.listener(|this, _, _, _| {
                            this.bak_all = !this.bak_all;
                            // rc2 P1-2 재검증: 접은 뒤 선택이 최근 10개 밖이면
                            // 마지막 가시 항목으로 조임 — 안 보이는 선택을 조작하는
                            // 상태를 만들지 않는다.
                            if !this.bak_all {
                                if let Some(Modal::Restore { sel }) = &mut this.modal {
                                    *sel = (*sel).min(9).min(this.backups.len().saturating_sub(1));
                                }
                            }
                        })),
                        btn("m-rs-a", "A로 비교".into(), pal().purple, 100.0, has_sel, cx.listener(move |this, _, _, _| this.bak_a = Some(sel))),
                        btn("m-rs-b", "B로 비교".into(), pal().purple, 100.0, has_sel, cx.listener(move |this, _, _, _| this.bak_b = Some(sel))),
                        btn("m-rs-keep", "보관함 이동".into(), pal().blue, 120.0, has_sel, cx.listener(move |this, _, _, _| this.modal = Some(Modal::Archive { idx: sel }))),
                        btn("m-rs-ok", "선택 백업 복원".into(), pal().amber, 150.0, has_sel, cx.listener(move |this, _, _, _| this.restore_now(sel))),
                    ],
                )
            }
            // v1.3.0: GUI 백업 보관 — 자동 삭제 없음, 확인 후 보관함 폴더로 이동만 한다
            Modal::Archive { idx } => {
                let name = self
                    .backups
                    .get(idx)
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                    .unwrap_or_default();
                modal_card(
                    "백업 보관함 이동",
                    pal().blue,
                    vec![multiline(
                        &format!("{name}\n\n이 백업을 보관함 폴더로 옮깁니다.\n파일이 삭제되지는 않고, 보관함에서 언제든 다시 찾을 수 있습니다.\n(자동 삭제는 이 GUI가 하지 않아요)"),
                        12.5,
                        pal().text,
                        false,
                    )],
                    vec![
                        btn("m-ar-cancel", "취소".into(), pal().text_sub, 90.0, true, cx.listener(move |this, _, _, _| this.modal = Some(Modal::Restore { sel: idx }))),
                        btn("m-ar-ok", "보관함으로 이동".into(), pal().purple, 150.0, true, cx.listener(move |this, _, _, _| this.archive_now(idx))),
                    ],
                )
            }
            // v1.2 3단계: 최적화 제안 확인 (초안 반영 직전) — 변경 전후를 전부 보여준다
            Modal::Optimize { sugg } => {
                let plan = bench::plan_suggestions(&self.cfg, sugg.as_slice());
                let mut body: Vec<AnyElement> = vec![lb(
                    "모든 모델에 적용되는 공통 엔진 설정입니다. 모델별 지정값이 우선합니다. 저장 후 서버를 재시작하면 적용됩니다.",
                )];
                if plan.is_empty() {
                    body.push(multiline(
                        "반영할 제안이 없어요 (허용 목록 밖이거나 현재 값과 같아요).",
                        12.0,
                        pal().amber,
                        false,
                    ));
                }
                for (k, old, new) in plan.iter().take(12) {
                    body.push(lb(&format!("engine.{k}: {old} → {new}")));
                }
                if sugg.len() > plan.len() {
                    body.push(lb(&format!(
                        "(제안 {}건 중 {}건만 반영 가능 — 나머지는 허용 목록 밖이에요)",
                        sugg.len(),
                        plan.len()
                    )));
                }
                modal_card(
                    &format!("최적화 제안 반영 · {}건", plan.len()),
                    pal().purple,
                    body,
                    vec![
                        btn("m-op-cancel", "취소".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None)),
                        btn("m-op-ok", "초안에 반영".into(), pal().purple, 130.0, !plan.is_empty(), cx.listener(|this, _, _, _| this.apply_optimize())),
                    ],
                )
            }
            // v1.2 3단계: 마지막 정상 설정 복귀 확인
            Modal::LastGoodRestore => {
                let mut body: Vec<AnyElement> = match &self.last_good {
                    Some(lg) => vec![
                        lb(&format!("기록: {} · {}", lg.why, lg.stamp())),
                        lb("복원 직전 현재 설정은 백업으로 남습니다 (삭제 없음). 디스크 파일이 파손된 상태면 파손본을 .broken-…로 보존하고 긴급 복귀합니다."),
                        multiline("복원 후 '서버 재시작'부터 적용됩니다.", 12.0, pal().amber, false),
                    ],
                    None => vec![lb("아직 기록이 없어요 — 설정 저장 후 서버가 응답하면 그때부터 기록됩니다.")],
                };
                // v1.3.0: 복원 전 변경점 — 정상 기록과 현재 설정의 차이을 먼저 보여준다
                if let Some(lg) = &self.last_good {
                    let diff = cfgjson::value_diff(&lg.value, &self.cfg);
                    if diff.is_empty() {
                        body.push(lb("현재 설정은 정상 기록과 같습니다 (변경점 없음)."));
                    } else {
                        body.push(multiline(&format!("변경점 {}건 (정상 → 현재):", diff.len()), 12.0, pal().amber, false));
                        for (k, o, n) in diff.iter().take(8) {
                            body.push(lb(&format!("{k}: {o} → {n}")));
                        }
                        if diff.len() > 8 {
                            body.push(lb(&format!("… 외 {}건", diff.len() - 8)));
                        }
                    }
                }
                modal_card(
                    "마지막 정상 설정 복원",
                    pal().amber,
                    body,
                    vec![
                        btn("m-lg-cancel", "취소".into(), pal().text_sub, 90.0, true, cx.listener(|this, _, _, _| this.modal = None)),
                        btn("m-lg-ok", "복원".into(), pal().amber, 110.0, self.last_good.is_some(), cx.listener(|this, _, _, _| this.restore_last_good())),
                    ],
                )
            }
        });

        // gpui flex_col에서 %폭은 자식 min-content에 밀린다 → 뷰포트 기반 px 폭

        let mut adv_inner = Vec::new();
        if self.adv_open {
            for (path, label, is_bool) in [
                (
                    "engine.resident-experts",
                    "상주 전문가 (resident-experts)",
                    true,
                ),
                ("engine.expert-cache", "전문가 캐시 (expert-cache)", false),
                ("engine.spec", "추측 윈도우 (spec)", false),
                ("engine.max-running", "동시 실행 (max-running)", false),
                (
                    "engine.ram-reserve-mib",
                    "RAM 예약 (ram-reserve-mib)",
                    false,
                ),
                ("server.request-lines", "요청 로그 (request-lines)", true),
            ] {
                let curv = cfg_get_path(&self.cfg, path);
                let show = if curv.is_empty() {
                    "기본값".to_string()
                } else if is_bool {
                    if curv == "true" { "켜짐" } else { "꺼짐" }.to_string()
                } else {
                    curv.clone()
                };
                let p = path.to_string();
                let p_tip = format!("advc-tip::{p}");
                let lbl = label.to_string();
                let lbl_click = lbl.clone();
                adv_inner.push(
                    div()
                        .id(ElementId::from(SharedString::from(format!("advc::{p}"))))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .bg(col(pal().inset, 0.5))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx2| {
                            if is_bool {
                                this.toggle_cfg_bool(&p);
                                cx2.notify();
                            } else {
                                this.open_cfg_edit(&p, &lbl_click, window);
                                cx2.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(12.0))
                                .text_color(col(pal().text, 1.0))
                                .child(lbl),
                        )
                        .child(
                            div()
                                .id(ElementId::Name(p_tip.into()))
                                .tooltip(tip(if is_bool {
                                    format!("{}\n기본값 → 켜짐 → 꺼짐 순으로 전환", cfg_desc(path))
                                } else {
                                    format!(
                                        "{}\n클릭하여 편집 · 비우면 기본값 사용",
                                        cfg_desc(path)
                                    )
                                }))
                                .px_2()
                                .py_0p5()
                                .border_1()
                                .border_color(if is_bool {
                                    col(pal().green, 0.0)
                                } else {
                                    col(pal().accent, 0.7)
                                })
                                .rounded(px(6.0))
                                .bg(col(
                                    if is_bool { pal().inset } else { pal().accent },
                                    if is_bool { 0.5 } else { 0.12 },
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(col(if is_bool { pal().green } else { pal().accent }, 1.0))
                                        .child(if is_bool { show } else { format!("{show} ✎") }),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        let mut options = cfg_children;
        options.extend(adv_inner);
        let info = div()
            .flex()
            .gap_2()
            .w_full()
            .max_w(px(1440.))
            .flex_shrink_0()
            .child(
                card_body("시스템 자원 및 처리 속도".into(), res_children)
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                card_body(format!("서버 로그  ·  {total}줄"), log_children)
                    .flex_1()
                    .min_w_0(),
            );
        // v1.2 프리셋 카드 (접이식 — '프리셋' 버튼으로 열기)
        let preset_children: Vec<AnyElement> = if !self.preset_open {
            Vec::new()
        } else {
            let all = self.all_presets();
            let opts = presets::filter_options(&all);
            let matched = presets::filter_presets(&all, &self.p_filter, &self.favorites, &opts);
            let mut ch: Vec<AnyElement> = Vec::new();
            // 1행: 검색 + 출처 필터 + 즐겨찾기
            let mut row1 = div().flex().flex_wrap().items_end().gap_2().child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(lb("검색 (이름·모델·파일·메모)"))
                    .child(field_box(
                        "f-pq",
                        self.displayed_input(8),
                        focus == Some(Field::Preset),
                        240.0,
                        8,
                        self.slot_handles[8].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::Preset);
                            this.caret[8] = utf16len(&this.p_filter.q);
                            let h = this.slot_handles[8].clone();
                            window.focus(&h);
                        }),
                    )),
            );
            for (i, name) in ["전체", "현재 설정", "문서 예시", "설계안", "개인"]
                .iter()
                .enumerate()
            {
                row1 = row1.child(pbtn(
                    format!("pkind::{name}"),
                    (*name).to_string(),
                    pal().accent,
                    self.p_filter.kind == i,
                    cx.listener(move |this, _, _, _| this.p_filter.kind = i),
                ));
            }
            row1 = row1.child(pbtn(
                "pfav-only".into(),
                "★ 즐겨찾기".into(),
                pal().amber,
                self.p_filter.fav,
                cx.listener(|this, _, _, _| this.p_filter.fav = !this.p_filter.fav),
            ));
            row1 = row1.child(div().flex_1()).child(lb(&format!(
                "{} / {} 표시 · 내장 {} · 개인 {} · 즐겨찾기 {}",
                matched.len(),
                all.len(),
                self.catalog.len(),
                self.personal.len(),
                self.favorites.len()
            )));
            ch.push(row1.into_any_element());
            let filters = [
                ("모델", self.p_filter.family, &opts.families),
                ("파일", self.p_filter.pack, &opts.packs),
                ("GPU", self.p_filter.gpu, &opts.gpus),
                ("RAM", self.p_filter.ram, &opts.rams),
                ("용도", self.p_filter.usef, &opts.uses),
            ];
            let mut filter_bar = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .flex_shrink_0();
            for (id, (label, cur, values)) in filters.iter().enumerate() {
                let open = self.filter_menu == Some(id);
                let value = cur
                    .checked_sub(1)
                    .and_then(|i| values.get(i))
                    .map(|v| v.as_str())
                    .unwrap_or("전체");
                let display = if value.chars().count() > 22 {
                    format!("{}…", value.chars().take(21).collect::<String>())
                } else {
                    value.to_string()
                };
                filter_bar = filter_bar.child(pbtn(
                    format!("filter-{id}"),
                    format!("{label}  {display}  {}", if open { "▴" } else { "▾" }),
                    if open || *cur != 0 { pal().accent } else { pal().text_sub },
                    open || *cur != 0,
                    cx.listener(move |this, _, window, cx| {
                        this.focus = None;
                        window.focus(&this.root_focus);
                        this.filter_menu = if open { None } else { Some(id) };
                        this.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }),
                ));
            }
            ch.push(
                filter_bar
                    .child(pbtn(
                        "filter-reset".into(),
                        "초기화".into(),
                        pal().text_sub,
                        false,
                        cx.listener(|this, _, _, _| {
                            this.p_filter = presets::Filters::default();
                            this.filter_menu = None;
                            this.caret[8] = 0;
                            this.marked[8].clear();
                        }),
                    ))
                    .into_any_element(),
            );
            if let Some(id) = self.filter_menu {
                let (label, current, values) = filters[id];
                let mut items = Vec::new();
                for (i, value) in std::iter::once("전체")
                    .chain(values.iter().map(String::as_str))
                    .enumerate()
                {
                    if id == 1
                        && i > 0
                        && self.p_filter.family > 0
                        && !all.iter().any(|p| {
                            p.pack == value
                                && opts.families.get(self.p_filter.family - 1) == Some(&p.family)
                        })
                    {
                        continue;
                    }
                    let mut f = self.p_filter.clone();
                    f.select(id, i);
                    let count = presets::filter_presets(&all, &f, &self.favorites, &opts).len();
                    let value = if id == 2 && i != 0 && value != "확인 불가" {
                        format!("{value} GiB")
                    } else {
                        value.to_string()
                    };
                    items.push(
                        div()
                            .id(SharedString::from(format!("choice-{id}-{i}")))
                            .w_full()
                            .h(px(32.))
                            .flex_shrink_0()
                            .flex()
                            .gap_2()
                            .px_3()
                            .items_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(col(
                                if i == current {
                                    pal().accent
                                } else if count == 0 {
                                    pal().text_sub
                                } else {
                                    pal().text
                                },
                                1.,
                            ))
                            .bg(col(pal().accent, if i == current { 0.15 } else { 0. }))
                            .hover(|d| d.bg(col(pal().accent, 0.12)))
                            .child(if i == current { "✓" } else { " " })
                            .child(value)
                            .child(div().flex_1())
                            .child(format!("{count}개"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.p_filter.select(id, i);
                                this.filter_menu = None;
                                cx.notify();
                            })),
                    );
                }
                ch.push(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .bg(col(pal().inset, 0.85))
                        .rounded(px(8.))
                        .p_2()
                        .gap_1()
                        .child(lb(&format!(
                            "{label} 선택  ·  {}개 항목    마우스 휠로 이동   /   Esc로 닫기",
                            items.len().saturating_sub(1)
                        )))
                        .child(
                            div()
                                .id(SharedString::from(format!("filter-list-{id}")))
                                .h(px(32. * items.len().min(6) as f32))
                                .w_full()
                                .overflow_y_scroll()
                                .child(div().w_full().flex().flex_col().children(items)),
                        )
                        .into_any_element(),
                );
            }
            // 3행: 목록
            for &i in matched.iter().take(60) {
                let p = &all[i];
                let fav = self.favorites.iter().any(|c| *c == p.code);
                let code = p.code.clone();
                let code_fav = code.clone();
                let code_det = code.clone();
                let code_app = code.clone();
                let gpus = if p.gpus.is_empty() {
                    "확인 불가".to_string()
                } else {
                    p.gpus
                        .iter()
                        .map(|g| format!("{g}"))
                        .collect::<Vec<_>>()
                        .join(" + ")
                };
                let snap = if p.kind == presets::KIND_NOW && !p.personal {
                    " · 작성 당시 스냅샷"
                } else {
                    ""
                };
                ch.push(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(pbtn(
                            format!("pfav::{code_fav}"),
                            if fav { "★".into() } else { "☆".into() },
                            if fav { pal().amber } else { pal().text_sub },
                            fav,
                            cx.listener(move |this, _, _, _| this.toggle_fav(&code_fav)),
                        ))
                        .child(
                            div()
                                .w(px(430.0))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight(600.0))
                                        .text_color(col(pal().text, 1.0))
                                        .child(format!("{} · {}{snap}", p.kind, p.title)),
                                )
                                .child(lb(&format!("{} · {}", p.model, p.pack))),
                        )
                        .child(div().flex_1().min_w_0().child(lb(&format!(
                            "{gpus} GiB · RAM {} · {}K · KV {} · {} · 요청 {}{}",
                            p.ram.map(|r| r.to_string()).unwrap_or_else(|| "미지정".into()),
                            p.ctx,
                            if p.kv.is_empty() { "미지정" } else { &p.kv },
                            p.mode,
                            p.parallel,
                            if p.img { " · 이미지" } else { "" }
                        ))))
                        .child(btn(
                            format!("b-pdetail-{}", p.code),
                            "상세".into(),
                            pal().accent,
                            58.0,
                            true,
                            cx.listener(move |this, _, _, _| {
                                this.modal = Some(Modal::PresetDetail {
                                    code: code_det.clone(),
                                })
                            }),
                        ))
                        .child(btn(
                            format!("b-papply-{}", p.code),
                            "적용".into(),
                            pal().green,
                            58.0,
                            true,
                            cx.listener(move |this, _, _, _| {
                                this.open_preset_apply(code_app.clone())
                            }),
                        ))
                        .into_any_element(),
                );
            }
            if matched.len() > 60 {
                ch.push(lb(&format!(
                    "… 외 {}개 — 검색·필터로 좁혀주세요",
                    matched.len() - 60
                )));
            }
            if matched.is_empty() {
                ch.push(lb(
                    "조건에 맞는 프리셋이 없어요. 필터를 해제하거나 검색어를 지워보세요.",
                ));
            }
            // 4행: 개인 프리셋 동작
            ch.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(btn(
                        "b-psave",
                        "현재 초안을 개인 저장".into(),
                        pal().purple,
                        175.0,
                        true,
                        cx.listener(|this, _, window, _| this.open_personal_save(window)),
                    ))
                    .child(btn(
                        "b-pimp",
                        "JSON 가져오기".into(),
                        pal().text_sub,
                        120.0,
                        true,
                        cx.listener(|this, _, _, _| {
                            this.pick_folder("가져올 JSON 폴더 선택", true)
                        }),
                    ))
                    .child(btn(
                        "b-pexp",
                        "개인 프리셋 내보내기".into(),
                        pal().text_sub,
                        165.0,
                        true,
                        cx.listener(|this, _, _, _| this.export_personal()),
                    ))
                    .child(div().flex_1())
                    .into_any_element(),
            );
            ch
        };
        // v1.2 2단계: 사양 감지와 추천 카드 (접이식 — '사양 추천' 버튼으로 열기)
        // 자동 감지와 수동 입력은 완전히 분리된다. 수동 사양은 이 PC에 자동 적용되지 않는다.
        let hw_children: Vec<AnyElement> = if !self.hw_open {
            Vec::new()
        } else {
            let mut ch: Vec<AnyElement> = Vec::new();
            // 1행: 모드 토글 + 재감지 + 감지 시각
            let row1 = div()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(pbtn(
                    "hwmode0".into(),
                    "이 PC 자동 감지".into(),
                    if !self.hw_manual { pal().accent } else { pal().text_sub },
                    !self.hw_manual,
                    cx.listener(|this, _, _, _| this.hw_manual = false),
                ))
                .child(pbtn(
                    "hwmode1".into(),
                    "다른 PC 수동 입력".into(),
                    if self.hw_manual { pal().accent } else { pal().text_sub },
                    self.hw_manual,
                    cx.listener(|this, _, _, _| this.hw_manual = true),
                ))
                .child(btn(
                    "b-hwscan",
                    "재감지".into(),
                    if self.hw_manual { pal().text_sub } else { pal().green },
                    78.0,
                    !self.hw_manual,
                    cx.listener(|this, _, _, _| this.re_hw()),
                ))
                .child(div().flex_1())
                .child(lb(&match self.hw.as_ref() {
                    Some(d) => format!("마지막 감지 {:.0}초 전", (win::now_unix() - d.at).max(0.0)),
                    None => "감지 중…".into(),
                }));
            ch.push(row1.into_any_element());

            // 유효 사양 계산 (수동은 입력 파싱 / 자동은 감지 결과)
            let (spec, spec_err) = if self.hw_manual {
                match hw::parse_manual(&self.m_gpu, &self.m_ram, &self.m_drv, self.hw_arch) {
                    Ok(s) => (s, None),
                    Err(e) => (hw::Spec::unknown(hw::Source::Manual), Some(e)),
                }
            } else {
                (
                    self.hw
                        .as_ref()
                        .map(|d| d.spec.clone())
                        .unwrap_or_else(|| hw::Spec::unknown(hw::Source::Auto)),
                    None,
                )
            };

            if self.hw_manual {
                // 수동 입력 필드 (슬롯 9/10/11)
                let mut mrow = div().flex().flex_wrap().items_end().gap_2().flex_shrink_0();
                mrow = mrow.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(lb("GPU VRAM GiB · 첫 항목이 주 카드 (예: 32, 16)"))
                        .child(field_box(
                            "f-mgpu",
                            self.displayed_input(9),
                            focus == Some(Field::ManualGpu),
                            240.0,
                            9,
                            self.slot_handles[9].clone(),
                            entity.clone(),
                            cx.listener(|this, _, window, _| {
                                this.focus = Some(Field::ManualGpu);
                                this.caret[9] = utf16len(&this.m_gpu);
                                let h = this.slot_handles[9].clone();
                                window.focus(&h);
                            }),
                        )),
                );
                mrow = mrow.child(div().flex().flex_col().gap_1().child(lb("RAM GiB")).child(
                    field_box(
                        "f-mram",
                        self.displayed_input(10),
                        focus == Some(Field::ManualRam),
                        110.0,
                        10,
                        self.slot_handles[10].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::ManualRam);
                            this.caret[10] = utf16len(&this.m_ram);
                            let h = this.slot_handles[10].clone();
                            window.focus(&h);
                        }),
                    ),
                ));
                mrow = mrow.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(lb("드라이버 분기 (예: 591.86)"))
                        .child(field_box(
                            "f-mdrv",
                            self.displayed_input(11),
                            focus == Some(Field::ManualDriver),
                            150.0,
                            11,
                            self.slot_handles[11].clone(),
                            entity.clone(),
                            cx.listener(|this, _, window, _| {
                                this.focus = Some(Field::ManualDriver);
                                this.caret[11] = utf16len(&this.m_drv);
                                let h = this.slot_handles[11].clone();
                                window.focus(&h);
                            }),
                        )),
                );
                mrow = mrow.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(lb("GPU 아키텍처"))
                        .child(pbtn(
                            "hw-arch".into(),
                            match self.hw_arch {
                                0 => "sm_120 (Blackwell)".to_string(),
                                1 => "sm_89 (Ada)".to_string(),
                                _ => "확인 불가".to_string(),
                            },
                            pal().amber,
                            true,
                            cx.listener(|this, _, _, _| this.hw_arch = (this.hw_arch + 1) % 3),
                        )),
                );
                ch.push(mrow.into_any_element());
                ch.push(lb(
                    "수동 입력은 다른 PC 사양입니다 — 이 PC의 설정을 읽거나 적용하지 않습니다. VRAM은 카드별로 입력하세요(총합 금지).",
                ));
            } else {
                // 자동 감지 요약 — 확인 실패 항목은 '확인 불가'로 그대로 노출
                let os_line = self
                    .hw
                    .as_ref()
                    .and_then(|d| d.os.clone())
                    .unwrap_or_else(|| "OS 확인 불가".into());
                let not_x64 = matches!(self.hw.as_ref().and_then(|d| d.os_x64), Some(false));
                ch.push(lb(&format!(
                    "{os_line}{}",
                    if not_x64 {
                        " · Windows x64 빌드는 x64 Windows에서 실행해야 합니다"
                    } else {
                        ""
                    }
                )));
                if spec.cards.is_empty() {
                    ch.push(lb("GPU 확인 불가 — NVIDIA 장치 정보를 읽지 못했습니다. '다른 PC 수동 입력'을 이용할 수 있어요"));
                } else {
                    for (i, c) in spec.cards.iter().enumerate() {
                        ch.push(lb(&format!("GPU {} · {}", i, hw::card_line(c))));
                    }
                }
                let drv = spec.driver.clone().unwrap_or_else(|| "확인 불가".into());
                let cuda_drv = spec
                    .cuda_driver
                    .clone()
                    .map(|v| format!(" · 드라이버 지원 CUDA {v} (설치된 런타임과 별개)"))
                    .unwrap_or_default();
                ch.push(lb(&format!(
                    "{} · 드라이버 {drv}{cuda_drv}",
                    self.hw
                        .as_ref()
                        .and_then(|h| h.gpu_api.as_deref())
                        .unwrap_or("NVIDIA")
                )));
                if spec.runtime_scanned && spec.cuda_runtime.is_empty() {
                    ch.push(lb("CUDA 런타임: PATH에서 발견 실패 — CUDA 13 런타임이 없으면 엔진이 0xC0000135로 종료합니다"));
                } else if !spec.cuda_runtime.is_empty() {
                    ch.push(lb(&format!(
                        "CUDA 런타임: {}",
                        spec.cuda_runtime.join(", ")
                    )));
                }
                let cpu = match (spec.cores, spec.threads) {
                    (Some(c), Some(t)) => format!("CPU {c}코어 · {t}스레드"),
                    (None, Some(t)) => format!("CPU 코어 확인 불가 · {t}스레드"),
                    (Some(c), None) => format!("CPU {c}코어 · 스레드 확인 불가"),
                    _ => "CPU 확인 불가".into(),
                };
                let ram = match (spec.ram_total_gib, spec.ram_free_gib) {
                    (Some(t), Some(f)) => format!("{f:.1} / {t:.0} GiB (여유/총)"),
                    (Some(t), None) => format!("총 {t:.0} GiB · 가용 확인 불가"),
                    _ => "RAM 확인 불가".into(),
                };
                ch.push(lb(&format!("{cpu} · RAM {ram}")));
            }

            // 2행: 목적 선택 + 불확실성 고지
            let mut goal_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(lb("목적"));
            for (i, (name, _)) in hw::GOALS.iter().enumerate() {
                let active = self.hw_goal == i;
                goal_row = goal_row.child(pbtn(
                    format!("hwg{i}"),
                    (*name).to_string(),
                    if active { pal().accent } else { pal().text_sub },
                    active,
                    cx.listener(move |this, _, _, _| this.hw_goal = i),
                ));
            }
            ch.push(goal_row.into_any_element());
            ch.push(lb(hw::goal_note(
                hw::GOALS[self.hw_goal.min(hw::GOALS.len() - 1)].1,
            )));

            let all = self.all_presets();
            let verdicts = hw::recommend(&spec, &all);
            let goal = hw::GOALS[self.hw_goal.min(hw::GOALS.len() - 1)].1;
            let picks = hw::for_goal(&verdicts, &all, goal, 8);
            let excluded: Vec<(&Preset, &hw::Verdict)> = all
                .iter()
                .zip(verdicts.iter())
                .filter(|(_, v)| v.fit == hw::Fit::No)
                .collect();

            if let Some(e) = spec_err.as_ref() {
                ch.push(multiline(
                    &format!("수동 사양을 읽을 수 없어요 — {e}"),
                    12.0,
                    pal().red,
                    false,
                ));
            } else {
                if picks.is_empty() {
                    ch.push(lb("남은 후보가 없어요 — 사양 입력을 확인하거나 목적을 바꿔보세요 (제외 사유는 아래 목록)"));
                }
                for (p, v) in picks.iter() {
                    let mark = if v.fit == hw::Fit::Ok { "✔" } else { "⚠" };
                    let code = p.code.clone();
                    let code_det = code.clone();
                    let code_app = code.clone();
                    let head = format!("{mark} {} · {} · {} ({})", code, p.title, p.pack, p.kind);
                    let meta = hw::why(p);
                    let reasons = if v.reasons.is_empty() {
                        "추가 확인 조건 없음".to_string()
                    } else {
                        v.reasons
                            .iter()
                            .take(4)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    ch.push(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight(600.0))
                                            .text_color(col(
                                                if v.fit == hw::Fit::Ok { pal().text } else { pal().amber },
                                                1.0,
                                            ))
                                            .child(head),
                                    )
                                    .child(lb(&meta))
                                    .child(multiline(
                                        &reasons,
                                        11.5,
                                        if v.fit == hw::Fit::Ok {
                                            pal().text_sub
                                        } else {
                                            pal().amber
                                        },
                                        false,
                                    )),
                            )
                            .child(btn(
                                format!("b-hdet-{}", p.code),
                                "상세".into(),
                                pal().accent,
                                58.0,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    this.modal = Some(Modal::PresetDetail {
                                        code: code_det.clone(),
                                    })
                                }),
                            ))
                            .child(btn(
                                format!("b-happ-{}", p.code),
                                "적용".into(),
                                pal().green,
                                58.0,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    this.open_preset_apply(code_app.clone())
                                }),
                            ))
                            .into_any_element(),
                    );
                }
                let n_ex = excluded.len();
                ch.push(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(pbtn(
                            "hw-excl".into(),
                            if self.hw_show_excl {
                                format!("제외 {n_ex}개 · 접기")
                            } else {
                                format!("제외 {n_ex}개 · 사유 보기")
                            },
                            pal().red,
                            self.hw_show_excl,
                            cx.listener(|this, _, _, _| this.hw_show_excl = !this.hw_show_excl),
                        ))
                        .into_any_element(),
                );
                if self.hw_show_excl {
                    for (p, v) in excluded.iter().take(60) {
                        let r = v
                            .reasons
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "근거상 제외".into());
                        ch.push(lb(&format!("✖ {} · {} — {r}", p.code, p.title)));
                    }
                    if n_ex > 60 {
                        ch.push(lb(&format!(
                            "… 외 {}개 — 검색·필터로 좁혀주세요",
                            n_ex - 60
                        )));
                    }
                }
            }
            ch.push(lb("근거: 카탈로그 설계치와 docs/models·docs/configuration 하드 제약만 사용했습니다. 실행 성공과 속도는 보장하지 않습니다."));
            ch
        };

        // v1.2 3단계: 로컬 측정 · 자동 최적화 · 복구 카드 (접이식 — '벤치마크·복구' 버튼)
        let bench_children: Vec<AnyElement> = if !self.bench_open {
            Vec::new()
        } else {
            let mut ch: Vec<AnyElement> = Vec::new();
            // 1행: 도구 토글 + 대상 모델 순환
            let tool_lbl = if self.bench_tool == 1 {
                "도구: basalt-probe · 제안".into()
            } else {
                "도구: basalt-bench · 속도".into()
            };
            let model_lbl = self
                .rows
                .get(self.bench_model)
                .map(|r| format!("대상 모델: {}", base_name(&r.path)))
                .unwrap_or_else(|| "대상 모델: (목록 비어 있음)".into());
            ch.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(btn(
                        "b-btool",
                        tool_lbl,
                        if self.bench_tool == 1 { pal().purple } else { pal().accent },
                        245.0,
                        true,
                        cx.listener(|this, _, _, _| this.bench_tool = (this.bench_tool + 1) % 2),
                    ))
                    .child(btn(
                        "b-bmodel",
                        model_lbl,
                        pal().text_sub,
                        320.0,
                        self.rows.len() > 1,
                        cx.listener(|this, _, _, _| {
                            if !this.rows.is_empty() {
                                this.bench_model = (this.bench_model + 1) % this.rows.len();
                            }
                        }),
                    ))
                    .into_any_element(),
            );
            ch.push(lb(if self.bench_tool == 1 {
                "probe는 엔진 옵션을 제안합니다. 적용하기 전에 변경 내용을 확인하세요. 속도 측정은 bench를 선택하세요."
            } else {
                "측정은 별도 엔진을 사용합니다. 서버를 먼저 중지하세요. 결과는 이 PC에만 저장됩니다."
            }));
            // 2행: 엔진 플래그 ('--' 이후 · 문서에 있는 것만)
            ch.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(lb("엔진 플래그 (-- 이후)"))
                    .child(field_box(
                        "f-bflags",
                        self.displayed_input(12),
                        focus == Some(Field::BenchFlags),
                        520.0,
                        12,
                        self.slot_handles[12].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::BenchFlags);
                            this.caret[12] = utf16len(&this.bench_flags);
                            let h = this.slot_handles[12].clone();
                            window.focus(&h);
                        }),
                    ))
                    .into_any_element(),
            );
            // 3행: GPU / 모드 / 시간제한
            ch.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(lb("GPU"))
                    .child(field_box(
                        "f-bgpu",
                        self.displayed_input(13),
                        focus == Some(Field::BenchGpu),
                        110.0,
                        13,
                        self.slot_handles[13].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::BenchGpu);
                            this.caret[13] = utf16len(&this.bench_gpu);
                            let h = this.slot_handles[13].clone();
                            window.focus(&h);
                        }),
                    ))
                    .child(lb("모드"))
                    .child(field_box(
                        "f-bgpum",
                        self.displayed_input(14),
                        focus == Some(Field::BenchGpuMode),
                        110.0,
                        14,
                        self.slot_handles[14].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::BenchGpuMode);
                            this.caret[14] = utf16len(&this.bench_gpu_mode);
                            let h = this.slot_handles[14].clone();
                            window.focus(&h);
                        }),
                    ))
                    .child(lb("제한(초)"))
                    .child(field_box(
                        "f-btmo",
                        self.displayed_input(15),
                        focus == Some(Field::BenchTimeout),
                        80.0,
                        15,
                        self.slot_handles[15].clone(),
                        entity.clone(),
                        cx.listener(|this, _, window, _| {
                            this.focus = Some(Field::BenchTimeout);
                            this.caret[15] = utf16len(&this.bench_timeout);
                            let h = this.slot_handles[15].clone();
                            window.focus(&h);
                        }),
                    ))
                    .into_any_element(),
            );
            ch.push(lb("GPU·모드는 비우면 자동 (예: 0 또는 0,1 · 모드: peer / split). 엔진 플래그는 문서(docs/configuration·docs/probe)에 있는 것만 허용되고 시크릿·경로 탈출은 거부돼요."));
            // 4행: 실행 / 취소 / 로그 / 제안 반영
            ch.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(btn(
                        "b-brun",
                        if self.bench_run.is_some() {
                            "실측 중…"
                        } else {
                            "실측 실행 (이 PC)"
                        }
                        .into(),
                        pal().green,
                        175.0,
                        self.bench_run.is_none()
                            && !busy
                            && !self.up
                            && self.status_label == "중지됨"
                            && self.was_up == Some(false)
                            && self.pending_good.is_none(),
                        cx.listener(|this, _, _, _| this.run_bench()),
                    ))
                    .child(btn(
                        "b-bcancel",
                        "취소".into(),
                        pal().red,
                        80.0,
                        self.bench_run.is_some(),
                        cx.listener(|this, _, _, _| this.cancel_bench()),
                    ))
                    .child(btn(
                        "b-blogs",
                        "측정 로그 폴더".into(),
                        pal().text_sub,
                        124.0,
                        true,
                        cx.listener(|this, _, _, _| this.open_bench_logs()),
                    ))
                    .child(btn(
                        "b-bopt",
                        "probe 제안 반영…".into(),
                        pal().purple,
                        165.0,
                        !busy,
                        cx.listener(|this, _, _, _| this.open_optimize_modal()),
                    ))
                    .into_any_element(),
            );
            if self.up || self.status_label == "응답 없음" {
                ch.push(multiline(
                    "서버가 실행 중이거나 포트가 사용 중입니다. 서버를 사용하는 작업이 끝난 뒤 중지하고 측정하세요.",
                    12.0,
                    pal().red,
                    false,
                ));
            }
            if self.bench_pid > 0 {
                ch.push(lb(&format!(
                    "진행 중 · PID {} · 로그 {}줄",
                    self.bench_pid, self.bench_lines
                )));
            }
            if !self.bench_out.is_empty() {
                ch.push(
                    div()
                        .id("bench-console")
                        .w_full()
                        .flex_shrink_0()
                        .bg(col(pal().inset, 0.65))
                        .rounded(px(8.))
                        .p_3()
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .child(multiline(&self.bench_out, 12., pal().text_sub, false))
                        .into_any_element(),
                );
            }
            if self.bench_hist.is_empty() {
                ch.push(lb("측정이 끝나면 이곳에 결과와 원시 로그가 표시됩니다."));
            } else {
                ch.push(lb("최근 측정  ·  대화 / 구조화 / 산문은 생성 속도, 입력은 프롬프트 처리 속도입니다."));
                for (idx, e) in self.bench_hist.iter().enumerate().rev().take(8) {
                    let status = bench::Outcome::from_tag(&e.status).label();
                    let summary = if e.ok() {
                        e.decode_summary().unwrap_or_else(|| {
                            "인식한 속도 지표가 없습니다. 원시 로그를 확인하세요.".into()
                        })
                    } else {
                        "측정이 완료되지 않았습니다.".into()
                    };
                    ch.push(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(col(pal().inset, 0.75))
                            .p_2()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(lb(&format!(
                                        "{}   ·   {}   ·   {}   ·   {}   ·   {:.1}초",
                                        bench::hm(e.at),
                                        e.tool,
                                        e.model,
                                        status,
                                        e.secs
                                    )))
                                    .child(multiline(
                                        &summary,
                                        13.,
                                        if e.ok() { pal().green } else { pal().amber },
                                        true,
                                    )),
                            )
                            .child(btn(
                                format!("raw-{idx}"),
                                "원시 로그 보기".into(),
                                pal().accent,
                                128.,
                                !e.raw_tail.is_empty(),
                                cx.listener(move |this, _, _, _| this.show_raw(idx)),
                            ))
                            .into_any_element(),
                    );
                }
                let oks: Vec<&bench::Entry> = self.bench_hist.iter().filter(|e| e.ok()).collect();
                if oks.len() >= 2 {
                    let (a, b) = (oks[oks.len() - 2], oks[oks.len() - 1]);
                    let why = bench::incomparable_reasons(a, b);
                    if why.is_empty() {
                        ch.push(lb("비교  ·  이전 → 최근 (동일 모델·양자화·엔진 버전)"));
                        for (k, va, vb, dp) in bench::diffs(a, b).iter().take(8) {
                            let pct = dp.map(|p| format!(" ({:+.1}%)", p)).unwrap_or_default();
                            ch.push(lb(&format!("  {k}: {va:.1} → {vb:.1}{pct}")));
                        }
                    } else {
                        ch.push(lb("두 실측은 조건이 달라 비교할 수 없어요 —"));
                        for w in why.iter().take(4) {
                            ch.push(lb(&format!("  · {w}")));
                        }
                    }
                }
            }
            // 복구 섹션
            match &self.last_good {
                Some(lg) => ch.push(lb(&format!(
                    "마지막 정상 설정 기록 있음: {} · {}",
                    lg.why,
                    lg.stamp()
                ))),
                None => ch.push(lb(
                    "마지막 정상 설정: 아직 기록 없음 — 설정 저장 후 서버가 응답하면 그때부터 기록돼요.",
                )),
            }
            if basalt::is_corrupted(&self.paths()) {
                ch.push(multiline(
                    "현재 설정 파일이 파손돼 있어요 — 아래 복원 버튼이 긴급 복귀로 처리합니다 (파손 파일은 .broken-…로 보존, 삭제 없음).",
                    12.0,
                    pal().red,
                    false,
                ));
            }
            ch.push(
                div()
                    .flex()
                    .gap_2()
                    .flex_shrink_0()
                    .child(btn(
                        "b-lgood",
                        "마지막 정상 설정 복원…".into(),
                        pal().amber,
                        215.0,
                        self.last_good.is_some(),
                        cx.listener(|this, _, _, _| this.modal = Some(Modal::LastGoodRestore)),
                    ))
                    .into_any_element(),
            );
            ch.push(lb("복원은 현재 상태를 백업/보존한 뒤 되돌리고, 제안은 '설정 저장' 전까지 편집 초안에만 반영됩니다. 모든 조치는 확인 모달을 거쳐요."));
            ch
        };

        let selected = rows.iter().filter(|r| r.enabled).count();
        let content = div()
            .id("root")
            .track_focus(&self.root_focus)
            .size_full()
            .min_w_0()
            .w_full()
            .when(self.filter_menu.is_none(), |d| d.overflow_y_scroll())
            .when(self.filter_menu.is_some(), |d| d.overflow_hidden())
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .items_center()
            .child(header)
            .children(ctl_children)
            .when(self.tools_open, |d| {
                d.child(
                    card_body(
                        "경로 및 패키지".into(),
                        tools.into_iter().chain(dep_children).collect(),
                    )
                    .w_full()
                    .max_w(px(1440.)),
                )
            })
            .when(self.preset_open, |d| {
                d.child(
                    card_body(
                        "프리셋  ·  기본 및 개인 설정".into(),
                        preset_children,
                    )
                    .w_full()
                    .max_w(px(1440.)),
                )
            })
            .when(self.hw_open, |d| {
                d.child(
                    card_body("하드웨어 사양 및 추천".into(), hw_children)
                        .w_full()
                        .max_w(px(1440.)),
                )
            })
            .when(self.bench_open, |d| {
                d.child(
                    card_body("벤치마크 · 최적화 · 복구".into(), bench_children)
                        .w_full()
                        .max_w(px(1440.)),
                )
            })
            .child(
                card_body(
                    format!("모델  ·  {selected} / {} 선택", rows.len()),
                    model_children,
                )
                .w_full()
                .max_w(px(1440.)),
            )
            .child(
                card_body("서버 설정".into(), options)
                    .w_full()
                    .max_w(px(1440.)),
            )
            .child(
                card_body("서버 현황".into(), stat_children)
                    .w_full()
                    .max_w(px(1440.)),
            )
            .child(info);

        // 루트 = size_full(): 뷰포트-상대라 gpui 렌더 배율이 흔들려도(1.0↔창 배율)
        // 항상 창을 정확히 채운다. vw/vh 파생 절대폭은 결함의 뿌리였고
        // (미보정=넘침 v1.2.0, ÷scale 보정=흰 띠 v1.2.1) — 절대 되돌리지 말 것.
        div()
            .relative()
            .size_full()
            .bg(col(pal().bg, 1.0))
            .text_color(col(pal().text, 1.0))
            // 모달과 본문에 공통으로 키보드 이벤트를 전달한다.
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = ev.keystroke.clone();
                this.handle_key(&ks, window, cx);
                cx.notify();
            }))
            .child(
                div()
                    .size_full()
                    .flex()
                    .child(nav)
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
            .when_some(overlay, |d, o| d.child(o))
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        let dash = cx.new(|cx| Dash::new(cx));
        let bg = cx.background_executor().clone();
        let dash2 = dash.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1180.0), px(704.0)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Basalt 서버 관리자 v1.3.1b")),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(980.0), px(680.0))),
                ..Default::default()
            },
            move |_window: &mut Window, _cx| dash.clone(),
        )
        .ok();
        cx.spawn(async move |cx: &mut AsyncApp| loop {
            bg.timer(Duration::from_millis(400)).await;
            let ok = dash2
                .update(cx, |d, cx| {
                    if d.tick() {
                        cx.notify();
                    }
                })
                .is_ok();
            if !ok {
                break;
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests;
