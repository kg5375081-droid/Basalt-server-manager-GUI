#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod basalt;
mod win;

use basalt::*;
use gpui::prelude::*;
use gpui::*;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// ---------------- 팔레트 ----------------
const BG: u32 = 0x151b26;
const CARD: u32 = 0x1e2635;
const INSET: u32 = 0x111722;
const BORDER: u32 = 0x33405a;
const TEXT: u32 = 0xe8edf6;
const TEXT_SUB: u32 = 0x8c9ab9;
const ACCENT: u32 = 0x4f8ef7;
const GREEN: u32 = 0x5fbf8c;
const RED: u32 = 0xd9605f;
const AMBER: u32 = 0xd9a15f;
const PURPLE: u32 = 0xa78bfa;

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
    Status(Option<Value>),
    Res(Option<f64>, Option<(f64, f64)>, Option<(f64, f64, f64)>),
    LogReset(Option<PathBuf>),
    LogAppend(Vec<String>),
    Busy(bool),
    Deps(String, Vec<String>),
}

struct Shared {
    paths: Paths,
    host: String,
    port: String,
    log_path: Option<PathBuf>,
    log_pos: u64,
    wake: bool,
}

fn spawn_workers(tx: Sender<Ev>, sh: Arc<Mutex<Shared>>, busy: Arc<AtomicBool>) {
    // 상태 폴링 (4초 / wake 즉시)
    {
        let (tx, sh, busy) = (tx.clone(), sh.clone(), busy.clone());
        thread::spawn(move || loop {
            let (host, port) = {
                let g = sh.lock().unwrap();
                (g.host.clone(), g.port.clone())
            };
            let port_n = port.parse::<u16>().unwrap_or(0);
            if !busy.load(Ordering::Relaxed) {
                let snap = poll_status(&host, port_n);
                if tx.send(Ev::Status(snap)).is_err() {
                    return;
                }
            }
            let until = Instant::now() + Duration::from_secs(4);
            while Instant::now() < until {
                thread::sleep(Duration::from_millis(150));
                if busy.load(Ordering::Relaxed) {
                    break;
                }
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
                let ram = win::memory().map(|(t, a)| ((t - a) / 1e9, t / 1e9));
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
                let mut chunk = String::new();
                if f.read_to_string(&mut chunk).is_err() {
                    continue;
                }
                let lines: Vec<String> = chunk
                    .lines()
                    .map(|l| l.to_string())
                    .collect();
                {
                    let mut g = sh.lock().unwrap();
                    g.log_pos = len;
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
    let parts: Vec<f64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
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
}

#[derive(Clone, Copy)]
enum ConfirmKind {
    Start,
    Stop,
    Restart,
}

#[derive(Clone)]
enum Modal {
    Confirm { kind: ConfirmKind },
    EditRow { idx: usize, alias_mode: bool, value: String },
    CfgEdit { path: String, label: String },
    Note { text: String },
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
    vision: String,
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
}

impl Dash {
    fn new(cx: &mut App) -> Dash {
        let settings = load_settings();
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
        let rows = build_rows(&paths, &cfg, &[]);
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared {
            paths: paths.clone(),
            host: srv.get("host").and_then(Value::as_str).unwrap_or("127.0.0.1").to_string(),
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
        let mut d = Dash {
            base: base_path.to_string_lossy().into_owned(),
            host: srv.get("host").and_then(Value::as_str).unwrap_or("127.0.0.1").to_string(),
            port: srv
                .get("port")
                .map(|p| p.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "8080".into()),
            ctx: eng
                .get("max-context")
                .map(|v| v.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "65536".into()),
            vram: eng
                .get("vram-reserve-mib")
                .map(|v| v.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| "4096".into()),
            req,
            hermes_path: settings
                .get("hermes")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            adv_open: false,
            pick_rx: None,
            pick_pending: false,
            vision: eng
                .get("vision")
                .and_then(Value::as_str)
                .unwrap_or("dynamic")
                .to_string(),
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
            deps_msg: "대기 중…".into(),
            deps_lines: Vec::new(),
            modal: None,
            was_up: None,
            rx,
            tx,
            shared,
            busy_flag,
            slot_handles: (0..8).map(|_| cx.focus_handle()).collect(),
            caret: vec![0; 8],
            marked: vec![String::new(); 8],
            edit_buf: String::new(),
        };
        d.scan_deps();
        d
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
            vision: self.vision.clone(),
            req: self.req.clone(),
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
        self.busy = b;
        self.busy_flag.store(b, Ordering::Relaxed);
        if !msg.is_empty() {
            self.status_label = msg.to_string();
        }
        let mut g = self.shared.lock().unwrap();
        g.wake = true;
    }

    fn field_mut(&mut self, f: Field) -> &mut String {
        match f {
            Field::Base => &mut self.base,
            Field::Host => &mut self.host,
            Field::Port => &mut self.port,
            Field::Ctx => &mut self.ctx,
            Field::Vram => &mut self.vram,
            Field::Req => &mut self.req,
            Field::Hermes => &mut self.hermes_path,
        }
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
            _ => &mut self.edit_buf,
        }
    }

    fn launch_hermes(&mut self) {
        match launch_hermes_proc(&self.hermes_path) {
            Ok(p) => self.push_log(&format!("[GUI] Hermes 실행 요청: {p}")),
            Err(e) => self.modal = Some(Modal::Note { text: e }),
        }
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
        let raw = self.base.trim().trim_matches('"').trim_end_matches(['\\', '/']);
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
        let hp = self
            .hermes_path
            .trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .to_string();
        if !hp.is_empty() && !is_hermes_dir(Path::new(&hp)) {
            self.modal = Some(Modal::Note {
                text: format!(
                    "Hermes 폴더가 아니에요:\n{hp}\n\nhermes.exe(또는 bin\\hermes.exe)가 있는 폴더를 지정해주세요.\n비워 두면 자동 탐색을 사용해요."
                ),
            });
            return;
        }
        save_setting("hermes", &hp);
        {
            let g = self.shared.lock().unwrap();
            if g.paths.base == pb {
                return;
            }
        }
        let paths = Paths::new(&pb);
        let (cfg, note) = load_config(&paths);
        let srv = cfg.get("server").cloned().unwrap_or(serde_json::json!({}));
        let eng = cfg.get("engine").cloned().unwrap_or(serde_json::json!({}));
        {
            let mut g = self.shared.lock().unwrap();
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
        self.ctx = g_num(&eng, "max-context", "65536");
        self.vram = g_num(&eng, "vram-reserve-mib", "4096");
        self.vision = eng
            .get("vision")
            .and_then(Value::as_str)
            .unwrap_or("dynamic")
            .to_string();
        self.cfg = cfg;
        self.rows = build_rows(&paths, &self.cfg, &[]);
        if let Some(n) = note {
            self.push_log(&format!("[GUI] {n}"));
        }
        self.push_log(&format!("[GUI] Basalt 경로 적용: {}  (다음 실행 시에도 유지됨)", self.base));
        self.scan_deps();
    }

    fn save_cfg(&mut self) -> Result<(), String> {
        let paths = self.paths();
        let form = self.form();
        let rows = self.rows.clone();
        save_config(&paths, &self.cfg, &rows, &form)?;
        let (cfg, _) = load_config(&paths);
        self.cfg = cfg;
        self.rows = build_rows(&paths, &self.cfg, &self.rows);
        let mut g = self.shared.lock().unwrap();
        g.host = self.host.clone();
        g.port = self.port.clone();
        Ok(())
    }

    fn do_save_only(&mut self) {
        match self.save_cfg() {
            Ok(()) => self.push_log("[GUI] 설정 저장 완료 (백업 생성됨)"),
            Err(e) => self.modal = Some(Modal::Note { text: format!("저장 실패: {e}") }),
        }
    }

    fn do_start(&mut self) {
        if self.busy {
            return;
        }
        let paths = self.paths();
        if !is_basalt_root(&paths.base) {
            self.modal = Some(Modal::Note {
                text: format!("Basalt 설치를 확인할 수 없어요:\n{}", paths.base.display()),
            });
            return;
        }
        if let Err(e) = self.save_cfg() {
            self.modal = Some(Modal::Note { text: format!("저장 실패: {e}") });
            return;
        }
        if poll_status(&self.host, self.port.parse().unwrap_or(0)).is_some() {
            self.modal = Some(Modal::Note {
                text: format!(
                    "http://{}:{} 에 이미 Basalt 서버가 있어요.\n새 설정을 적용하려면 '재시작'을 사용하세요.",
                    self.host, self.port
                ),
            });
            return;
        }
        self.set_busy(true, "서버 시작 중…");
        let tx = self.tx.clone();
        thread::spawn(move || {
            match start_server(&paths) {
                Ok(lp) => {
                    let _ = tx.send(Ev::LogReset(Some(lp.clone())));
                    let _ = tx.send(Ev::LogAppend(vec![format!(
                        "[GUI] 서버 시작 — 로그: {}",
                        lp.display()
                    )]));
                }
                Err(e) => {
                    for ln in e.lines() {
                        let _ = tx.send(Ev::LogAppend(vec![format!("[GUI] {ln}")]));
                    }
                }
            }
            let _ = tx.send(Ev::Busy(false));
        });
    }

    fn begin_stop(&mut self) {
        if self.busy {
            return;
        }
        self.set_busy(true, "서버 중지 중…");
        let tx = self.tx.clone();
        let sh = self.shared.clone();
        thread::spawn(move || {
            stop_server();
            thread::sleep(Duration::from_millis(3000));
            sh.lock().unwrap().wake = true;
            let _ = tx.send(Ev::LogAppend(vec!["[GUI] 중지 명령 완료".into()]));
            let _ = tx.send(Ev::Busy(false));
        });
    }

    fn begin_restart(&mut self) {
        if self.busy {
            return;
        }
        if let Err(e) = self.save_cfg() {
            self.modal = Some(Modal::Note { text: format!("저장 실패: {e}") });
            return;
        }
        self.set_busy(true, "재시작 중…");
        let tx = self.tx.clone();
        let sh = self.shared.clone();
        thread::spawn(move || {
            stop_server();
            thread::sleep(Duration::from_millis(3000));
            let paths = sh.lock().unwrap().paths.clone();
            match start_server(&paths) {
                Ok(lp) => {
                    {
                        let mut g = sh.lock().unwrap();
                        g.log_path = Some(lp.clone());
                        g.log_pos = 0;
                    }
                    let _ = tx.send(Ev::LogReset(Some(lp.clone())));
                    let _ = tx.send(Ev::LogAppend(vec![format!(
                        "[GUI] 서버 시작 — 로그: {}",
                        lp.display()
                    )]));
                }
                Err(e) => {
                    for ln in e.lines() {
                        let _ = tx.send(Ev::LogAppend(vec![format!("[GUI] {ln}")]));
                    }
                }
            }
            sh.lock().unwrap().wake = true;
            let _ = tx.send(Ev::Busy(false));
        });
    }

    fn confirm_ok(&mut self) {
        let kind = match self.modal {
            Some(Modal::Confirm { kind }) => Some(kind),
            _ => None,
        };
        self.modal = None;
        match kind {
            Some(ConfirmKind::Start) => self.do_start(),
            Some(ConfirmKind::Stop) => self.begin_stop(),
            Some(ConfirmKind::Restart) => self.begin_restart(),
            _ => {}
        }
    }

    fn scan_deps(&mut self) {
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
        let paths = self.paths();
        let reqf = req_file_of(&self.req, &paths);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let msgs = install_deps(&reqf, &paths);
            let empty = msgs.len() == 1 && msgs[0].starts_with("[GUI] 요구 목록 없음");
            for m in msgs {
                let _ = tx.send(Ev::LogAppend(vec![m]));
            }
            if !empty {
                let _ = tx.send(Ev::Deps("설치 종료 — '재스캔'을 눌러 확인해주세요.".into(), vec![]));
            }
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
        let value = if alias_mode { r.alias.clone() } else { r.temp.clone() };
        self.edit_buf = value;
        let caret = utf16len(&self.edit_buf);
        self.caret[SLOT_MODAL] = caret;
        self.modal = Some(Modal::EditRow {
            idx: i,
            alias_mode,
            value: self.edit_buf.clone(),
        });
        let h = self.slot_handles[SLOT_MODAL].clone();
        window.focus(&h);
    }

    fn commit_edit(&mut self) {
        if let Some(Modal::CfgEdit { path, .. }) = self.modal.clone() {
            let value = self.edit_buf.trim().to_string();
            apply_cfg_edit(&mut self.cfg, &path, &value);
            self.push_log(&format!(
                "[GUI] {path} = {} — '설정 저장'을 누르면 파일에 반영돼요.",
                if value.is_empty() { "(제거)" } else { &value }
            ));
            self.modal = None;
            self.marked[SLOT_MODAL].clear();
            return;
        }
        if let Some(Modal::EditRow { idx, alias_mode, .. }) = self.modal.clone() {
            let value = self.edit_buf.clone();
            if let Some(r) = self.rows.get_mut(idx) {
                if alias_mode {
                    if !value.trim().is_empty() {
                        r.alias = value.trim().to_string();
                    }
                } else {
                    r.temp = value.trim().to_string();
                }
            }
        }
        self.modal = None;
        self.marked[SLOT_MODAL].clear();
    }

    fn open_cfg_edit(&mut self, path: &str, label: &str, window: &mut Window) {
        self.edit_buf = cfg_get_path(&self.cfg, path);
        let caret = utf16len(&self.edit_buf);
        self.caret[SLOT_MODAL] = caret;
        self.modal = Some(Modal::CfgEdit {
            path: path.to_string(),
            label: label.to_string(),
        });
        let h = self.slot_handles[SLOT_MODAL].clone();
        window.focus(&h);
    }

    fn toggle_cfg_bool(&mut self, path: &str) {
        let on = cfg_get_path(&self.cfg, path) == "true";
        let next = if on { "false" } else { "true" };
        apply_cfg_edit(&mut self.cfg, path, next);
        self.push_log(&format!(
            "[GUI] {path} = {next} — '설정 저장'을 누르면 파일에 반영돼요."
        ));
    }

    /// Windows 기본 폴더 선택 대화상자(PowerShell) — 결과 채널은 tick()에서 줍는다.
    fn start_hermes_pick(&mut self) {
        if self.pick_pending {
            return;
        }
        let (ptx, prx) = std::sync::mpsc::channel();
        self.pick_rx = Some(prx);
        self.pick_pending = true;
        thread::spawn(move || {
            use std::os::windows::process::CommandExt as _;
            let ps = "Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description='Hermes 설정 폴더 선택'; if($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK){[Console]::Out.Write($d.SelectedPath)}";
            let out = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", ps])
                .creation_flags(0x08000000)
                .output();
            let s = match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                Err(_) => String::new(),
            };
            let _ = ptx.send(s);
        });
    }

    fn cycle_vision(&mut self) {
        self.vision = match self.vision.as_str() {
            "dynamic" => "static",
            "static" => "off",
            _ => "dynamic",
        }
        .to_string();
    }

    fn slot_of_focus(&self) -> Option<usize> {
        if matches!(self.modal, Some(Modal::EditRow { .. }) | Some(Modal::CfgEdit { .. })) {
            return Some(SLOT_MODAL);
        }
        match self.focus {
            Some(Field::Base) => Some(0),
            Some(Field::Host) => Some(1),
            Some(Field::Port) => Some(2),
            Some(Field::Ctx) => Some(3),
            Some(Field::Vram) => Some(4),
            Some(Field::Req) => Some(5),
            Some(Field::Hermes) => Some(7),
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
            _ => self.focus,
        };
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
                let Some(slot) = self.slot_of_focus() else { return };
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
                self.modal = None;
                self.marked.iter_mut().for_each(|m| m.clear());
                window.blur();
                self.focus = None;
                return;
            }
            if self.focus.take().is_some() {
                window.blur();
            }
            return;
        }
        // 그 외 키는 입력 필드가 포커스된 경우 handle_input(WM_CHAR)에 양도
        if self.slot_of_focus().is_some() {
            // v1.2: Enter — 모달 열려 있으면 어느 슬롯에서든 확정(기존엔 포커스
            // 브랜치가 삼켜서 저장 버튼 클릭만 됐었음), 아니면 Base=적용.
            if matches!(ks.key.as_str(), "enter" | "return") {
                match self.modal.clone() {
                    Some(Modal::EditRow { .. }) | Some(Modal::CfgEdit { .. }) => {
                        self.commit_edit();
                    }
                    Some(Modal::Confirm { .. }) => self.confirm_ok(),
                    Some(Modal::Note { .. }) => self.modal = None,
                    None => {
                        if self.slot_of_focus() == Some(0) {
                            self.do_apply_path();
                        }
                    }
                }
                return;
            }
            // Tab으로 필드 순환 (WM_CHAR로 오지 않을 수 있어 여기서 처리)
            if ks.key == "tab" {
                if self.modal.is_some() {
                    return;
                }
                let cur = self.slot_of_focus().unwrap_or(0);
                let order = [0usize, 1, 2, 3, 4, 5, 7];
                let nxt = order
                    .iter()
                    .position(|&s| s == cur)
                    .map(|p| order[(p + 1) % order.len()])
                    .unwrap_or(0);
                self.focus_slot(nxt, window);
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
                    "left" => caret = caret.saturating_sub(1),
                    "right" => caret = (caret + 1).min(len),
                    "home" => caret = 0,
                    "end" => caret = len,
                    _ => {}
                }
                self.caret[slot] = caret;
                return;
            }
            // Base 경로 필드에서 Enter → 적용
            if matches!(ks.key.as_str(), "enter" | "return")
                && self.slot_of_focus() == Some(0)
                && self.modal.is_none()
            {
                self.do_apply_path();
            }
            return;
        }
        // 포커스된 입력이 없을 때만: 모달 Confirm 단축키
        match self.modal.clone() {
            Some(Modal::Confirm { .. }) => {
                if matches!(ks.key.as_str(), "enter" | "return") {
                    self.confirm_ok();
                }
            }
            Some(Modal::EditRow { .. }) | Some(Modal::CfgEdit { .. }) => {
                if matches!(ks.key.as_str(), "enter" | "return") {
                    self.commit_edit();
                }
            }
            Some(Modal::Note { .. }) => {
                if matches!(ks.key.as_str(), "enter" | "return") {
                    self.modal = None;
                }
            }
            None => {}
        }
    }

    // ---------------- 틱 ----------------
    fn tick(&mut self) {
        self.tick_n = self.tick_n.wrapping_add(1);
        self.blink = self.tick_n % 5 < 3;
        // '폴더…' 대화상자 결과 수신 (대화로가 닫히면 채널이 닫힌다)
        if self.pick_pending {
            let done = match self.pick_rx.as_ref().map(|rx| rx.try_recv()) {
                None => true,
                Some(Ok(s)) => {
                    if !s.is_empty() {
                        self.hermes_path = s.clone();
                        save_setting("hermes", &s);
                        self.push_log(&format!("[GUI] Hermes 경로 지정: {s}"));
                    } else {
                        self.push_log("[GUI] Hermes 폴더 선택 취소됨");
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
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Status(Some(d)) => {
                    self.up = true;
                    self.model_name = d
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.engine = d
                        .get("engine")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.uptime = d.get("uptime_secs").and_then(Value::as_f64);
                    if let Some(lt) = d.get("last_timings") {
                        let now = win::now_unix();
                        let age = lt
                            .get("at")
                            .and_then(Value::as_f64)
                            .map(|a| now - a)
                            .unwrap_or(9999.0);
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
                Ev::Status(None) => {
                    self.up = false;
                    self.uptime = None;
                    if self.was_up == Some(true) {
                        self.push_log("[GUI] 서버 응답 없음 (중지됨)");
                    }
                    self.was_up = Some(false);
                }
                Ev::Res(cpu, ram, gpu) => {
                    self.cpu = cpu;
                    if ram.is_some() {
                        self.ram = ram;
                    }
                    if gpu.is_some() {
                        self.gpu = gpu;
                    }
                }
                Ev::LogReset(p) => {
                    self.logs.clear();
                    self.tail_skip = 0;
                    if let Some(p) = &p {
                        self.logs
                            .push_back(format!("[GUI] 로그 팔로잉: {}", p.display()));
                    }
                }
                Ev::LogAppend(lines) => {
                    for l in lines {
                        self.logs.push_back(l);
                    }
                    while self.logs.len() > 4000 {
                        self.logs.pop_front();
                    }
                    if self.tail_skip > 0 {
                        let max_skip = self.logs.len().saturating_sub(30);
                        self.tail_skip = self.tail_skip.min(max_skip);
                    }
                }
                Ev::Busy(b) => {
                    self.set_busy(b, if b { "" } else { "" });
                    if !b {
                        self.status_label =
                            if self.up { "실행 중" } else { "중지됨" }.into();
                    }
                }
                Ev::Deps(msg, lines) => {
                    self.deps_msg = msg;
                    self.deps_lines = lines;
                }
            }
        }
        if !self.busy {
            self.status_label = if self.up { "실행 중" } else { "중지됨" }.into();
        }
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
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_px()
        .text_size(px(size))
        .font_weight(if bold { FontWeight(700.0) } else { FontWeight(400.0) })
        .text_color(col(color, 1.0))
        .min_w_0()
        .children(text.split('\n').map(|l| {
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(size))
                .child(if l.is_empty() { " ".to_string() } else { l.to_string() })
                .into_any_element()
        }))
        .into_any_element()
}

fn card_body(title: String, width: Pixels, children: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w(width)
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .gap_2()
        .bg(col(CARD, 1.0))
        .border_1()
        .border_color(col(BORDER, 1.0))
        .rounded(px(12.0))
        .px_4()
        .py_3()
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight(700.0))
                .text_color(col(TEXT_SUB, 1.0))
                .child(title),
        )
        .children(children)
        .into_any_element()
}

fn lb(t: &str) -> AnyElement {
    div()
        .text_size(px(10.5))
        .text_color(col(TEXT_SUB, 1.0))
        .child(t.to_string())
        .into_any_element()
}

fn btn(
    id: &'static str,
    label: String,
    color: u32,
    width: f32,
    enabled: bool,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(ElementId::from(SharedString::from(format!("{id}::{label}::{enabled}"))))
        .w(px(width))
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
        .on_click(move |e, w, c| on(e, w, c))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight(700.0))
                .text_color(col(color, if enabled { 1.0 } else { 0.35 }))
                .child(label),
        )
        .into_any_element()
}

// ---------------- 실제 텍스트 입력 (v1.1) ----------------
// 슬롯: 0=base 1=host 2=port 3=ctx 4=vram 5=req 6=모달(온도/별칭)
const SLOT_MODAL: usize = 6;

fn utf16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn splice_utf16(s: &mut String, r: std::ops::Range<usize>, ins: &str, caret: &mut usize) {
    let units: Vec<u16> = s.encode_utf16().collect();
    let a = r.start.min(units.len());
    let b = r.end.min(units.len()).max(a);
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
    let v = if value == "true" {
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
        if !is_commit_enter && !is_tab && !is_delete_signal && text.chars().all(|c| c.is_control()) {
            return;
        }
        dash.update(cx, |d, _cx| {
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
    blink: bool,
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
        .h(px(30.0))
        .flex()
        .items_center()
        .px_2()
        .bg(col(INSET, 1.0))
        .border_1()
        .border_color(col(if focused { ACCENT } else { BORDER }, 1.0))
        .rounded(px(8.0))
        .cursor_text()
        .on_click(move |e, w, c| on(e, w, c))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(col(TEXT, 1.0))
                .child(value),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(col(ACCENT, 1.0))
                .child(if focused && blink { "▎" } else { "  " }.to_string()),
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
                .w(px(120.0))
                .text_size(px(12.0))
                .text_color(col(TEXT, 1.0))
                .child(name.to_string()),
        )
        .child(
            div()
                .flex_1()
                .h(px(14.0))
                .rounded(px(7.0))
                .bg(col(INSET, 1.0))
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
                .w(px(190.0))
                .text_size(px(12.0))
                .text_color(col(TEXT_SUB, 1.0))
                .child(val_text),
        )
        .into_any_element()
}

fn modal_card(
    title: &str,
    color: u32,
    body: Vec<AnyElement>,
    buttons: Vec<AnyElement>,
) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(col(0x0a0e16, 0.72))
        .child(
            div()
                .w(px(520.0))
                .flex()
                .flex_col()
                .gap_3()
                .p_5()
                .bg(col(CARD, 1.0))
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
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(body),
                )
                .child(div().flex().justify_end().gap_2().children(buttons)),
        )
        .into_any_element()
}

fn status_dot(up: bool) -> AnyElement {
    div()
        .size(px(11.0))
        .rounded_full()
        .bg(col(if up { GREEN } else { RED }, 1.0))
        .into_any_element()
}

// ---------------- 렌더 ----------------
impl Render for Dash {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 부팅 직후 창에 포커스 경로가 없어 키보드 이벤트가 드롭되던 버그 대응:
        // 두 번째 렌더(첫 페인트 이후)에 루트를 1회 포커싱한다.
        self.focus_try += 1;
        if self.focus_try == 2 {
            window.focus(&self.root_focus);
        }
        let rows = self.rows.clone();
        let modal = self.modal.clone();
        let vision = self.vision.clone();
        let busy = self.busy;
        let up = self.up;
        let focus = self.focus;
        let blink = self.blink;
        let entity = cx.entity();

        // 헤더
        let uptime_txt = self
            .uptime
            .map(|s| format!(" · {}", fmt_uptime(s)))
            .unwrap_or_default();
        let sub_info = format!(
            "{}{}{}{}",
            self.base,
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
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight(800.0))
                    .text_color(col(TEXT, 1.0))
                    .child("Basalt 서버 관리자"),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight(700.0))
                    .px_2()
                    .py_0p5()
                    .bg(col(PURPLE, 0.18))
                    .text_color(col(PURPLE, 1.0))
                    .rounded(px(6.0))
                    .child("v1.1.1"),
            )
            .child(status_dot(up))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight(700.0))
                    .text_color(col(if up { GREEN } else { RED }, 1.0))
                    .child(self.status_label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.0))
                    .text_color(col(TEXT_SUB, 1.0))
                    .child(sub_info),
            );

        // 경로 카드
        let mut path_children = vec![lb(
            "Basalt 경로  (bin\\basalt.exe가 있는 설치 폴더) — Enter 키로 적용",
        )];
        path_children.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_box(
                    "f-base",
                    self.base.clone(),
                    focus == Some(Field::Base),
                    blink,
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
                    ACCENT,
                    100.0,
                    true,
                    cx.listener(|this, _, _, _| this.do_auto_path()),
                ))
                .child(btn(
                    "b-apply",
                    "적용".into(),
                    GREEN,
                    80.0,
                    true,
                    cx.listener(|this, _, _, _| this.do_apply_path()),
                ))
                .into_any_element(),
        );
        path_children.push(lb("Hermes 경로  (hermes.exe가 있는 폴더 — 'Hermes 실행' 버튼용, Enter로 적용)"));
        path_children.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_box(
                    "f-hermes",
                    self.hermes_path.clone(),
                    focus == Some(Field::Hermes),
                    blink,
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
                        RED,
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
                    ACCENT,
                    80.0,
                    !self.pick_pending,
                    cx.listener(|this, _, _, _| this.start_hermes_pick()),
                ))
                .into_any_element(),
        );

        // 제어 카드
        let mut ctl_children = vec![lb("서버")];
        ctl_children.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(btn(
                    "b-start",
                    "서버 시작".into(),
                    GREEN,
                    110.0,
                    !busy,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Start,
                        })
                    }),
                ))
                .child(btn(
                    "b-stop",
                    "중지".into(),
                    RED,
                    80.0,
                    !busy,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Stop,
                        })
                    }),
                ))
                .child(btn(
                    "b-restart",
                    "재시작".into(),
                    AMBER,
                    90.0,
                    !busy,
                    cx.listener(|this, _, _, _| {
                        this.modal = Some(Modal::Confirm {
                            kind: ConfirmKind::Restart,
                        })
                    }),
                ))
                .child(btn(
                    "b-save",
                    "설정 저장".into(),
                    ACCENT,
                    105.0,
                    !busy,
                    cx.listener(|this, _, _, _| this.do_save_only()),
                ))
                .child(btn(
                    "b-refresh",
                    "새로고침".into(),
                    TEXT_SUB,
                    95.0,
                    true,
                    cx.listener(|this, _, _, _| {
                        this.shared.lock().unwrap().wake = true;
                    }),
                ))
                .child(btn(
                    "b-openbase",
                    "폴더 열기".into(),
                    TEXT_SUB,
                    95.0,
                    true,
                    cx.listener(|this, _, _, _| this.open_base()),
                ))
                .child(btn(
                    "b-openlogs",
                    "로그 폴더".into(),
                    TEXT_SUB,
                    95.0,
                    true,
                    cx.listener(|this, _, _, _| this.open_logs()),
                ))
                .child(btn(
                    "b-hermes",
                    "Hermes 실행".into(),
                    PURPLE,
                    110.0,
                    true,
                    cx.listener(|this, _, _, _| this.launch_hermes()),
                ))
                .into_any_element(),
        );
        if busy {
            ctl_children.push(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight(700.0))
                    .text_color(col(RED, 1.0))
                    .child(format!(
                        "⚠ {} — 서버 종료 중이거나 시작 직전일 수 있어요. 이 상태에서 종료하면 프로세스가 고아로 남을 수 있습니다.",
                        self.status_label
                    ))
                    .into_any_element(),
            );
        }

        // 모델 카드
        let mut model_children =
            vec![lb("서버에 올릴 모델  (별칭·온도는 클릭해서 수정, 저장 시 반영)")];
        let model_rows: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mark = if r.enabled { "☑" } else { "☐" };
                let mark_color = if r.enabled { GREEN } else { TEXT_SUB };
                let file = base_name(&r.path).to_string();
                let alias_disp: String = if r.alias.chars().count() > 20 {
                    let t: String = r.alias.chars().take(19).collect();
                    format!("{t}…")
                } else {
                    r.alias.clone()
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .bg(col(INSET, if r.enabled { 0.8 } else { 0.4 }))
                    .rounded(px(8.0))
                    .child(
                        div()
                            .id(ElementId::from(SharedString::from(format!("mtoggle{i}"))))
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, _| this.toggle_row(i)))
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
                                    .text_color(col(TEXT, 1.0))
                                    .child(file.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(ElementId::from(SharedString::from(format!("malias{i}"))))
                            .w(px(220.0))
                            .overflow_hidden()
                            .text_size(px(12.5))
                            .text_color(col(ACCENT, 1.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, _| this.open_edit(i, true, window)))
                            .child(alias_disp),
                    )
                    .child(
                        div()
                            .w(px(80.0))
                            .text_size(px(12.0))
                            .text_color(col(TEXT_SUB, 1.0))
                            .child(format!("{:.1} GB", r.size)),
                    )
                    .into_any_element()
            })
            .collect();
        model_children.extend(model_rows);
        if rows.is_empty() {
            model_children.push(
                div()
                    .text_size(px(12.0))
                    .text_color(col(TEXT_SUB, 1.0))
                    .child("models 폴더에서 .basalt 파일을 찾지 못했어요. 경로를 확인해주세요.")
                    .into_any_element(),
            );
        }

        // 의존성 카드
        let dep_children = vec![
            lb("의존성 요구 목록 (requirements.txt)  —  요구 할 의존성을 입력하세요."),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_box(
                    "f-req",
                    self.req.clone(),
                    focus == Some(Field::Req),
                    blink,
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
                    "재스캔".into(),
                    ACCENT,
                    90.0,
                    true,
                    cx.listener(|this, _, _, _| this.scan_deps()),
                ))
                .child(btn(
                    "b-install",
                    "재설치".into(),
                    AMBER,
                    90.0,
                    true,
                    cx.listener(|this, _, _, _| this.install_deps()),
                ))
                .into_any_element(),
            multiline(&self.deps_msg, 11.5, TEXT_SUB, false),
            {
                let dw = (window.viewport_size().width - px(88.0)) / 2.0;
                let dl = self.deps_lines.clone();
                let cell = |s: &String| {
                    let c = if s.starts_with('\u{2714}') {
                        GREEN
                    } else if s.starts_with('\u{26a0}') {
                        AMBER
                    } else {
                        RED
                    };
                    div()
                        .w(dw)
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(col(c, 1.0))
                                .child(s.clone()),
                        )
                        .into_any_element()
                };
                let col_of = |idx: Vec<usize>| -> AnyElement {
                    let mut col = div().flex().flex_col().gap_px().flex_shrink_0();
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
                    .flex_shrink_0()
                    .child(col_of(left))
                    .when(!right.is_empty(), |d| d.child(col_of(right)))
                    .into_any_element()
            }
        ];

        // 서버 설정 카드
        let cfg_children = vec![
            lb("서버 설정  (설정 저장 또는 재시작 시 반영)"),
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(lb("Host"))
                        .child(field_box(
                            "f-host",
                            self.host.clone(),
                            focus == Some(Field::Host),
                            blink,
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
                        .child(lb("Port"))
                        .child(field_box(
                            "f-port",
                            self.port.clone(),
                            focus == Some(Field::Port),
                            blink,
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
                        .child(lb("max-context"))
                        .child(field_box(
                            "f-ctx",
                            self.ctx.clone(),
                            focus == Some(Field::Ctx),
                            blink,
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
                        .child(lb("vram-reserve-mib"))
                        .child(field_box(
                            "f-vram",
                            self.vram.clone(),
                            focus == Some(Field::Vram),
                            blink,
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
                        .child(lb("Vision (클릭으로 순환)"))
                        .child(btn_s(
                            "b-vision",
                            format!("Vision: {vision}"),
                            ACCENT,
                            150.0,
                            true,
                            cx.listener(|this, _, _, _| this.cycle_vision()),
                        )),
                )
                .into_any_element(),
        ];

        // 자원 카드
        let vram_txt = self
            .gpu
            .map(|(_, u, t)| format!("{u:.1} / {t:.1} GB"))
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
                ACCENT,
            ),
            meter(
                "RAM",
                self.ram
                    .map(|(u, t)| format!("{u:.1} / {t:.1} GB"))
                    .unwrap_or_else(|| "—".into()),
                self.ram
                    .map(|(u, t)| if t > 0.0 { (u / t) as f32 } else { 0.0 })
                    .unwrap_or(0.0),
                AMBER,
            ),
            meter("VRAM", vram_txt, vram_frac, GREEN),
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
                ACCENT,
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
                GREEN,
            ),
        ];

        // 로그 카드
        let total = self.logs.len();
        let end = total.saturating_sub(self.tail_skip);
        let start = end.saturating_sub(30);
        let log_lines: Vec<AnyElement> = self
            .logs
            .iter()
            .skip(start)
            .take(end - start)
            .map(|l| {
                div()
                    .text_size(px(11.0))
                    .text_color(col(TEXT, 0.9))
                    .child(l.clone())
                    .into_any_element()
            })
            .collect();
        let log_children = vec![
            lb(&format!(
                "서버 로그  (최근 30줄 · 마우스 휠로 스크롤 · {}줄)",
                total
            )),
            div()
                .id("logbox")
                .h(px(160.0))
                .flex()
                .flex_col()
                .gap_px()
                .p_2()
                .bg(col(INSET, 1.0))
                .rounded(px(8.0))
                .overflow_hidden()
                .font_family("Consolas")
                .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, _| {
                    if let ScrollDelta::Lines(p) = &ev.delta {
                        let step = (3.0 * p.y.abs()) as usize;
                        if p.y < 0.0 {
                            this.tail_skip =
                                (this.tail_skip + step).min(this.logs.len().saturating_sub(30));
                        } else {
                            this.tail_skip = this.tail_skip.saturating_sub(step);
                        }
                    }
                }))
                .children(log_lines)
                .into_any_element(),
        ];

        // 모달
        let overlay: Option<AnyElement> = modal.map(|m| match m {
            Modal::Note { text } => modal_card(
                "알림",
                ACCENT,
                text.split('\n')
                    .map(|ln| {
                        div()
                            .text_size(px(13.0))
                            .text_color(col(TEXT, 1.0))
                            .child(ln.to_string())
                            .into_any_element()
                    })
                    .collect(),
                vec![btn(
                    "m-ok",
                    "확인".into(),
                    ACCENT,
                    90.0,
                    true,
                    cx.listener(|this, _, _, _| this.modal = None),
                )],
            ),
            Modal::Confirm { kind } => {
                let (title, text, acc) = match kind {
                    ConfirmKind::Start => ("시작 확인", "Basalt 서버를 시작하시겠습니까?", GREEN),
                    ConfirmKind::Stop => (
                        "중지 확인",
                        "Basalt 서버를 중지하시겠습니까?\n이 서버로 Hermes 채팅이 구동 중이면 대화가 끊깁니다.",
                        RED,
                    ),
                    ConfirmKind::Restart => (
                        "재시작 확인",
                        "Basalt 서버를 재시작하시겠습니까?\n이 서버로 Hermes 채팅이 구동 중이면 대화가 끊깁니다.",
                        RED,
                    ),
                };
                modal_card(
                    title,
                    acc,
                    text.split('\n')
                        .map(|ln| {
                            div()
                                .text_size(px(13.0))
                                .text_color(col(TEXT, 1.0))
                                .child(ln.to_string())
                                .into_any_element()
                        })
                        .collect(),
                    vec![
                        btn(
                            "m-cancel",
                            "취소".into(),
                            TEXT_SUB,
                            90.0,
                            true,
                            cx.listener(|this, _, _, _| this.modal = None),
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
                ACCENT,
                vec![
                    div()
                        .text_size(px(12.0))
                        .text_color(col(TEXT_SUB, 1.0))
                        .child(format!(
                            "{path} — Enter로 저장, Esc로 취소 · 비우면 설정에서 제거"
                        ))
                        .into_any_element(),
                    div()
                        .id(ElementId::from("f-cfg"))
                        .track_focus(&self.slot_handles[SLOT_MODAL])
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .px_2()
                        .bg(col(INSET, 1.0))
                        .border_1()
                        .border_color(col(ACCENT, 1.0))
                        .rounded(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(TEXT, 1.0))
                                .child(if self.marked[SLOT_MODAL].is_empty() {
                                    self.edit_buf.clone()
                                } else {
                                    format!("{}▏{}", self.edit_buf, self.marked[SLOT_MODAL])
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(ACCENT, 1.0))
                                .child(if blink { "▎" } else { "  " }.to_string()),
                        )
                        .child(InputBridge {
                            fh: self.slot_handles[SLOT_MODAL].clone(),
                            dash: entity.clone(),
                            slot: SLOT_MODAL,
                        })
                        .into_any_element(),
                ],
                vec![
                    btn(
                        "m-cfg-cancel",
                        "취소".into(),
                        TEXT_SUB,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.modal = None),
                    ),
                    btn(
                        "m-cfg-ok",
                        "저장".into(),
                        GREEN,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.commit_edit()),
                    ),
                ],
            ),
            Modal::EditRow {
                idx: _,
                alias_mode,
                value: _,
            } => modal_card(
                if alias_mode { "별칭 수정" } else { "온도 수정" },
                ACCENT,
                vec![
                    div()
                        .text_size(px(12.0))
                        .text_color(col(TEXT_SUB, 1.0))
                        .child(if alias_mode {
                            "모델 별칭 (alias) — Enter로 저장, Esc로 취소"
                        } else {
                            "표본 온도(temperature) — 비우면 설정에서 제거 (예: 0.7)"
                        })
                        .into_any_element(),
                    div()
                        .id(ElementId::from("f-modal"))
                        .track_focus(&self.slot_handles[SLOT_MODAL])
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .px_2()
                        .bg(col(INSET, 1.0))
                        .border_1()
                        .border_color(col(ACCENT, 1.0))
                        .rounded(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(TEXT, 1.0))
                                .child(if self.marked[SLOT_MODAL].is_empty() {
                                    self.edit_buf.clone()
                                } else {
                                    format!("{}▏{}", self.edit_buf, self.marked[SLOT_MODAL])
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(col(ACCENT, 1.0))
                                .child(if blink { "▎" } else { "  " }.to_string()),
                        )
                        .child(InputBridge {
                            fh: self.slot_handles[SLOT_MODAL].clone(),
                            dash: entity.clone(),
                            slot: SLOT_MODAL,
                        })
                        .into_any_element(),
                ],
                vec![
                    btn(
                        "m-cancel2",
                        "취소".into(),
                        TEXT_SUB,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.modal = None),
                    ),
                    btn(
                        "m-ok2",
                        "저장".into(),
                        GREEN,
                        90.0,
                        true,
                        cx.listener(|this, _, _, _| this.commit_edit()),
                    ),
                ],
            ),
        });

        // gpui flex_col에서 %폭은 자식 min-content에 밀린다 → 뷰포트 기반 px 폭
        let card_w = window.viewport_size().width - px(32.0);
        // v1.2 세부설정 확장 섹션 (온도 + config 세부) — 클릭 토글
        let mut adv_inner: Vec<AnyElement> = Vec::new();
        if self.adv_open {
            adv_inner.push(lb("모델 온도  (클릭하여 수정 — 비우면 설정에서 제거)"));
            for (i, r) in self.rows.iter().enumerate() {
                let tv = if r.temp.is_empty() {
                    "—".to_string()
                } else {
                    r.temp.clone()
                };
                adv_inner.push(
                    div()
                        .id(ElementId::from(SharedString::from(format!("advt{i}"))))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .bg(col(INSET, 0.5))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, _| {
                            this.open_edit(i, false, window)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(12.0))
                                .text_color(col(TEXT, 1.0))
                                .child({
                                    let mut s: String = r.alias.chars().take(30).collect();
                                    if r.alias.chars().count() > 30 {
                                        s.push('…');
                                    }
                                    s
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(col(AMBER, 1.0))
                                .child(format!("T {tv}")),
                        )
                        .into_any_element(),
                );
            }
            adv_inner.push(lb("config 세부  (basalt_config.json — '설정 저장' 시 반영)"));
            for (path, label, is_bool) in [
                ("engine.resident-experts", "상주 전문가 (resident-experts)", true),
                ("engine.expert-cache", "전문가 캐시 (expert-cache)", false),
                ("engine.spec", "전문가 수 (spec)", false),
                ("engine.max-running", "동시 실행 (max-running)", false),
                ("engine.ram-reserve-mib", "RAM 예약 (ram-reserve-mib)", false),
                ("server.request-lines", "요청 로그 (request-lines)", true),
            ] {
                let curv = cfg_get_path(&self.cfg, path);
                let show = if is_bool {
                    if curv == "true" {
                        "켜기"
                    } else {
                        "끄기"
                    }
                    .to_string()
                } else if curv.is_empty() {
                    "미설정".to_string()
                } else {
                    curv.clone()
                };
                let p = path.to_string();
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
                        .bg(col(INSET, 0.5))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx2| {
                            if is_bool {
                                this.toggle_cfg_bool(&p);
                                cx2.notify();
                            } else {
                                this.open_cfg_edit(&p, &lbl_click, window);
                            }
                        }))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(12.0))
                                .text_color(col(TEXT, 1.0))
                                .child(lbl),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(col(if is_bool { GREEN } else { ACCENT }, 1.0))
                                .child(show),
                        )
                        .into_any_element(),
                );
            }
        }
        let adv_panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .bg(col(CARD, 1.0))
            .border_1()
            .border_color(col(BORDER, 1.0))
            .rounded(px(10.0))
            .child(
                div()
                    .id(ElementId::from("adv-toggle"))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, _| {
                        this.adv_open = !this.adv_open;
                    }))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(col(ACCENT, 1.0))
                            .child(if self.adv_open {
                                "▾ 세부 설정 · 온도"
                            } else {
                                "▸ 세부 설정 · 온도"
                            }
                            .to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(10.5))
                            .text_color(col(TEXT_SUB, 1.0))
                            .child("모델 온도 · config 세부 (클릭으로 펼침)"),
                    ),
            )
            .when(self.adv_open, |d| d.children(adv_inner));

        let content = div()
            .id("root")
            .track_focus(&self.root_focus)
            .size_full()
            .min_w_0()
            .w_full().overflow_y_scroll().track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .child(header)
            .child(card_body("Basalt 경로".into(), card_w, path_children))
            .child(card_body("서버 제어".into(), card_w, ctl_children))
            .child(card_body("모델 선택".into(), card_w, model_children))
            .child(card_body("의존성".into(), card_w, dep_children))
            .child(card_body("서버 설정".into(), card_w, cfg_children))
            .child(card_body("자원".into(), card_w, res_children))
            .child(adv_panel)
            .child(card_body("로그".into(), card_w, log_children));

        div()
            .relative()
            .size_full()
            .bg(col(BG, 1.0))
            .text_color(col(TEXT, 1.0))
            // v1.2: 키 리스너는 최상위 조상에 부착. 모달은 content의 형제라
            // content에 붙이면 모달 포커스 시 dispatch_path에 안 잡혀
            // 백스페이스/화살표가 죽어 있었음(12-12 실측: diff bbox = None).
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = ev.keystroke.clone();
                this.handle_key(&ks, window, cx);
            }))
            .child(content)
            .when_some(overlay, |d, o| d.child(o))
    }
}

