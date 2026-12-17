// ================== v1.2 프리셋: 카탈로그·비교·적용·개인 프리셋 ==================
// 순수 로직만 담는다. 파일 쓰기는 개인 프리셋/가져오기-내보내기 전용이며,
// 실설정(basalt_config.json)에는 절대 쓰지 않는다(저장은 basalt::save_config만 사용).
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 설치 경로에 의존하지 않는 내장 카탈로그 (빌드 시 개발 폴더 presets/catalog.json 구워짐).
pub const CATALOG_JSON: &str = include_str!("../presets/catalog.json");

/// 출처 표기. 내장 '현재 설정'은 작성 당시 스냅샷이며 실제 PC 설정과 다를 수 있다.
pub const KIND_NOW: &str = "현재 설정";
pub const KIND_DOC: &str = "문서 예시";
pub const KIND_DESIGN: &str = "설계안";
pub const KIND_PERSONAL: &str = "개인";

#[derive(Clone, Debug)]
pub struct Preset {
    pub code: String,
    pub title: String, // 용도(use)
    pub model: String, // 모델 표시 이름
    pub family: String,
    pub pack: String, // 대상 .basalt 파일명 (정확한 팩)
    pub kind: String, // 출처
    pub note: String,
    pub guide: String,
    pub gpus: Vec<u64>, // 카드당 VRAM GiB
    pub ram: Option<u64>,
    pub mode: String, // single / peer / split
    pub img: bool,
    pub parallel: u64,
    pub kv: String,
    pub ctx: u64,
    pub config: Value, // Basalt v2 형태 {version, server, engine, models:[1]}
    pub personal: bool,
}

pub fn base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

#[test]
fn kv_compatibility() {
    for (kv, expected) in [(json!("int8"), "int8"), (json!({"default":"fp16","supported":["fp16"]}), "fp16"), (Value::Null, "")] {
        let mut entry = json!({"model":"models/test.basalt"});
        if !kv.is_null() { entry["kv"] = kv; }
        let p = capture_personal("test", &json!({}), &entry, "").unwrap();
        assert_eq!(p.kv, expected);
    }
}

#[test]
fn empty_kv_does_not_overwrite_existing_selection() {
    let previous = json!({"models":[{"model":"a.basalt","kv":"int8"}]});
    let mut draft = json!({"engine":{"kv":" "},"models":[{"model":"b.basalt","kv":""},{"model":"a.basalt","kv":""}]});
    let saved = clean_preset(json!({"kv":"", "config":draft}));
    assert!(saved.get("kv").is_none());
    assert!(saved["config"]["models"][1].get("kv").is_none());
    crate::basalt::normalize_config(&mut draft, &previous);
    assert_eq!(draft["models"][1]["kv"], "int8");
    assert!(draft["models"][0].get("kv").is_none());
    assert!(draft["engine"].get("kv").is_none());
}

fn preset_from_meta(p: &Value, personal: bool) -> Result<Preset, String> {
    let config = p
        .get("config")
        .filter(|c| c.is_object())
        .ok_or("config 객체가 없어요")?;
    let entry = config
        .get("models")
        .and_then(Value::as_array)
        .filter(|a| a.len() == 1)
        .and_then(|a| a.first())
        .ok_or("models는 항목 1개여야 해요")?;
    let model_path = entry
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
        .ok_or("models[0].model 경로가 비었어요")?;
    let gpus = p
        .get("gpu")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|g| g.as_u64()).collect())
        .unwrap_or_default();
    let engine = config.get("engine").cloned().unwrap_or(json!({}));
    Ok(Preset {
        code: s(p, "code"),
        title: {
            let t = s(p, "use");
            if t.is_empty() {
                s(p, "title")
            } else {
                t
            }
        }
        .or_empty("(이름 없음)"),
        model: s(p, "model"),
        family: s(p, "family"),
        pack: base_name(model_path).to_string(),
        kind: {
            let k = s(p, "kind");
            if personal && k.is_empty() {
                KIND_PERSONAL.to_string()
            } else {
                k
            }
        },
        note: s(p, "note"),
        guide: s(p, "guide"),
        gpus,
        ram: p.get("ram").and_then(Value::as_u64),
        mode: {
            let m = s(p, "mode");
            if m.is_empty() {
                "single".into()
            } else {
                m
            }
        },
        img: p.get("img").and_then(Value::as_bool).unwrap_or(false),
        parallel: p.get("parallel").and_then(Value::as_u64).unwrap_or(1),
        kv: [&p["kv"], &entry["kv"]].into_iter()
            .find_map(|v| v.get("default").unwrap_or(v).as_str().filter(|s| !s.trim().is_empty()))
            .unwrap_or_default().to_owned(),
        ctx: p
            .get("ctx")
            .and_then(Value::as_u64)
            .or_else(|| {
                engine
                    .get("max-context")
                    .and_then(Value::as_u64)
                    .map(|v| v / 1024)
            })
            .unwrap_or(0),
        config: config.clone(),
        personal,
    })
}

