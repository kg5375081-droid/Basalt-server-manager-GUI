// Basalt 서버 로직: 경로/설정/시작/중지/상태/의존성 (Tkinter판 basalt_gui.py 이식)
use crate::win;
use serde_json::{json, Value};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const DETACHED_PROCESS: u32 = 0x0000_0008;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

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
    // 메모장/PowerShell이 붙인 UTF-8 BOM을 제거하지 않으면 serde_json 파싱이 실패한다 (v1.3.1)
    fs::read_to_string(settings_path())
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').to_string())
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
    if s.get(key).and_then(Value::as_str) == Some(val) {
        return;
    }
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
    let ip: Ipv4Addr = match host.trim() {
        "localhost" | "0.0.0.0" => Ipv4Addr::LOCALHOST,
        other => other.parse().ok()?,
    };
    let addr = SocketAddr::new(IpAddr::V4(ip), port);
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(1500)))
        .ok()?;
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
    d["uptime_secs"] = d
        .get("uptime_s")
        .cloned()
        .or_else(|| {
            win::listener_pid(port)
                .and_then(win::proc_age_secs)
                .map(|v| json!(v))
        })
        .unwrap_or(Value::Null);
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
    let empty = json!({"version":2, "models":[], "engine":{}, "server":{}});
    match fs::read_to_string(&paths.config) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (empty, None),
        Err(e) => (empty, Some(format!("설정 읽기 실패: {e}"))),
        Ok(t) => match crate::cfgjson::parse_json(&t) {
            Ok(v) if valid_config_shape(&v) => (v, None),
            Ok(_) => (
                empty,
                Some("지원하지 않는 설정 구조입니다. v2 설정을 확인하세요.".into()),
            ),
            Err(e) => (empty, Some(format!("설정 해석 실패: {e}"))),
        },
    }
}

/// v2 설정 구조 수용 기준 (rc2 P3카드). `load_config`의 손상 판정, `restore_backup`의
/// 백업 검증, 복구 지점(`bench::load_recovery_checked`) 검증이 같은 기준을 쓴다 —
/// 기준이 하나여야 "정상 기록으로 인정된 설정"이 복원 직전에 파손으로 뒤집히는
/// 틈이 생기지 않는다. (version은 2이거나 생략, engine/server는 있으면 객체,
/// 모든 models[].model은 비공백 문자열 — 배열 자체가 없으면 거부.)
pub fn valid_config_shape(v: &Value) -> bool {
    v.get("version").is_none_or(|n| n == 2)
        && ["engine", "server"]
            .iter()
            .all(|k| v.get(*k).is_none_or(Value::is_object))
        && v.get("models").and_then(Value::as_array).is_some_and(|a| {
            a.iter()
                .all(|m| m["model"].as_str().is_some_and(|p| !p.trim().is_empty()))
        })
}

// 설정 순서와 외부 모델 경로를 유지하고, 추가 파일만 뒤에 붙인다.
pub fn build_rows(paths: &Paths, cfg: &Value) -> Vec<ModelRow> {
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |path: String, entry: Option<Value>| {
        let full = paths.base.join(&path);
        let key = full
            .canonicalize()
            .unwrap_or_else(|_| full.clone())
            .to_string_lossy()
            .to_lowercase();
        if !seen.insert(key) && entry.is_none() {
            return;
        }
        let alias = entry
            .as_ref()
            .and_then(|e| e["alias"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                full.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let temp = entry
            .as_ref()
            .and_then(|e| e.get("temperature"))
            .map(|t| t.to_string().trim_matches('"').to_owned())
            .unwrap_or_default();
        let size = full.metadata().map(|m| m.len() as f64 / 1e9).unwrap_or(0.);
        rows.push(ModelRow {
            path,
            alias,
            enabled: entry.is_some(),
            entry,
            size,
            temp,
        });
    };
    if let Some(entries) = cfg["models"].as_array() {
        for e in entries {
            if let Some(p) = e["model"].as_str() {
                add(p.to_owned(), Some(e.clone()));
            }
        }
    }
    let mut files: Vec<_> = fs::read_dir(&paths.models_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.path().is_file()
                && e.path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("basalt"))
        })
        .map(|e| format!("models/{}", e.file_name().to_string_lossy()))
        .collect();
    files.sort();
    for file in files {
        add(file, None);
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
}

pub fn temperature(text: &str) -> Result<Option<f64>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.)
        .map(Some)
        .ok_or_else(|| "온도는 0 이상의 숫자로 입력하세요.".into())
}

