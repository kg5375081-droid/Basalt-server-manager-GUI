// Basalt 서버 로직: 경로/설정/시작/중지/상태/의존성 (Tkinter판 basalt_gui.py 이식)
use crate::win;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const DETACHED_PROCESS: u32 = 0x0000_0008;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub const KILL_PY: &str = concat!(
    "Get-CimInstance Win32_Process | Where-Object { ",
    "($_.Name -like 'python*' -and ($_.CommandLine -like '*serve.server*')) -or ",
    "($_.Name -like 'basalt*' -and $_.Name -notlike 'basalt_gui*') -or ",
    "($_.Name -eq 'cmd.exe' -and (($_.CommandLine -like '*basalt.exe serve*') -or ($_.CommandLine -like '*Basalt*.bat*'))) ",
    "} | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }"
);

pub const KILL_LEFT: &str = concat!(
    "(Get-CimInstance Win32_Process | Where-Object { ",
    "($_.Name -like 'python*' -and ($_.CommandLine -like '*serve.server*')) -or ($_.Name -like 'basalt*' -and $_.Name -notlike 'basalt_gui*') -or ",
    "($_.Name -eq 'cmd.exe' -and (($_.CommandLine -like '*basalt.exe serve*') -or ($_.CommandLine -like '*Basalt*.bat*'))) ",
    "}).Count"
);

pub fn run_hidden<A: AsRef<OsStr>, I: IntoIterator<Item = A>>(
    prog: &str,
    args: I,
) -> std::io::Result<std::process::Output> {
    let mut c = Command::new(prog);
    c.args(args);
    c.creation_flags(CREATE_NO_WINDOW);
    c.output()
}

// ---------------- 경로 ----------------
#[derive(Clone)]
pub struct Paths {
    pub base: PathBuf,
    pub config: PathBuf,
    pub models_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub exe: PathBuf,
    pub venv_py: PathBuf,
}

impl Paths {
    pub fn new(base: &Path) -> Paths {
        Paths {
            base: base.to_path_buf(),
            config: base.join("basalt_config.json"),
            models_dir: base.join("models"),
            logs_dir: base.join("logs"),
            exe: base.join("bin").join("basalt.exe"),
            venv_py: base.join("venv").join("Scripts").join("python.exe"),
        }
    }
}

pub fn is_basalt_root(p: &Path) -> bool {
    p.join("bin").join("basalt.exe").is_file()
}