trait OrEmpty {
    fn or_empty(self, alt: &str) -> String;
}
impl OrEmpty for String {
    fn or_empty(self, alt: &str) -> String {
        if self.is_empty() {
            alt.to_string()
        } else {
            self
        }
    }
}

/// 카탈로그 텍스트 → 프리셋 목록. 손상 항목은 건너뛰고 경고로 남긴다(전체 로딩 유지).
/// 코드 중복은 접미사로 보정해 고유성을 보장한다.
pub fn parse_catalog(text: &str) -> (Vec<Preset>, Vec<String>) {
    let mut out = Vec::new();
    let mut warns = Vec::new();
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            warns.push(format!("카탈로그 해석 실패: {e}"));
            return (out, warns);
        }
    };
    let Some(arr) = v.get("presets").and_then(Value::as_array) else {
        warns.push("카탈로그에 presets 배열이 없어요.".into());
        return (out, warns);
    };
    let mut codes: HashSet<String> = HashSet::new();
    for (i, p) in arr.iter().enumerate() {
        match preset_from_meta(p, false) {
            Ok(mut pr) => {
                if pr.code.is_empty() {
                    pr.code = format!("auto-{i}");
                }
                if !codes.insert(pr.code.clone()) {
                    warns.push(format!("중복 프리셋 코드 '{code}' 보정", code = pr.code));
                    pr.code = format!("{}~{i}", pr.code);
                    codes.insert(pr.code.clone());
                }
                out.push(pr);
            }
            Err(e) => warns.push(format!("카탈로그 항목 {i} 건너뜀: {e}")),
        }
    }
    (out, warns)
}

// ---------------- 외부 JSON 검증 (데이터로만; 명령·비밀값 거부) ----------------
const FORBIDDEN_KEYS: &[&str] = &[
    "cmd",
    "command",
    "exec",
    "eval",
    "script",
    "shell",
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "api-key",
    "credential",
    "private",
    "env",
    "authorization",
];
const ALLOWED_CONFIG_KEYS: &[&str] = &["version", "server", "engine", "models"];

fn scan_value(v: &Value, depth: usize) -> Result<(), String> {
    if depth > 6 {
        return Err("중첩이 너무 깊어요(최대 6).".into());
    }
    match v {
        Value::Object(o) => {
            for (k, child) in o {
                let lk = k.to_lowercase();
                if FORBIDDEN_KEYS.iter().any(|f| lk.contains(f)) {
                    return Err(format!(
                        "실행 명령이나 비밀값으로 보이는 키 '{k}'는 금지합니다."
                    ));
                }
                scan_value(child, depth + 1)?;
            }
            Ok(())
        }
        Value::Array(a) => {
            for child in a {
                scan_value(child, depth + 1)?;
            }
            Ok(())
        }
        Value::String(t) if t.len() > 4096 => Err("문자열 값이 너무 길어요(최대 4KB).".into()),
        _ => Ok(()),
    }
}