pub fn edited_config(cfg: &Value, rows: &[ModelRow], form: &Form) -> Result<Value, String> {
    let mut cfg = cfg.clone();
    let mut aliases = std::collections::HashSet::new();
    let mut models = vec![];
    for row in rows.iter().filter(|r| r.enabled) {
        let alias = row.alias.trim();
        if alias.is_empty() || !aliases.insert(alias) {
            return Err("모델 별칭은 비어 있거나 중복될 수 없습니다.".into());
        }
        let mut entry = row
            .entry
            .clone()
            .unwrap_or_else(|| json!({"gpu":"0","kv":"int8"}));
        entry["model"] = json!(row.path);
        let default_alias = Path::new(&row.path)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        if entry.get("alias").is_some() || row.entry.is_none() || alias != default_alias {
            entry["alias"] = json!(alias);
        }
        match temperature(&row.temp)? {
            Some(t) if entry["temperature"].as_f64() != Some(t) => entry["temperature"] = json!(t),
            None => {
                entry.as_object_mut().unwrap().remove("temperature");
            }
            _ => {}
        }
        models.push(entry);
    }
    if models.is_empty() {
        return Err("모델을 하나 이상 선택하세요.".into());
    }
    cfg["models"] = json!(models);
    let port = form
        .port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or("포트는 1~65535 사이의 정수여야 합니다.")?;
    let host = match form.host.trim() {
        "" => "127.0.0.1",
        other => other,
    };
    if host != "localhost" && host.parse::<Ipv4Addr>().is_err() {
        return Err("호스트에 IPv4 주소 또는 localhost를 입력하세요.".into());
    }
    if host != "127.0.0.1" || cfg["server"].get("host").is_some() {
        cfg["server"]["host"] = json!(host);
    }
    if port != 8080 || cfg["server"].get("port").is_some() {
        cfg["server"]["port"] = json!(port);
    }
    for (key, text, min) in [
        ("max-context", &form.ctx, 1),
        ("vram-reserve-mib", &form.vram, 0),
    ] {
        if text.trim().is_empty() {
            if let Some(o) = cfg.get_mut("engine").and_then(Value::as_object_mut) {
                o.remove(key);
            }
        } else {
            let n = text
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n >= min)
                .ok_or_else(|| format!("{key} 값은 {min} 이상의 정수여야 합니다."))?;
            cfg["engine"][key] = json!(n);
        }
    }
    Ok(cfg)
}

// 읽기 오류나 외부 변경이 있으면 원본을 건드리지 않는다.
pub fn save_config(paths: &Paths, original: &Value, updated: &Value) -> Result<bool, String> {
    let (disk, err) = load_config(paths);
    if let Some(e) = err {
        return Err(e);
    }
    if disk != *original {
        return Err("다른 곳에서 설정이 바뀌었습니다. GUI를 다시 열어 확인하세요.".into());
    }
    if disk == *updated {
        return Ok(false);
    }
    let text = serde_json::to_string_pretty(updated).map_err(|e| e.to_string())? + "\n";
    if paths.config.exists() {
        let backup = paths.base.join(format!(
            "basalt_config.json.bak-gui-{}-{}",
            stamp(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::copy(&paths.config, backup).map_err(|e| format!("백업 실패: {e}"))?;
    }
    let tmp = paths
        .base
        .join(format!(".basalt_config.{}.tmp", std::process::id()));
    let mut f = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = f.write_all(text.as_bytes()).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp, &paths.config)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("설정 저장 실패: {e}"));
    }
    Ok(true)
}