pub fn detect_basalt() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = vec![];
    if let Ok(exe) = env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.to_path_buf());
            cands.push(d.join("Basalt"));
        }
    }
    if let Ok(up) = env::var("USERPROFILE") {
        let p = PathBuf::from(up);
        cands.push(p.join("Basalt"));
        cands.push(p.join("Downloads").join("Basalt"));
    }
    if let Ok(la) = env::var("LOCALAPPDATA") {
        cands.push(PathBuf::from(la).join("Basalt"));
    }
    for c in &cands {
        if is_basalt_root(c) {
            return Some(c.clone());
        }
    }
    for c in win::mounted_drives() {
        let root = PathBuf::from(format!("{c}:/"));
        for sub in [
            PathBuf::from("Basalt"),
            PathBuf::from("Tools").join("Basalt"),
            PathBuf::from("Programs").join("Basalt"),
            PathBuf::from("Hermes").join("Basalt"),
        ] {
            let cand = root.join(sub);
            if is_basalt_root(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

// ---------------- 앱 설정 ----------------
pub fn settings_path() -> PathBuf {
    env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("BasaltGUI")
        .join("settings.json")
}

pub fn load_settings() -> Value {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

pub fn save_settings(v: &Value) {
    let p = settings_path();
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_string_pretty(v) {
        let _ = fs::write(&p, text);
    }
}

pub fn save_setting(key: &str, val: &str) {
    let mut s = load_settings();
    if let Some(o) = s.as_object_mut() {
        o.insert(key.to_string(), json!(val));
    }
    save_settings(&s);
}

// ---------------- 유틸 ----------------
pub fn base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

fn civil(t: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y0 = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y0 + 1 } else { y0 };
    (
        y,
        m,
        d,
        (secs / 3600) as u32,
        (secs % 3600 / 60) as u32,
        (secs % 60) as u32,
    )
}

/// KST 타임스탬프 "%Y%m%d-%H%M%S"
pub fn stamp() -> String {
    let (y, mo, d, h, mi, s) = civil(win::now_unix() as i64 + 9 * 3600);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

pub fn fmt_uptime(secs: f64) -> String {
    let s = secs as i64;
    if s < 90 {
        format!("{s}초")
    } else if s < 5400 {
        format!("{}분", s / 60)
    } else {
        format!("{}시간 {}분", s / 3600, s % 3600 / 60)
    }
}

// ---------------- HTTP/상태 ----------------
pub fn http_get(host: &str, port: u16, path: &str) -> Option<String> {
    let ip: Ipv4Addr = if host == "localhost" {
        Ipv4Addr::LOCALHOST
    } else {
        host.parse().ok()?
    };
    let addr = SocketAddr::new(IpAddr::V4(ip), port);
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(1500))).ok()?;
    let req = format!(
        "GET {} HTTP/1.0\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        path, host, port
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some(text.split_once("\r\n\r\n")?.1.to_string())
}

/// /v1/status + 프로세스 uptime. 서버가 Basalt가 아니거나 무응답이면 None
pub fn poll_status(host: &str, port: u16) -> Option<Value> {
    let body = http_get(host, port, "/v1/status")?;
    let mut d: Value = serde_json::from_str(&body).ok()?;
    if d.get("service").and_then(Value::as_str) != Some("basalt") {
        return None;
    }
    if let Some(pid) = win::listener_pid(port) {
        if let Some(age) = win::proc_age_secs(pid) {
            d["uptime_secs"] = json!(age);
        }
    }
    Some(d)
}

// ---------------- 모델 테이블 ----------------
#[derive(Clone)]
pub struct ModelRow {
    pub path: String,
    pub alias: String,
    pub enabled: bool,
    pub entry: Option<Value>,
    pub size: f64,
    pub temp: String,
}

pub fn load_config(paths: &Paths) -> (Value, Option<String>) {
    let mut note = None;
    let cfg = match fs::read_to_string(&paths.config) {
        Ok(t) => serde_json::from_str(&t).unwrap_or_else(|e| {
            note = Some(format!("basalt_config.json을 읽을 수 없어요: {e}"));
            json!({"version": 2, "models": [], "engine": {}, "server": {}})
        }),
        Err(_) => {
            note = Some(format!(
                "{} 이(가) 없어요. 기본값으로 시작하며, 서버가 한 번이라도 실행된 폴더라면 이 파일을 확인해주세요.",
                paths.config.display()
            ));
            json!({"version": 2, "models": [], "engine": {}, "server": {}})
        }
    };
    (cfg, note)
}

pub fn build_rows(paths: &Paths, cfg: &Value, old: &[ModelRow]) -> Vec<ModelRow> {
    let mut files: Vec<String> = fs::read_dir(&paths.models_dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.to_lowercase().ends_with(".basalt"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut by_name: HashMap<String, Value> = HashMap::new();
    if let Some(arr) = cfg.get("models").and_then(Value::as_array) {
        for e in arr {
            let b = base_name(e.get("model").and_then(Value::as_str).unwrap_or("")).to_lowercase();
            by_name.insert(b, e.clone());
        }
    }
    let old_enabled: HashMap<String, bool> =
        old.iter().map(|r| (r.path.clone(), r.enabled)).collect();
    let old_alias: HashMap<String, String> =
        old.iter().map(|r| (r.path.clone(), r.alias.clone())).collect();
    let mut rows = vec![];
    for name in files {
        let path = "models/".to_string() + &name;
        let entry = by_name.get(&name.to_lowercase()).cloned();
        let alias = old_alias
            .get(&path)
            .cloned()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                entry
                    .as_ref()
                    .and_then(|e| e.get("alias").and_then(Value::as_str).map(String::from))
            })
            .unwrap_or_else(|| {
                name.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or(name.clone())
            });
        let enabled = match old_enabled.get(&path) {
            Some(v) => *v,
            None => entry.is_some(),
        };
        let size = fs::metadata(paths.models_dir.join(&name))
            .map(|m| m.len() as f64 / 1e9)
            .unwrap_or(0.0);
        let temp = entry
            .as_ref()
            .and_then(|e| e.get("temperature"))
            .map(|t| match t.as_f64() {
                Some(f) => {
                    if (f - f.round()).abs() < 1e-9 {
                        format!("{}", f as i64)
                    } else {
                        format!("{f}")
                    }
                }
                None => t.as_str().unwrap_or("").to_string(),
            })
            .unwrap_or_default();
        rows.push(ModelRow {
            path,
            alias,
            enabled,
            entry,
            size,
            temp,
        });
    }
    rows
}

// ---------------- 설정 저장 ----------------
#[derive(Clone)]
pub struct Form {
    pub host: String,
    pub port: String,
    pub ctx: String,
    pub vram: String,
    pub vision: String,
    pub req: String,
}

pub fn save_config(
    paths: &Paths,
    cfg: &Value,
    rows: &[ModelRow],
    form: &Form,
) -> Result<(), String> {
    let mut cfg = cfg.clone();
    if let Some(o) = cfg.as_object_mut() {
        o.remove("_loaded");
    }
    let aliases: Vec<String> = rows
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.alias.trim().to_string())
        .collect();
    let mut uniq = aliases.clone();
    uniq.sort();
    uniq.dedup();
    if uniq.len() != aliases.len() {
        return Err("별칭(alias)이 중복돼요. 서로 다르게 해주세요.".into());
    }
    let mut by_base: Vec<(String, Value)> = vec![];
    for r in rows.iter().filter(|r| r.enabled) {
        let mut e = r.entry.clone().unwrap_or_else(|| json!({"gpu": "0", "kv": "int8"}));
        e["model"] = json!(r.path);
        e["alias"] = json!(r.alias.trim());
        by_base.push((base_name(&r.path).to_lowercase(), e));
    }
    let mut models: Vec<Value> = vec![];
    let mut used: Vec<String> = vec![];
    if let Some(arr) = cfg.get("models").and_then(Value::as_array) {
        for e0 in arr {
            let b = base_name(e0.get("model").and_then(Value::as_str).unwrap_or("")).to_lowercase();
            if let Some((_, e)) = by_base.iter().find(|(k, _)| *k == b) {
                models.push(e.clone());
                used.push(b);
            }
        }
    }
    for (b, e) in &by_base {
        if !used.contains(b) {
            models.push(e.clone());
        }
    }
    if models.is_empty() {
        return Err("모델을 최소 하나 선택해야 해요.".into());
    }
    // 온도 적용
    for r in rows.iter().filter(|r| r.enabled) {
        let b = base_name(&r.path).to_lowercase();
        if let Some(m) = models
            .iter_mut()
            .find(|m| base_name(m.get("model").and_then(Value::as_str).unwrap_or("")).to_lowercase() == b)
        {
            let tv = r.temp.trim();
            if !tv.is_empty() {
                let f: f64 = tv
                    .parse()
                    .map_err(|_| format!("{}: 온도는 숫자여야 해요 ({tv}).", r.alias))?;
                m["temperature"] = json!(f);
            } else if let Some(o) = m.as_object_mut() {
                o.remove("temperature");
            }
        }
    }
    cfg["models"] = json!(models);
    // server/engine
    let host = if form.host.trim().is_empty() {
        "127.0.0.1".to_string()
    } else {
        form.host.trim().to_string()
    };
    let port: u32 = form
        .port
        .trim()
        .parse()
        .map_err(|_| "포트는 1~65535 숫자여야 해요.".to_string())?;
    if !(1..=65535).contains(&port) {
        return Err("포트는 1~65535 숫자여야 해요.".into());
    }
    let mc: u64 = form
        .ctx
        .trim()
        .parse()
        .map_err(|_| "max-context는 숫자여야 해요.".to_string())?;
    let vr: u64 = form
        .vram
        .trim()
        .parse()
        .map_err(|_| "vram-reserve-mib는 숫자여야 해요.".to_string())?;
    cfg["server"]["host"] = json!(host);
    cfg["server"]["port"] = json!(port);
    cfg["engine"]["max-context"] = json!(mc);
    cfg["engine"]["vram-reserve-mib"] = json!(vr);
    cfg["engine"]["vision"] = json!(form.vision);
    // 요구 목록 경로 저장
    let mut s = load_settings();
    if let Some(o) = s.as_object_mut() {
        o.insert("requirements".into(), json!(form.req.trim()));
    }
    save_settings(&s);
    // 백업 후 기록
    let ts = stamp();
    if paths.config.exists() {
        let _ = fs::copy(&paths.config, format!("{}.bak-gui-{}", paths.config.display(), ts));
    }
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    fs::write(&paths.config, text + "\n").map_err(|e| format!("설정 쓰기 실패: {e}"))?;
    Ok(())
}

// ---------------- 시작/중지 ----------------
/// 서버 시작. 성공 시 로그 파일 경로
pub fn start_server(paths: &Paths) -> Result<PathBuf, String> {
    if !paths.exe.is_file() {
        return Err(format!("Basalt 설치를 확인할 수 없어요:\n{}", paths.base.display()));
    }
    fs::create_dir_all(&paths.logs_dir).map_err(|e| e.to_string())?;
    let log_path = paths
        .logs_dir
        .join(format!("gui-{}.stdout.log", stamp()));
    let file = fs::File::create(&log_path).map_err(|e| format!("로그 생성 실패: {e}"))?;
    let cache = paths.base.join("cache");
    let pythonw = paths
        .venv_py
        .parent()
        .map(|d| d.join("pythonw.exe"))
        .unwrap_or_default();
    let mut c = if pythonw.is_file() {
        let mut c = Command::new(&pythonw);
        c.args(["-m", "serve.server", "--engine-bin"]);
        c.arg(&paths.exe);
        c.arg("--config");
        c.arg(&paths.config);
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        c
    } else {
        let mut c = Command::new(&paths.exe);
        c.args(["serve", "--config"]);
        c.arg(&paths.config);
        c.arg("--python");
        c.arg(&paths.venv_py);
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        c
    };
    c.current_dir(&paths.base);
    c.env("HF_HOME", cache.join("huggingface"));
    c.env("HF_HUB_CACHE", cache.join("huggingface").join("hub"));
    c.env("HF_XET_CACHE", cache.join("huggingface").join("xet"));
    c.env("BASALT_CACHE_DIR", cache.join("basalt"));
    c.env("TEMP", paths.base.join("tmp"));
    c.env("TMP", paths.base.join("tmp"));
    let new_path = format!(
        "{};{}",
        paths.base.join("bin").display(),
        env::var("PATH").unwrap_or_default()
    );
    c.env("PATH", new_path);
    c.env("PYTHONUNBUFFERED", "1");
    c.env("PYTHONIOENCODING", "utf-8");
    c.stdin(Stdio::null());
    c.stdout(Stdio::from(file.try_clone().map_err(|e| e.to_string())?));
    c.stderr(Stdio::from(file));
    match c.spawn() {
        Ok(_) => Ok(log_path),
        Err(e) => Err(format!("시작 실패: {e}")),
    }
}

pub fn stop_server() {
    // basalt.exe뿐 아니라 basalt-vision.exe 등 basalt* 전부와 serve.server 파이썬을
    // 자식 트리째 제거하고, 남은 개수가 0이 될 때까지 반복 (cmd 창 유령 방지).
    for attempt in 0..10 {
        let _ = run_hidden("taskkill", &["/F", "/IM", "basalt.exe", "/T"]);
        let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", KILL_PY]);
        let left = run_hidden("powershell.exe", &["-NoProfile", "-Command", KILL_LEFT]);
        let n: i32 = left
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0))
            .unwrap_or(0);
        if n <= 0 || attempt == 9 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
}

pub fn open_in_explorer(dir: &Path) {
    let mut c = Command::new("explorer.exe");
    c.arg(dir.as_os_str());
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.spawn();
}

// ---------------- 의존성 ----------------
pub fn norm_pkg(n: &str) -> String {
    n.trim().to_lowercase().replace('_', "-")
}

pub fn parse_requirements(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}", e))?;
    let mut out = vec![];
    for ln in text.lines() {
        let mut t = ln.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((a, _)) = t.split_once('#') {
            t = a.trim();
        }
        let mut done = false;
        for sep in ["===", "==", ">=", "<=", "~=", ">", "<"] {
            if let Some(i) = t.find(sep) {
                out.push((
                    norm_pkg(&t[..i]),
                    t[i + sep.len()..].trim().to_string(),
                ));
                done = true;
                break;
            }
        }
        if !done {
            out.push((norm_pkg(t), String::new()));
        }
    }
    Ok(out)
}