/// 외부 JSON → 개인 프리셋. Basalt v2 설정 형태만 받고 미확인 키는 거부한다.
pub fn parse_external(v: &Value, fallback_name: &str) -> Result<Preset, String> {
    let (name, config) = if v.get("config").is_some() {
        (
            v.get("title")
                .or_else(|| v.get("use"))
                .and_then(Value::as_str)
                .unwrap_or(fallback_name)
                .to_string(),
            v.get("config").unwrap(),
        )
    } else {
        (fallback_name.to_string(), v)
    };
    if name.trim().is_empty() || name.trim().chars().count() > 60 {
        return Err("이름이 비었거나 너무 길어요(1~60자).".into());
    }
    scan_value(v, 0)?;
    let obj = config.as_object().ok_or("설정 객체가 아니에요.")?;
    for k in obj.keys() {
        if !ALLOWED_CONFIG_KEYS.contains(&k.as_str()) {
            return Err(format!("지원하지 않는 설정 키 '{k}'가 있어요."));
        }
    }
    if let Some(ver) = config.get("version") {
        if ver != &json!(2) {
            return Err("version은 2만 지원해요.".into());
        }
    }
    for k in ["engine", "server"] {
        if let Some(e) = config.get(k) {
            if !e.is_object() {
                return Err(format!("{k}는 객체여야 해요."));
            }
            for (kk, vv) in e.as_object().unwrap() {
                if !vv.is_string() && !vv.is_number() && !vv.is_boolean() {
                    return Err(format!("{k}.{kk}는 단순 값(문자·숫자·참/거짓)만 가능해요."));
                }
            }
        }
    }
    let mut meta = if v.get("config").is_some() {
        v.clone()
    } else {
        json!({"config":config})
    };
    meta["code"] = json!(format!("ext-{}", uuid_like(&name)));
    meta["use"] = json!(name.trim());
    meta["kind"] = json!(KIND_PERSONAL);
    preset_from_meta(&meta, true)
}

fn uuid_like(seed: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in seed.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

// ---------------- 변경 전후 비교 / 적용 계획 ----------------
#[derive(Clone, Debug)]
pub struct DiffLine {
    pub zone: &'static str, // "engine" | "model" | "server" | "확인"
    pub key: String,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Default)]
pub struct ApplyPlan {
    pub model: Vec<(String, Value)>,
    pub temperature: Option<String>,
    pub diff: Vec<DiffLine>,
    pub warnings: Vec<String>,
}

pub fn show_val(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "기본값".into(),
        other => other.to_string(),
    }
}

/// 프리셋 1개 + 현재 설정 + 대상 행 → 초안 계획. 파일 쓰기는 없다.
/// 규칙: server/version/다른 모델/경로/별칭은 건드리지 않고, 프리셋이 지정한 키만 바꾼다.
pub fn plan_apply(
    p: &Preset,
    cfg: &Value,
    target_path: &str,
    target_entry: Option<&Value>,
    target_enabled: bool,
    target_temp: &str,
) -> ApplyPlan {
    let mut plan = ApplyPlan::default();
    let pe = p.config.get("engine").cloned().unwrap_or(json!({}));
    let cur_engine = cfg.get("engine").cloned().unwrap_or(json!({}));
    // Preset defaults belong to the chosen row, never to the live global engine.
    let pen = &p.config["models"][0];
    let cur_entry = target_entry.cloned().unwrap_or(json!({}));
    let mut effective = pe.as_object().cloned().unwrap_or_default();
    if let Some(model) = pen.as_object() {
        effective.extend(model.clone());
    }
    let mut effective = Value::Object(effective);
    crate::basalt::normalize_kv(&mut effective, None);
    for (k, want) in effective.as_object().unwrap() {
        if matches!(k.as_str(), "model" | "alias" | "temperature") {
            continue;
        }
        let before = cur_entry.get(k).or_else(|| cur_engine.get(k));
        if before == Some(want) && cur_entry.get(k).is_some() {
            continue;
        }
        plan.model.push((k.clone(), want.clone()));
        plan.diff.push(DiffLine {
            zone: "model",
            key: k.clone(),
            old: if cur_entry.get(k).is_none() && before.is_some() {
                format!("공통값 {}", show_val(before.unwrap()))
            } else {
                before.map(show_val).unwrap_or_else(|| "미지정".into())
            },
            new: show_val(want),
        });
    }
    if let Some(t) = pen.get("temperature") {
        let want = show_val(t);
        if want != target_temp.trim() {
            plan.temperature = Some(want.clone());
            plan.diff.push(DiffLine {
                zone: "model",
                key: "temperature".into(),
                old: if target_temp.is_empty() {
                    "기본값".into()
                } else {
                    target_temp.into()
                },
                new: want,
            });
        }
    }
    // 서버는 보존 — 다르면 확인 줄만 보인다.
    let pre_srv = p.config.get("server").cloned().unwrap_or(json!({}));
    let cur_srv = cfg.get("server").cloned().unwrap_or(json!({}));
    for k in ["host", "port"] {
        if let (Some(want), Some(cur)) = (pre_srv.get(k), cur_srv.get(k)) {
            if want != cur {
                plan.diff.push(DiffLine {
                    zone: "server",
                    key: k.into(),
                    old: show_val(cur),
                    new: format!("{} (보존)", show_val(cur)),
                });
            }
        }
    }
    // 단일 GPU 전환 시 남는 상충 옵션 표시 (삭제하지 않고 안내만)
    let single = p.mode == "single" && p.gpus.len() <= 1;
    if single {
        for (zone, obj) in [("engine", &cur_engine), ("model", &cur_entry)] {
            for k in ["gpu-mode", "gpu-share", "peer-reserve-mib"] {
                if let Some(cur) = obj.get(k) {
                    if pen.get(k).is_none() && pe.get(k).is_none() {
                        plan.warnings.push(format!(
                            "[{zone}] {k} = {} 남음 · 프리셋은 단일 GPU인데 남아 있어요. 필요 없으면 세부설정에서 지우세요.",
                            show_val(cur)
                        ));
                    }
                }
            }
        }
    }
    if !target_enabled {
        plan.warnings.push("선택 모델이 꺼져 있어 켜집니다.".into());
    }
    if !p.pack.is_empty() && base_name(target_path).to_lowercase() != p.pack.to_lowercase() {
        plan.warnings.push(format!(
            "프리셋 대상 파일은 '{pack}'인데 다른 모델에 적용합니다. 모델 파일 경로는 바뀌지 않아요.",
            pack = p.pack
        ));
    }
    if p.kind == KIND_NOW && !p.personal {
        plan.warnings
            .push("내장 '현재 설정'은 카탈로그 작성 당시 스냅샷입니다 — 이 PC의 실제 설정과 비교해서 확인하세요.".into());
    }
    plan
}