/// 디스크의 설정 파일이 "파손" 상태인지 (실존하는데 JSON으로 파싱 안 됨).
/// 없는 파일/읽기 실패는 파손으로 보지 않는다 (권한 문제 등은 다른 경로가 보고한다).
pub fn is_corrupted(paths: &Paths) -> bool {
    // v1.3.0 P0-b: 엔진은 문자열 밖 `//` 주석을 읽는다. 불러오기·파손 판정·복원은
    // 같은 파서(cfgjson)를 써야 주석 있는 정상 파일이 파손으로 오분류되지 않는다.
    match fs::read_to_string(&paths.config) {
        Ok(t) => crate::cfgjson::parse_json(&t).is_err(),
        Err(_) => false,
    }
}

/// 파손된 설정 파일의 긴급 복귀: 망가진 파일을 `basalt_config.json.broken-<stamp>`로
/// 남긴 뒤(삭제 없음) 주어진 내용을 원자적으로 쓴다. save_config와 달리 원본 비교를
/// 요구하지 않는다 — 파손 상태에서는 load_config가 실패해 save_config가 원천적으로
/// 거절되기 때문이다. 사용자 확인 모달을 거친 뒤에만 호출한다.
/// 남긴 파일명을 돌려준다 (파일이 없었으면 빈 문자열).
pub fn recover_corrupted(paths: &Paths, content: &Value) -> Result<String, String> {
    if !is_corrupted(paths) {
        return Err(
            "설정 파일이 파손된 상태가 아니에요 — 긴급 복구는 읽을 수 없는 파일에만 씁니다.".into(),
        );
    }
    let text = serde_json::to_string_pretty(content).map_err(|e| e.to_string())? + "\n";
    let mut kept = String::new();
    if paths.config.exists() {
        kept = format!("basalt_config.json.broken-{}", stamp());
        fs::copy(&paths.config, paths.base.join(&kept))
            .map_err(|e| format!("파손 파일 보존 실패: {e}"))?;
    }
    let tmp = paths
        .base
        .join(format!(".basalt_config.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("복구 내용 쓰기 실패: {e}"))?;
    }
    fs::rename(&tmp, &paths.config).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("복구 실패: {e}")
    })?;
    Ok(kept)
}

// ---------------- 시작/중지 ----------------
/// 설치 상태가 결정한 서버 시작 명령. 파일 읽기만 하는 함수로 분리해
/// 인수 조합을 단위 테스트로 고정한다 (v1.2.1b).
/// - pythonw.exe 실재 → pythonw로 serve.server 런처 기동 (기존 그대로).
/// - pythonw 없음, venv python.exe 실재 → basalt.exe serve --config … --python <venv_py> (기존 그대로).
/// - 둘 다 없음 → --python을 통째로 생략. 실재하지 않는 경로를 넘기면 라운처가
///   "cannot run …: No such file or directory"로 죽는다(v1.2.1a까지의 P0 결함).
///   생략하면 라운처가 PATH 등에서 Python을 스스로 발견한다.
pub struct ServeLaunch {
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    pub creation_flags: u32,
}

pub fn serve_launch(paths: &Paths) -> ServeLaunch {
    let pythonw = paths
        .venv_py
        .parent()
        .map(|d| d.join("pythonw.exe"))
        .unwrap_or_default();
    if pythonw.is_file() {
        return ServeLaunch {
            exe: pythonw,
            args: vec![
                "-m".into(),
                "serve.server".into(),
                "--engine-bin".into(),
                paths.exe.as_os_str().to_os_string(),
                "--config".into(),
                paths.config.as_os_str().to_os_string(),
            ],
            creation_flags: DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        };
    }
    let mut args: Vec<OsString> = vec![
        "serve".into(),
        "--config".into(),
        paths.config.as_os_str().to_os_string(),
    ];
    // venv python은 실재 파일일 때만 --python으로 넘긴다. 없으면 생략 → 엔진 기본 발견.
    if paths.venv_py.is_file() {
        args.push("--python".into());
        args.push(paths.venv_py.as_os_str().to_os_string());
    }
    ServeLaunch {
        exe: paths.exe.clone(),
        args,
        creation_flags: DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
    }
}