const VER_SCRIPT: &str = "import importlib.metadata as m, json, sys\nout={}\nfor n in sys.argv[1:]:\n    try: out[n]=m.version(n)\n    except Exception: pass\nprint(json.dumps(out))";

pub fn installed_versions(venv_py: &Path, names: &[String]) -> HashMap<String, String> {
    let mut args: Vec<OsString> = vec![OsString::from("-c"), OsString::from(VER_SCRIPT)];
    for n in names {
        args.push(OsString::from(n));
    }
    let o = match run_hidden(&venv_py.to_string_lossy(), args) {
        Ok(o) => o,
        Err(_) => return HashMap::new(),
    };
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let last = text.lines().rev().find(|l| l.trim_start().starts_with('{'));
    match last.and_then(|l| serde_json::from_str::<Value>(l.trim()).ok()) {
        Some(v) => v
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, val)| {
                        (
                            k.clone(),
                            val.as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        None => HashMap::new(),
    }
}

pub fn req_file_of(form_req: &str, paths: &Paths) -> PathBuf {
    let v = form_req.trim();
    if v.is_empty() {
        return paths.base.join("requirements.txt");
    }
    let p = Path::new(v);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        paths.base.join(p)
    }
}

pub struct DepScan {
    pub summary: String,
    pub lines: Vec<String>,
}