/// 동적 라벨 버튼 (Vision 등)
fn btn_s(
    id: &'static str,
    label: String,
    color: u32,
    width: f32,
    enabled: bool,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(ElementId::from(SharedString::from(format!("{id}::{label}"))))
        .w(px(width))
        .h(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(col(color, if enabled { 0.16 } else { 0.07 }))
        .border_1()
        .border_color(col(color, if enabled { 0.65 } else { 0.25 }))
        .rounded(px(8.0))
        .cursor_pointer()
        .on_click(move |e, w, c| on(e, w, c))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight(700.0))
                .text_color(col(color, 1.0))
                .child(label),
        )
        .into_any_element()
}

#[cfg(windows)]
mod win_max {
    //! 시작 시 1회 자체 최대화. gpui 0.2.2 는 maximize 공개 API 가 없어
    //! hwnd 를 찾아 SW_MAXIMIZE 를 보낸다(타이틀바 최대화 버튼과 동일 경로라
    //! PMv2/DPI 처리도 gpui 윈도우 프로시저를 그대로 지난다).
    //! 단 FindWindowW 는 이 환경에서 이유없이 실패하므로(12-12 실측) 자기 PID 의
    //! 최상위 가시창을 EnumWindows 로 직접 매칭한다.
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: Option<extern "system" fn(h: isize, l: isize) -> i32>, l: isize) -> i32;
        fn GetWindowThreadProcessId(h: isize, pid: *mut u32) -> u32;
        fn IsWindowVisible(h: isize) -> i32;
        fn GetWindowTextLengthW(h: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    extern "system" fn gather(h: isize, l: isize) -> i32 {
        let (want_pid, out) = unsafe { &*(l as *const (u32, *mut isize)) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if pid == *want_pid && unsafe { IsWindowVisible(h) } != 0
            && unsafe { GetWindowTextLengthW(h) } > 0
        {
            unsafe { **out = h };
        }
        1
    }
    pub fn maximize_once() {
        let me = std::process::id();
        for _ in 0..25 {
            let mut found: isize = 0;
            let key = (me, &mut found as *mut isize);
            unsafe { EnumWindows(Some(gather), &key as *const _ as isize) };
            if found != 0 {
                unsafe { ShowWindow(found, 3) }; // SW_MAXIMIZE
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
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
                    // Bounds 는 LOGICAL px(gpui PMv2 매니페스트로 창은 Per-Monitor-V2).
                    // 125% 모니터에서 1500x1160 logical = phys 1875x1450 로 1080p 를
                    // 넘쳐 하단이 잘렸던 것. 1180x850 logical 은 125% 에서 phys
                    // 1475x1062 로 1080p 작업영역에 맞고 디자인 폭 1180 과 동일.
                    size(px(1180.0), px(850.0)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Basalt 서버 관리자 v1.1.1")),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(980.0), px(680.0))),
                ..Default::default()
            },
            move |_window: &mut Window, _cx| dash.clone(),
        )
        .ok();
        // 창이 뜨면 최대화로 전환(사용자 모니터를 가득 채움; 축소/이동은 자유).
        std::mem::forget(cx.spawn(async move |_cx: &mut AsyncApp| {
            win_max::maximize_once();
        }));
        // Task 핸들 드롭 취소 방지를 위해 영구 보유 (앱 생명주기 = 루프 생명주기)
        std::mem::forget(cx.spawn(async move |cx: &mut AsyncApp| {
            loop {
                bg.timer(Duration::from_millis(400)).await;
                let ok = dash2
                    .update(cx, |d, cx| {
                        d.tick();
                        cx.notify();
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
    });
}