/// 서버 시작. 로그 경로와 초기 기동을 확인할 프로세스 핸들
pub fn start_server(paths: &Paths) -> Result<(PathBuf, std::process::Child), String> {
    if !paths.exe.is_file() {
        return Err(format!(
            "Basalt 설치를 확인할 수 없어요:\n{}",
            paths.base.display()
        ));
    }
    fs::create_dir_all(&paths.logs_dir).map_err(|e| e.to_string())?;
    let log_path = paths.logs_dir.join(format!("gui-{}.stdout.log", stamp()));
    let file = fs::File::create(&log_path).map_err(|e| format!("로그 생성 실패: {e}"))?;
    let cache = paths.base.join("cache");
    let plan = serve_launch(paths);
    let mut c = Command::new(&plan.exe);
    c.args(&plan.args);
    c.creation_flags(plan.creation_flags);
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
        Ok(child) => Ok((log_path, child)),
        Err(e) => Err(format!("시작 실패: {e}")),
    }
}

// 응답한 로컬 포트와 설정 파일이 모두 일치하는 서버만 대상으로 한다.
pub fn stop_server(paths: &Paths, host: &str, port: u16) -> Result<(), String> {
    let pid = win::listener_pid(port).ok_or("해당 포트에서 서버를 찾지 못했습니다.")?;
    if poll_status(host, port).is_none() {
        return Err("Basalt 응답을 확인할 수 없어 중지를 취소했습니다.".into());
    }
    let check = r#"$p=Get-CimInstance Win32_Process -Filter "ProcessId=$env:BASALT_GUI_PID"
    if ($null -eq $p -or $p.Name -notin 'python.exe','pythonw.exe','basalt.exe') {exit 1}
    $line=$p.CommandLine.Replace('/','\')
    $cfg=[regex]::Escape($env:BASALT_GUI_CONFIG.Replace('/','\'))
    if ($line -notmatch '(?:^|\s)(?:serve\.server|serve)(?:\s|$)' -or $line -notmatch ('(?:^|\s)--config(?:\s+|=)"?'+$cfg+'"?(?:\s|$)')) {exit 1}
    exit 0"#;
    let ok = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", check])
        .env("BASALT_GUI_PID", pid.to_string())
        .env("BASALT_GUI_CONFIG", &paths.config)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok || win::listener_pid(port) != Some(pid) {
        return Err("이 설치 경로의 서버인지 확인되지 않아 중지를 취소했습니다.".into());
    }
    let result = run_hidden("taskkill.exe", ["/PID", &pid.to_string(), "/T", "/F"])
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err("서버 중지에 실패했습니다.".into());
    }
    for _ in 0..30 {
        if win::listener_pid(port).is_none() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("서버 포트가 아직 사용 중입니다.".into())
}

/// GUI가 방금 기동한 자식 트리를 강제 정리(재검수 t_077b570a P0).
/// 포트 대기 소진으로 기동 실패를 확정했을 때, 뒤늦게 포트를 열 좀비
/// 서버가 다음 시도를 방해하지 않게 막는다. stop_server와 달리 신원
/// 확인 없이 죽이지만, 대상은 반드시 이 GUI가 spawn한 pid(직계 자식)로
/// 한정한다 — 남의 서버에는 절대 쓰지 말 것.
pub fn kill_tree(pid: u32) -> Result<(), String> {
    let out = run_hidden("taskkill.exe", ["/PID", &pid.to_string(), "/T", "/F"])
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn open_in_explorer(dir: &Path) {
    let mut c = Command::new("explorer.exe");
    c.arg(dir.as_os_str());
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.spawn();
}

// ---------------- 의존성 ----------------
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

// pip과 같은 버전 비교 규칙을 적용한다. 검사만 하며 설치하거나 네트워크에 접근하지 않는다.
const CHECK_REQUIREMENTS: &str = r#"
import importlib.metadata as packages
import json, pathlib, sys
try:
    from packaging.requirements import Requirement
except ImportError:
    from pip._vendor.packaging.requirements import Requirement

lines = []
ok = 0
for line in pathlib.Path(sys.argv[1]).read_text(encoding="utf-8-sig").splitlines():
    text = line.partition('#')[0].strip()
    if not text:
        continue
    try:
        req = Requirement(text)
        if req.marker and not req.marker.evaluate():
            continue
        if req.url:
            raise ValueError()
        version = packages.version(req.name)
        if req.specifier and version not in req.specifier:
            lines.append(f"⚠ {req.name} {version} (required {req.specifier})")
        else:
            ok += 1
            lines.append(f"✔ {req.name} {version}")
    except packages.PackageNotFoundError:
        lines.append(f"✘ {req.name} missing")
    except ValueError:
        lines.append(f"⚠ {text} (unsupported)")
print(json.dumps([ok,lines]))
"#;

/// 패키지 검사에 쓸 Python 후보 순서: venv python.exe → PATH 각 폴더의 python.exe.
/// 실재 여부는 확인하지 않고 나열만 한다(순수 함수). 빈 PATH 항목은
/// 현재 작업 폴더 기준 상대경로 python.exe가 되어 잘못 잡힐 수 있어 넘긴다.
pub fn python_candidates(venv_py: &Path, path_var: &str) -> Vec<PathBuf> {
    let mut out = vec![venv_py.to_path_buf()];
    for dir in env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        out.push(dir.join("python.exe"));
    }
    out
}

/// 패키지 검사용 Python 해석: venv 우선, PATH 차선 (v1.2.1b 폴백).
/// 둘 다 없으면 시도한 경로를 적은 메시지를 되돌린다.
pub fn scan_python_or_message(venv_py: &Path, path_var: &str) -> Result<PathBuf, String> {
    let cands = python_candidates(venv_py, path_var);
    if let Some(hit) = cands.iter().find(|p| p.is_file()) {
        return Ok(hit.clone());
    }
    Err(format!(
        "실행할 Python을 찾지 못했습니다 — 시도한 경로: {} · PATH의 {}개 폴더에서 python.exe 확인",
        venv_py.display(),
        cands.len() - 1
    ))
}

pub fn scan_deps(reqf: &Path, venv_py: &Path) -> DepScan {
    let failure = |summary: String| DepScan {
        summary,
        lines: vec![],
    };
    if !reqf.is_file() {
        return failure("패키지 목록 파일을 찾지 못했습니다.".into());
    }
    let path_var = env::var("PATH").unwrap_or_default();
    let py = match scan_python_or_message(venv_py, &path_var) {
        Ok(py) => py,
        Err(msg) => return failure(msg),
    };
    let used_path_fallback = py != venv_py;
    let Ok(out) = Command::new(&py)
        .args(["-B", "-c", CHECK_REQUIREMENTS])
        .arg(reqf)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return failure(format!("Python을 실행할 수 없습니다: {}", py.display()));
    };
    let Ok((ok, mut lines)) = serde_json::from_slice::<(usize, Vec<String>)>(&out.stdout) else {
        return failure("패키지 검사 실패 · 파일 형식과 실행한 Python의 pip를 확인하세요.".into());
    };
    for line in &mut lines {
        *line = line
            .replace(" missing", " 미설치")
            .replace("required ", "필요 ")
            .replace("unsupported", "확인 불가");
    }
    let mut summary = if lines.is_empty() {
        "검사할 패키지가 없습니다.".to_string()
    } else {
        format!("정상 {ok} / {}개", lines.len())
    };
    // 폴백으로 venv 밖의 Python을 썼다면 어느 것으로 실행했는지 메시지에 명시한다.
    if used_path_fallback {
        summary.push_str(&format!(" · venv 대신 PATH의 Python ({}) 사용", py.display()));
    }
    DepScan { summary, lines }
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
            push(
                h.join("AppData")
                    .join("Local")
                    .join("hermes")
                    .join("bin")
                    .join("hermes.exe"),
            );
            push(
                h.join("hermes-agent")
                    .join(".hermes")
                    .join("bin")
                    .join("hermes.exe"),
            );
            push(h.join(".hermes").join("bin").join("hermes.exe"));
        }
        if let Some(path) = envp("PATH") {
            for d in std::env::split_paths(&path) {
                push(d.join("hermes.exe"));
            }
        }
        for drv in win::mounted_drives() {
            let base = PathBuf::from(format!("{drv}:\\Hermes"));
            push(base.join("hermes.exe"));
            push(base.join("bin").join("hermes.exe"));
        }
    }
    out
}