pub fn scan_deps(reqf: &Path, venv_py: &Path) -> DepScan {
    let reqs = match parse_requirements(reqf) {
        Ok(r) => r,
        Err(e) => {
            return DepScan {
                summary: format!("요구 목록을 읽을 수 없어요: {e}"),
                lines: vec![],
            }
        }
    };
    if reqs.is_empty() {
        return DepScan {
        summary: format!("요구 목록이 비어 있어요: {}", reqf.display()),
        lines: vec![],
    };
    }
    let mut names: Vec<String> = reqs.iter().map(|(n, _)| norm_pkg(n)).collect();
    names.sort();
    names.dedup();
    let inst = installed_versions(venv_py, &names);
    if inst.is_empty() {
        return DepScan {
        summary: format!("venv 패키지 조회 실패: {}", venv_py.display()),
        lines: vec![],
    };
    }
    let mut ok = 0usize;
    let mut bad: Vec<String> = vec![];
    let mut missing: Vec<String> = vec![];
    for (name, want) in &reqs {
        let got = inst.get(&norm_pkg(name));
        match got {
            None => missing.push(name.clone()),
            Some(g) if !want.is_empty() && g != want => {
                bad.push(format!("{name} {g}\u{2260}{want}"))
            }
            Some(_) => ok += 1,
        }
    }
    let mut lines: Vec<String> = vec![];
                let mut pairs: Vec<(&String, &String)> = reqs.iter().map(|(n, w)| (n, w)).collect();
    pairs.sort_by(|a, b| norm_pkg(a.0).cmp(&norm_pkg(b.0)));
    pairs.dedup_by_key(|(n, _)| norm_pkg(n));
    for (name, want) in pairs {
        match inst.get(&norm_pkg(name)) {
            None => lines.push(format!("\u{2718} {name} 미설치")),
            Some(g) if !want.is_empty() && g != want => {
                lines.push(format!("\u{26a0} {name} 설치 {g} \u{2260} 요구 {want}"))
            }
            Some(g) if !want.is_empty() => {
                lines.push(format!("\u{2714} {name} {g} (=요구 {want})"))
            }
            Some(g) => lines.push(format!("\u{2714} {name} {g}")),
        }
    }
    DepScan {
        summary: format!(
            "{}  |  venv: {}\n정상 {}/{}{}{}",
            reqf.display(),
            venv_py.display(),
            ok,
            reqs.len(),
            if bad.is_empty() {
                String::new()
            } else {
                format!("   버전불일치: {}", bad.join(", "))
            },
            if missing.is_empty() {
                "  \u{2714} 전부 설치됨".to_string()
            } else {
                format!("   미설치: {}", missing.join(", "))
            }
        ),
        lines,
    }
}