/// 계획을 편집 초안(cfg/rows)에 반영한다. 저장 전이므로 메모리만 바꾼다.
pub fn apply_plan(
    plan: &ApplyPlan,
    rows: &mut [crate::basalt::ModelRow],
    target: usize,
) -> Result<(), String> {
    let row = rows.get_mut(target).ok_or("대상 모델이 없어요.")?;
    let mut entry = row.entry.clone().unwrap_or_else(|| json!({"gpu": "0"}));
    if !entry.is_object() {
        entry = json!({"gpu": "0"});
    }
    for (k, v) in &plan.model {
        entry[k] = v.clone();
    }
    row.entry = Some(entry);
    row.enabled = true;
    if let Some(t) = &plan.temperature {
        row.temp = t.clone();
    }
    Ok(())
}

// ---------------- 개인 프리셋 저장/로드 ----------------
pub struct PersonalStore {
    pub presets: Vec<Preset>,
    pub favorites: Vec<String>,
}

fn personal_file(dir: &Path) -> PathBuf {
    dir.join("personal_presets.json")
}

/// 개인 프리셋 파일은 데이터일 뿐 — 손상 시 경고 후 빈 저장소로 시작한다.
pub fn load_personal(dir: &Path) -> (PersonalStore, Vec<String>) {
    let mut warns = Vec::new();
    let text = match std::fs::read_to_string(personal_file(dir)) {
        Ok(t) => t,
        Err(_) => {
            return (
                PersonalStore {
                    presets: vec![],
                    favorites: vec![],
                },
                warns,
            );
        }
    };
    let v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            warns.push(format!("개인 프리셋 파일을 읽을 수 없어 무시했습니다: {e}"));
            return (
                PersonalStore {
                    presets: vec![],
                    favorites: vec![],
                },
                warns,
            );
        }
    };
    let presets = v
        .get("presets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| match parse_external(p, "") {
                    Ok(mut pr) => {
                        let c = s(p, "code");
                        if !c.is_empty() {
                            pr.code = c;
                        }
                        Some(pr)
                    }
                    Err(e) => {
                        warns.push(format!("개인 프리셋 항목 건너뜀: {e}"));
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let favorites = v
        .get("favorites")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (PersonalStore { presets, favorites }, warns)
}

fn clean_preset(mut body: Value) -> Value {
    crate::basalt::normalize_kv(&mut body, None);
    crate::basalt::normalize_config(&mut body["config"], &Value::Null);
    body
}

pub fn save_personal(dir: &Path, store: &PersonalStore) -> Result<(), String> {
    let arr: Vec<Value> = store
        .presets
        .iter()
        .map(|p| {
            clean_preset(json!({
                "code": p.code, "title": p.title, "model": p.model, "family": p.family,
                "kind": p.kind, "note": p.note, "gpu": p.gpus, "ram": p.ram, "mode": p.mode,
                "img": p.img, "parallel": p.parallel, "kv": p.kv, "ctx": p.ctx,
                "config": p.config,
            }))
        })
        .collect();
    let text = serde_json::to_string_pretty(&json!({
        "version": 1, "favorites": store.favorites, "presets": arr,
    }))
    .map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // 원자적 저장: tmp → rename
    let tmp = dir.join(format!(".personal_presets.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, personal_file(dir)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("개인 프리셋 저장 실패: {e}")
    })
}

/// 현재 편집 초안(cfg.engine + 대상 모델 entry)을 개인 프리셋으로 담는다.
pub fn capture_personal(
    name: &str,
    cfg: &Value,
    entry: &Value,
    temp: &str,
) -> Result<Preset, String> {
    let mut entry = entry.clone();
    let obj = entry
        .as_object_mut()
        .ok_or("모델 정보가 올바르지 않습니다.")?;
    if let Some(t) = crate::basalt::temperature(temp)? {
        obj.insert("temperature".into(), json!(t));
    } else {
        obj.remove("temperature");
    }
    let config = json!({
        "version": 2,
        "engine": cfg.get("engine").cloned().unwrap_or(json!({})),
        "models": [entry],
    });
    parse_external(&config, name.trim())
}

pub fn import_dir(dir: &Path) -> (Vec<Preset>, Vec<String>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    let entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.flatten().collect(),
        Err(e) => return (ok, vec![format!("폴더를 열 수 없어요: {e}")]),
    };
    let mut files: Vec<PathBuf> = entries
        .iter()
        .filter(|e| {
            e.path().is_file()
                && e.path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    for f in files {
        let stem = f
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let text = match std::fs::read_to_string(&f) {
            Ok(t) => t,
            Err(e) => {
                bad.push(format!("{stem}: 읽기 실패 ({e})"));
                continue;
            }
        };
        let v: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(v) => v,
            Err(e) => {
                bad.push(format!("{stem}: JSON 아님 ({e})"));
                continue;
            }
        };
        match parse_external(&v, &stem) {
            Ok(p) => ok.push(p),
            Err(e) => bad.push(format!("{stem}: {e}")),
        }
    }
    (ok, bad)
}

pub fn export_preset(dir: &Path, p: &Preset) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let safe: String = p
        .title
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .take(48)
        .collect();
    scan_value(&p.config, 0)?;
    let code: String = p
        .code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(60)
        .collect();
    let path = dir.join(format!(
        "{}-{}.json",
        if safe.trim().is_empty() {
            "preset"
        } else {
            safe.trim()
        },
        code
    ));
    let body = json!({
        "title": p.title, "model": p.model, "family": p.family, "kind": p.kind,
        "note": p.note, "gpu": p.gpus, "ram": p.ram, "mode": p.mode, "img": p.img,
        "parallel": p.parallel, "kv": p.kv, "ctx": p.ctx, "config": p.config,
    });
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&clean_preset(body)).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}