/// 'Hermes 실행' 버튼 — v1.2: 사용자가 지정한 폴더 우선, 비우면 자동 탐색.
/// 성공 시 실제 실행한 파일 경로를 돌려 로그에 표시한다.
pub fn launch_hermes_proc(preferred: &str) -> Result<String, String> {
    let t = preferred.trim().trim_matches('"');
    let prefs = if t.is_empty() {
        hermes_auto_candidates()
    } else {
        let p = Path::new(t);
        vec![p.join("hermes.exe"), p.join("bin").join("hermes.exe")]
    };
    let mut errs: Vec<String> = Vec::new();
    for exe in &prefs {
        if !exe.is_file() {
            continue;
        }
        let mut c = Command::new(exe);
        c.creation_flags(0x00000010); // CREATE_NEW_CONSOLE
        if let Some(dir) = exe.parent() {
            let cwd = if dir.ends_with("bin") {
                dir.parent().unwrap_or(dir)
            } else {
                dir
            };
            c.current_dir(cwd);
        }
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

// ============ v1.2: 개인 프리셋/내보내기 전용 앱 데이터 폴더 ============
/// 실설정(settings.json)과 분리된 별도 파일만 이 폴더에 쓴다.
pub fn personal_dir() -> PathBuf {
    settings_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

// ============ v1.2 백업 복원 (사용자 선택) ============

/// 백업 목록 — basalt_config.json.bak-gui-* 를 최신순으로.
pub fn list_backups(paths: &Paths) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(&paths.base) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("basalt_config.json.bak-gui-"))
        })
        .collect();
    v.sort();
    v.reverse();
    v
}