pub fn install_deps(reqf: &Path, paths: &Paths) -> Vec<String> {
    let mut msgs = vec![];
    if !reqf.is_file() {
        msgs.push(format!("[GUI] 요구 목록 없음: {}", reqf.display()));
        return msgs;
    }
    msgs.push(format!(
        "[GUI] 의존성 설치 시작 — pip install -r {} …",
        reqf.display()
    ));
    let args: Vec<&OsStr> = vec![
        OsStr::new("-m"),
        OsStr::new("pip"),
        OsStr::new("install"),
        OsStr::new("-r"),
        reqf.as_os_str(),
    ];
    match run_hidden(&paths.venv_py.to_string_lossy(), args) {
        Ok(o) => {
            let mut joined = String::from_utf8_lossy(&o.stdout).into_owned();
            joined.push('\n');
            joined.push_str(&String::from_utf8_lossy(&o.stderr));
            let tail: Vec<&str> = joined.trim().lines().rev().take(3).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            if !tail.is_empty() {
                msgs.push("[GUI] pip: ".to_string() + &tail.join(" | "));
            }
            let code = o.status.code().unwrap_or(-1);
            msgs.push(format!("[GUI] 의존성 설치 종료 (exit {code})"));
        }
        Err(e) => msgs.push(format!("[GUI] 설치 실패: {e}")),
    }
    msgs
}