// ---------------- 필터 ----------------
#[derive(Clone)]
pub struct Filters {
    pub q: String,
    pub kind: usize,   // 0=전체, 1=현재 설정, 2=문서 예시, 3=설계안, 4=개인
    pub family: usize, // 0=전체
    pub pack: usize,   // 0=전체
    pub gpu: usize,    // 0=전체, 이후 카드 수·VRAM 조합
    pub ram: usize,    // 0=전체
    pub usef: usize,   // 0=전체
    pub fav: bool,
}

impl Filters {
    pub fn select(&mut self, id: usize, value: usize) {
        match id {
            0 => {
                if self.family != value {
                    self.pack = 0;
                }
                self.family = value;
            }
            1 => self.pack = value,
            2 => self.gpu = value,
            3 => self.ram = value,
            4 => self.usef = value,
            _ => {}
        }
    }
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            q: String::new(),
            kind: 0,
            family: 0,
            pack: 0,
            gpu: 0,
            ram: 0,
            usef: 0,
            fav: false,
        }
    }
}

pub struct FilterOptions {
    pub families: Vec<String>,
    pub packs: Vec<String>,
    pub gpus: Vec<String>,
    pub rams: Vec<String>,
    pub uses: Vec<String>,
}

fn sorted_unique(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

pub fn filter_options(all: &[Preset]) -> FilterOptions {
    let gpus = sorted_unique(
        all.iter()
            .map(|p| {
                if p.gpus.is_empty() {
                    "확인 불가".to_string()
                } else {
                    p.gpus
                        .iter()
                        .map(|g| g.to_string())
                        .collect::<Vec<_>>()
                        .join(" + ")
                }
            })
            .collect(),
    );
    let rams = sorted_unique(
        all.iter()
            .map(|p| {
                p.ram
                    .map(|r| format!("{r} GB"))
                    .unwrap_or_else(|| "미지정".into())
            })
            .collect(),
    );
    FilterOptions {
        families: sorted_unique(
            all.iter()
                .map(|p| p.family.clone())
                .filter(|f| !f.is_empty())
                .collect(),
        ),
        packs: sorted_unique(
            all.iter()
                .map(|p| p.pack.clone())
                .filter(|f| !f.is_empty())
                .collect(),
        ),
        uses: sorted_unique(
            all.iter()
                .map(|p| p.title.clone())
                .filter(|f| !f.is_empty())
                .collect(),
        ),
        gpus,
        rams,
    }
}

pub fn filter_presets(
    all: &[Preset],
    f: &Filters,
    favs: &[String],
    opts: &FilterOptions,
) -> Vec<usize> {
    let q = f.q.trim().to_lowercase();
    let kind_of = |p: &Preset| match (p.personal, p.kind.as_str()) {
        (true, _) => 4,
        (_, KIND_NOW) => 1,
        (_, KIND_DOC) => 2,
        (_, KIND_DESIGN) => 3,
        _ => 3,
    };
    let mut out: Vec<usize> = all
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            if f.kind != 0 && kind_of(p) != f.kind {
                return false;
            }
            if f.fav && !favs.iter().any(|c| *c == p.code) {
                return false;
            }
            if f.family != 0
                && opts
                    .families
                    .get(f.family - 1)
                    .map(|x| *x != p.family)
                    .unwrap_or(true)
            {
                return false;
            }
            if f.pack != 0
                && opts
                    .packs
                    .get(f.pack - 1)
                    .map(|x| *x != p.pack)
                    .unwrap_or(true)
            {
                return false;
            }
            if f.gpu != 0 {
                let g = if p.gpus.is_empty() {
                    "확인 불가".to_string()
                } else {
                    p.gpus
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(" + ")
                };
                if opts.gpus.get(f.gpu - 1).map(|x| *x != g).unwrap_or(true) {
                    return false;
                }
            }
            if f.ram != 0 {
                let r = p
                    .ram
                    .map(|r| format!("{r} GB"))
                    .unwrap_or_else(|| "미지정".into());
                if opts.rams.get(f.ram - 1).map(|x| *x != r).unwrap_or(true) {
                    return false;
                }
            }
            if f.usef != 0
                && opts
                    .uses
                    .get(f.usef - 1)
                    .map(|x| *x != p.title)
                    .unwrap_or(true)
            {
                return false;
            }
            if !q.is_empty() {
                let hay = format!("{} {} {} {} {}", p.title, p.model, p.family, p.pack, p.note)
                    .to_lowercase();
                if !hay.contains(&q) {
                    return false;
                }
            }
            true
        })
        .map(|(i, _)| i)
        .collect();
    out.sort_by_key(|&i| {
        let fav = favs.iter().any(|c| *c == all[i].code);
        (
            !fav,
            !all[i].personal,
            all[i].family.clone(),
            all[i].pack.clone(),
            all[i].code.clone(),
        )
    });
    out
}