/// 고른 백업으로 복원. 규칙: (1) 디스크가 화면의 현재 설정과 다르면 거부(외부 변경 가드),
/// (2) 복원 전에 지금 설정도 백업으로 남김, (3) tmp→rename 원자적 교체, (4) 백업 내용도 v2 구조 검증.
pub fn restore_backup(paths: &Paths, current: &Value, backup: &Path) -> Result<(), String> {
    let (disk, err) = load_config(paths);
    if let Some(e) = err {
        return Err(e);
    }
    if disk != *current {
        return Err("다른 곳에서 설정이 바뀌었습니다. '새로고침' 후 다시 시도해주세요.".into());
    }
    let text = fs::read_to_string(backup).map_err(|e| format!("백업 읽기 실패: {e}"))?;
    let parsed: Value = crate::cfgjson::parse_json(&text)
        .map_err(|e| format!("백업이 손상되었습니다: {e}"))?;
    // rc2 P3카드: 인라인 복제였던 구조 검증을 load_config와 같은 공용 기준으로 교체 —
    // 백업이 "현재 설정으로 저장 가능한 형태"인지 보는 기준이 저장 경로와 어긋나면
    // (예: version 생략 백업을 이쪽만 거부하던 틈) 복원 가능 여부가 화면과 달라진다.
    if !valid_config_shape(&parsed) {
        return Err("백업이 지원하는 설정 구조(v2)가 아니에요.".into());
    }
    if paths.config.exists() {
        let bak = paths.base.join(format!(
            "basalt_config.json.bak-gui-{}-pre-restore",
            stamp()
        ));
        let _ = fs::copy(&paths.config, &bak);
    }
    let tmp = paths
        .base
        .join(format!(".basalt_config.{}.tmp", std::process::id()));
    // v1.3.0 P0-b: 원본 텍스트를 그대로 복원한다(재직렬화 금지) — 백업에 있던
    // 주석과 키 순서가 그대로 살아남아야 엔진이 본래 파일을 다시 읽는다.
    fs::write(&tmp, text.trim_start_matches('\u{feff}').as_bytes())
        .map_err(|e| e.to_string())?;
    fs::rename(&tmp, &paths.config).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("복원 실패: {e}")
    })?;
    Ok(())
}