// ---------------- v1.1: Hermes 실행 ----------------
/// D:\Hermes\bin\hermes.exe (또는 후보 경로)를 사용자용 콘솔 창에서 기동.
/// cmd /K 로 창을 남겨 대화가 가능하게 한다. 실패 시 한국어 에러 문자열.
/// hermes.exe가 있는 폴더인지 (루트 또는 루트\bin 모두 허용).
pub fn is_hermes_dir(p: &Path) -> bool {
    p.join("hermes.exe").is_file() || p.join("bin").join("hermes.exe").is_file()
}

/// Hermes 경로 미지정 시 자동 탐색 후보 — 이 PC 전용 하드코딩 없이
/// 환경변수/Basalt 경로 인접/PATH/일반 드라이브 순으로 훑는다.
fn hermes_auto_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    {
        let mut push = |v: PathBuf| {
            if !out.contains(&v) {
                out.push(v);
            }
        };
        let envp = |k: &str| std::env::var_os(k).map(PathBuf::from);
        if let Some(h) = envp("HERMES_HOME") {
            push(h.join("bin").join("hermes.exe"));
            push(h.join("hermes.exe"));
        }
        let home = envp("USERPROFILE");
        if let Some(h) = home.as_ref() {
            push(h.join("AppData")
                .join("Local")
                .join("hermes")
                .join("bin")
                .join("hermes.exe"));
            push(h.join("hermes-agent").join(".hermes").join("bin").join("hermes.exe"));
            push(h.join(".hermes").join("bin").join("hermes.exe"));
        }
        if let Some(path) = envp("PATH") {
            for d in std::env::split_paths(&path) {
                push(d.join("hermes.exe"));
            }
        }
        for drv in ["C:", "D:", "E:"] {
            for sub in ["Hermes", "hermes", "Hermes\\bin", "hermes\\bin"] {
                let base = PathBuf::from(format!("{}\\{}", drv, sub));
                push(base.join("hermes.exe"));
                push(base.join("bin").join("hermes.exe"));
            }
        }
    }
    out
}

/// 'Hermes 실행' 버튼 — v1.2: 사용자가 지정한 폴더 우선, 비우면 자동 탐색.
/// 성공 시 실제 실행한 파일 경로를 돌려 로그에 표시한다.
pub fn launch_hermes_proc(preferred: &str) -> Result<String, String> {
    let mut prefs: Vec<PathBuf> = Vec::new();
    let t = preferred.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    if !t.is_empty() {
        let pd = PathBuf::from(t);
        prefs.push(pd.join("hermes.exe"));
        prefs.push(pd.join("bin").join("hermes.exe"));
        if pd
            .file_name()
            .map(|n| n.to_string_lossy().eq_ignore_ascii_case("hermes.exe"))
            .unwrap_or(false)
        {
            prefs.push(pd.clone());
        }
    }
    let mut errs: Vec<String> = Vec::new();
    for exe in prefs.iter().chain(hermes_auto_candidates().iter()) {
        if !exe.is_file() {
            continue;
        }
        let mut c = std::process::Command::new("cmd.exe");
        c.args(["/K", &format!("\"{}\"", exe.display())]);
        if let Some(dir) = exe.parent().and_then(|p| p.parent()) {
            c.current_dir(dir);
        }
        // 콘솔 창이 보여야 하는 기동이므로 CREATE_NO_WINDOW를 쓰지 않는다.
        match c.spawn() {
            Ok(_) => return Ok(exe.display().to_string()),
            Err(e) => errs.push(format!("{}: {e}", exe.display())),
        }
    }
    if errs.is_empty() {
        Err("Hermes 실행 파일(hermes.exe)을 찾을 수 없어요.\n\nBasalt 경로 아래 Hermes 경로에서 '폴더…'로 지정해주세요.\n(비워 두면 자동 탐색을 사용해요)".to_string())
    } else {
        Err(format!("Hermes 실행 실패:\n{}", errs.join("\n")))
    }
}