//! v1.2 3단계: 로컬 측정(basalt-probe / basalt-bench) · 결과 비교 · 최적화 제안 · 마지막 정상 복귀.
//!
//! 지원 근거 (설치본 문서만 참조 — 읽기 전용):
//!   docs/probe.md            — probe 동작과 옵션 (--model/--engine/--fixtures/--logs/--gpu/
//!                              --gpu-mode/--gpu-share · `--` 이후 엔진 플래그).
//!                              probe는 다음 릴리스에서 제거 예정 (docs/changelog/0.7.3.md).
//!   docs/community.md        — bench row의 측정 필드 (decode_tps · decode_conv/struct/prose/total_tps ·
//!                              tok_per_s · prefill_tok_s)와 비교 조건 (동일 모델·양자화·엔진 버전 필요).
//!   docs/building.md         — 벤치 픽스처 기본값 data/bench, --fixtures DIR.
//!   docs/configuration/index.md — 엔진 옵션 이름 목록 (--kv 등).
//!
//! 원칙:
//!   - 셸을 쓰지 않는다. 인수 배열(Vec<String>)으로 프로세스를 직접 만든다.
//!   - 문서에 있는 인수만 허용한다(화이트리스트). 모르는 인수는 거부하고 근거를 보여준다.
//!   - 문서에 정의된 측정만 해석한다. 해석 실패는 원시 로그만 남기고 수치를 만들지 않는다.
//!   - 취소·타임아웃은 이 GUI가 방금 만든 프로세스만 겨냥한다(자기 자식 트리만 종료).
//!   - 서버 실행 중이면 측정을 막고, 대신 자동으로 서버를 종료하지는 않는다(사용자 직접 중지 안내).
//!   - 자동 최적화는 probe가 제안한 엔진 플래그만 후보로 삼고, 변경 전후 확인 후 '설정 저장'
//!     전까지 편집 초안에만 반영한다. probe가 "비교만 하고 절대 쓰지 않는다"고 명시한
//!     expert-profile-save는 자동 적용 대상에서 제외한다 (docs/probe.md).
//!
//! 반복 실행(-r) 경로 주의 (C5 사후 검증, 2026-12-13):
//!   이 GUI는 basalt-bench에 -r을 넘기지 않는다 — build_args는 --model/--engine/--fixtures/
//!   --logs/--gpu/--gpu-mode와 '--' 이후 엔진 플래그만 만들고, 엔진 플래그 화이트리스트도
//!   단일 대시 인수(-r 포함)를 거부한다. 따라서 GUI가 생성하는 측정은 항상 단일 실행(run 1)이고
//!   (실로그 검증 통과: 2026-12-13, 181.0/308.7/170.1/9612/9381 정밀값 유지),
//!   parse_lines 끝의 표 우선 덮어쓰기는 '표가 유일한 정보일 때'만 실질 동작한다.
//!   basalt-bench 도움말은 "-r N에서 표는 평균 +- 표준편차로 나온다"고 밝히는데, 그런 칸은
//!   아래 표 파서의 f64 변환에 실패해 조용히 무시되고 마지막 반복(온 실행 — 첫 반복이 콜드)의
//!   정밀값이 남아 콜드 단일 실행 기준선과 비교 불가능해진다. 실제 -r 로그는 아직 채증하지 않아
//!   형식 자체가 미검증이다 — 사수동 -r 실행 로그를 GUI 이력으로 쓰면 안 된다. 반복 실행을
//!   GUI에 노출하려면 먼저 실측 로그를 채증한 뒤 표 파서를 확장하거나 -o json(반복별 값)으로
//!   전환할 것.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::basalt::Paths;
use crate::win::now_unix;

pub const TOOL_BENCH: &str = "bench";
pub const TOOL_PROBE: &str = "probe";

/// CREATE_NO_WINDOW — 콘솔 창 없이 실행 (기존 basalt.rs와 같은 플래그).
const NO_WINDOW: u32 = 0x0800_0000;

// ---------------- 인수 정의·검증 ----------------

#[derive(Clone, Copy, PartialEq)]
enum Arg {
    None,  // 값 없는 플래그
    Int,   // 정수 0..=1_000_000_000
    Ratio, // 0.0~1.0 실수
    Kv,    // int8 | fp8 | fp16
    Path,  // 파일 경로 (제어문자만 거부)
}

/// `--` 이후 엔진에 넘길 수 있는 플래그 (docs/configuration/index.md · docs/probe.md 근거).
/// api-key는 측정 경로로 비밀을 지나가게 하지 않으러 일부러 없다.
const ENGINE_FLAGS: &[(&str, Arg)] = &[
    ("kv", Arg::Kv),
    ("max-context", Arg::Int),
    ("max-batch", Arg::Int),
    ("max-running", Arg::Int),
    ("resident-experts", Arg::Int),
    ("expert-cache", Arg::Int),
    ("spec", Arg::Int),
    ("ram-reserve-mib", Arg::Int),
    ("vram-reserve-mib", Arg::Int),
    ("temp-ratio", Arg::Ratio),
    ("no-temp-file", Arg::None),
    ("mmap", Arg::None),
    ("expert-profile-save", Arg::Path),
];

/// probe가 제안하는 엔진 설정 (docs/probe.md: --pool-workers · --adapt-every/--adapt-swaps/
/// --adapt-decay · --prefill-cpu-share). expert-profile-save는 "비교만, 절대 쓰기 없음"이라 제외.
const SUGG_KEYS: &[(&str, Arg)] = &[
    ("pool-workers", Arg::Int),
    ("adapt-every", Arg::Int),
    ("adapt-swaps", Arg::Int),
    ("adapt-decay", Arg::Ratio),
    ("prefill-cpu-share", Arg::Ratio),
];

fn clip(s: &str, max_chars: usize) -> String {
    let t: String = s.chars().take(max_chars).collect();
    if t.chars().count() < s.chars().count() {
        format!("{t}…")
    } else {
        t
    }
}

fn clean_token(t: &str) -> bool {
    !t.is_empty() && !t.chars().any(|c| c.is_control())
}

/// 사용자가 입력한 `--` 이후 엔진 플래그 문자열을 검증해 인수 배열로 바꾼다.
/// 허용 목록에 없는 플래그, 값 형태 불일치는 모두 거부한다.
pub fn validate_engine_flags(input: &str) -> Result<Vec<String>, String> {
    let toks: Vec<&str> = input.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        let t = toks[i];
        if t.chars().any(|c| c.is_control()) {
            return Err(format!("제어문자가 들어 있어요 ({}번째 인수)", i + 1));
        }
        let Some(name) = t.strip_prefix("--") else {
            return Err(format!(
                "엔진 인수는 '--'로 시작해야 해요 — '{t}'는 단일 대시/값 자리예요. 예: --kv int8"
            ));
        };
        if name.is_empty() {
            return Err("'--' 단독 인수는 지원하지 않아요".into());
        }
        let Some(&(_, kind)) = ENGINE_FLAGS.iter().find(|(n, _)| *n == name) else {
            let list = ENGINE_FLAGS
                .iter()
                .map(|(n, _)| format!("--{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "지원하지 않는 엔진 플래그: --{name}\n\
                 문서(docs/configuration · docs/probe)에 있는 것만 쓸 수 있어요: {list}"
            ));
        };
        let take_value = |want: &str| -> Result<String, String> {
            let v = *toks
                .get(i + 1)
                .ok_or_else(|| format!("--{name} 뒤에 {want} 값이 필요해요"))?;
            if !clean_token(v) {
                return Err(format!("--{name} 값이 잘못됐어요: {v}"));
            }
            Ok(v.to_string())
        };
        match kind {
            Arg::None => out.push(format!("--{name}")),
            Arg::Path => {
                let v = take_value("경로")?;
                out.push(format!("--{name}"));
                out.push(v);
                i += 1;
            }
            Arg::Int => {
                let v = take_value("정수")?;
                let n: u64 = v
                    .parse()
                    .map_err(|_| format!("--{name} 정수값이 아니에요: {v}"))?;
                if n > 1_000_000_000 {
                    return Err(format!("--{name} 값이 비현실적으로 커요: {v}"));
                }
                out.push(format!("--{name}"));
                out.push(v);
                i += 1;
            }
            Arg::Ratio => {
                let v = take_value("비율")?;
                let f: f64 = v
                    .parse()
                    .map_err(|_| format!("--{name} 비율값이 아니에요: {v}"))?;
                if !f.is_finite() || !(0.0..=1.0).contains(&f) {
                    return Err(format!("--{name}은 0~1 사이 비율이어야 해요: {v}"));
                }
                out.push(format!("--{name}"));
                out.push(v);
                i += 1;
            }
            Arg::Kv => {
                let v = take_value("양자화")?;
                if !matches!(v.as_str(), "int8" | "fp8" | "fp16") {
                    return Err(format!("--kv는 int8·fp8·fp16만 있어요: {v}"));
                }
                out.push(format!("--{name}"));
                out.push(v);
                i += 1;
            }
        }
        i += 1;
    }
    Ok(out)
}

fn validate_gpu_list(s: &str) -> Result<Option<String>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s == "all" {
        return Ok(Some("all".into()));
    }
    if s.split(',')
        .all(|p| !p.trim().is_empty() && p.trim().chars().all(|c| c.is_ascii_digit()))
    {
        return Ok(Some(
            s.split(',').map(|p| p.trim()).collect::<Vec<_>>().join(","),
        ));
    }
    Err("GPU 목록은 번호를 콤마로 나열(예: 0,1)하거나 'all'이어야 해요".into())
}

fn validate_gpu_mode(s: &str) -> Result<Option<String>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    match s {
        "peer" | "split" => Ok(Some(s.into())),
        _ => Err(
            "'--gpu-mode'는 peer 또는 split만 있어요 (엔진이 자동으로 고르게 둘 수도 있어요)"
                .into(),
        ),
    }
}

/// 측정 실행 계획. 인수 배열로만 만들어지며 셸 문자열은 어디에도 존재하지 않는다.
#[derive(Clone, Debug)]
pub struct Job {
    pub tool: String,
    pub exe: PathBuf,
    pub engine: PathBuf,
    pub model_abs: PathBuf,
    pub fixtures: Option<PathBuf>,
    pub logs: PathBuf,
    pub gpu: Option<String>,
    pub gpu_mode: Option<String>,
    pub engine_args: Vec<String>,
    pub timeout_s: u64,
    pub model_name: String,
    /// 사람이 볼 형태 (경로는 파일명만 — 설정·개인 폴더 경로를 로그에 남기지 않기 위해).
    pub args_display: Vec<String>,
}

/// UI 입력(문자열)을 검증해 실행 계획을 만든다. 실패 사유는 그대로 사용자에게 보인다.
pub fn validate_job(
    paths: &Paths,
    personal: &Path,
    tool: &str,
    model_rel: &str,
    gpu: &str,
    gpu_mode: &str,
    flags: &str,
    timeout: &str,
) -> Result<Job, String> {
    if !matches!(tool, TOOL_PROBE | TOOL_BENCH) {
        return Err("지원하지 않는 측정 도구입니다.".into());
    }
    if model_rel.trim().is_empty() {
        return Err("모델 목록이 비어 있어요 — 측정할 팩을 먼저 설정에 올려주세요".into());
    }
    let bin = paths
        .exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.base.join("bin"));
    let exe_name = if tool == TOOL_PROBE {
        "basalt-probe.exe"
    } else {
        "basalt-bench.exe"
    };
    let exe = bin.join(exe_name);
    if !exe.is_file() {
        return Err(if tool == TOOL_PROBE {
            "basalt-probe를 찾지 못했습니다. 설치 경로를 확인하거나 bench를 선택하세요.".into()
        } else {
            format!("{} 를 찾을 수 없어요 (엔진 설치 확인)", exe.display())
        });
    }
    let engine = bin.join("basalt.exe");
    if !engine.is_file() {
        return Err(format!("엔진 본체를 찾을 수 없어요: {}", engine.display()));
    }
    let base = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.base.clone());
    let mp = Path::new(model_rel);
    let model_abs = if mp.is_absolute() {
        mp.to_path_buf()
    } else {
        base.join(mp)
    };
    if !model_abs.is_file() {
        return Err(format!(
            "모델 파일을 찾을 수 없어요: {}",
            model_abs.display()
        ));
    }
    let gpu = validate_gpu_list(gpu)?;
    let gpu_mode = validate_gpu_mode(gpu_mode)?;
    let engine_args = validate_engine_flags(flags)?;
    let timeout_s: u64 = timeout
        .trim()
        .parse()
        .map_err(|_| "측정 시간 제한(초)을 숫자로 입력하세요".to_string())?;
    if !(30..=7200).contains(&timeout_s) {
        return Err("측정 시간 제한은 30초 ~ 7200초 사이여야 해요".into());
    }
    let fixtures = paths.base.join("data").join("bench");
    let model_name = model_abs
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "모델".into());
    let mut args_display: Vec<String> =
        vec![exe_name.to_string(), "--model".into(), model_name.clone()];
    if let Some(g) = &gpu {
        args_display.extend(["--gpu".into(), g.clone()]);
    }
    if let Some(m) = &gpu_mode {
        args_display.extend(["--gpu-mode".into(), m.clone()]);
    }
    if !engine_args.is_empty() {
        args_display.push("--".into());
        args_display.extend(engine_args.iter().cloned());
    }
    Ok(Job {
        tool: tool.into(),
        exe,
        engine,
        model_abs,
        fixtures: fixtures.is_dir().then_some(fixtures),
        logs: personal.join("bench-logs"),
        gpu,
        gpu_mode,
        engine_args,
        timeout_s,
        model_name,
        args_display,
    })
}

/// 셸 없이 쓰는 인수 배열을 만든다 (docs/probe.md의 옵션 형태 그대로).
pub fn build_args(job: &Job) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    a.push("--model".into());
    a.push(job.model_abs.to_string_lossy().into_owned());
    a.push("--engine".into());
    a.push(job.engine.to_string_lossy().into_owned());
    if let Some(f) = &job.fixtures {
        a.push("--fixtures".into());
        a.push(f.to_string_lossy().into_owned());
    }
    a.push("--logs".into());
    a.push(job.logs.to_string_lossy().into_owned());
    if let Some(g) = &job.gpu {
        a.push("--gpu".into());
        a.push(g.clone());
    }
    if let Some(m) = &job.gpu_mode {
        a.push("--gpu-mode".into());
        a.push(m.clone());
    }
    if !job.engine_args.is_empty() {
        a.push("--".into());
        a.extend(job.engine_args.iter().cloned());
    }
    a
}

/// 서버가 살아있거나 GUI 작업이 돌고 있으면 측정을 막는다.
/// 절대 자동으로 서버를 내리지 않는다 — 중지 판단은 사용자 몫이다.
pub fn guard_server_busy(up: bool, gui_busy: bool) -> Result<(), String> {
    if gui_busy {
        return Err("이 GUI에서 다른 작업이 진행 중이에요 — 끝나고 다시 시도하세요".into());
    }
    if up {
        return Err(concat!(
            "서버가 실행 중이에요.\n\n",
            "측정은 엔진을 새로 띄워 GPU를 채 쓰기 때문에 서버와 겹칠 수 없어요 (문서: 실행 중인 ",
            "Basalt 서버를 먼저 중지하라고 안내 — GPU가 비어 있어야 해요).\n",
            "서버를 직접 중지한 뒤에 실행하세요. 이 GUI는 서버를 자동으로 중지·재시작하지 않아요.\n",
            "Hermes가 이 서버를 쓰고 있으면 Hermes 쪽 확인 후 중지해 주세요."
        )
        .into());
    }
    Ok(())
}

// ---------------- 출력 해석 ----------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub engine_version: Option<String>,
    pub model: Option<String>,
    pub quant: Option<String>,
    pub kv: Option<String>,
    pub metrics: Vec<(String, f64)>,
    pub suggestions: Vec<Suggestion>,
}

impl Parsed {
    /// 해석된 게 하나도 없으면 원시 로그만 남긴다 (수치를 만들지 않는다).
    pub fn raw_only(&self) -> bool {
        self.metrics.is_empty() && self.suggestions.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub key: String,
    pub value: String,
    /// 근거가 된 원시 줄 (클립). 사용자가 제안의 출처를 볼 수 있게 남긴다.
    pub from: String,
}

/// 한 줄에서 `--플래그 값` 형태를 경계 검사와 함께 찾는다.
fn find_flag_value(line: &str, flag: &str) -> Option<String> {
    for (i, _) in line.match_indices(flag) {
        if line[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let rest = &line[i + flag.len()..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let value = rest.split_whitespace().next()?;
        if !value.starts_with('-') && !value.chars().any(char::is_control) {
            return Some(value.to_string());
        }
    }
    None
}

/// `bin/basalt --version` 계열 출력(basalt 0.7.3 …)에서 버전만.
fn version_from_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("basalt ")?.trim_start();
    let first = rest.chars().next()?;
    if !first.is_ascii_digit() {
        return None;
    }
    let v: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v = v.trim_end_matches('.').to_string();
    if v.chars().filter(|c| *c == '.').count() >= 1 {
        Some(v)
    } else {
        None
    }
}

/// bench의 JSON row (docs/community.md 필드)와 probe의 PROBE 섹션 줄
/// (docs/probe.md rates 프로토콜)만 해석한다. 나머지는 원시로 둔다.
pub fn parse_lines(lines: &[String]) -> Parsed {
    let mut p = Parsed::default();
    let mut metric_map: BTreeMap<String, usize> = BTreeMap::new();
    let push_metric =
        |p: &mut Parsed, metric_map: &mut BTreeMap<String, usize>, k: String, v: f64| {
            if !v.is_finite() {
                return;
            }
            if let Some(&i) = metric_map.get(&k) {
                p.metrics[i].1 = v; // 같은 키는 마지막 값
            } else {
                metric_map.insert(k.clone(), p.metrics.len());
                p.metrics.push((k, v));
            }
        };
    const ROW_NUMS: &[&str] = &[
        "decode_tps",
        "decode_conv_tps",
        "decode_struct_tps",
        "decode_prose_tps",
        "decode_total_tps",
        "tok_per_s",
        "prefill_tok_s",
    ];
    let mut summary_table = false;
    let mut table_rows = BTreeMap::new();
    let mut runs = 0;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(build) = line
            .strip_prefix("basalt-bench")
            .map(str::trim)
            .and_then(|s| s.strip_prefix("build "))
            .and_then(|s| s.split_whitespace().next())
        {
            if build.len() >= 7 && build.chars().all(|c| c.is_ascii_hexdigit()) {
                p.engine_version = Some(format!("build {build}"));
            }
        }
        let cols: Vec<_> = line.split_whitespace().collect();
        if cols.first() == Some(&"run") && cols.len() >= 5 {
            if let Ok(run) = cols[1].parse::<usize>() {
                runs = runs.max(run);
                if cols[2].starts_with("pp")
                    && cols.len() >= 8
                    && cols[4] == "tokens,"
                    && cols[6] == "t/s"
                    && cols[7] == "engine,"
                {
                    if let Ok(v) = cols[5].parse::<f64>() {
                        push_metric(&mut p, &mut metric_map, "prefill_tok_s".into(), v);
                    }
                    if cols.get(9) == Some(&"t/s") && cols.get(10) == Some(&"wall") {
                        if let Ok(v) = cols[8].parse::<f64>() {
                            push_metric(&mut p, &mut metric_map, "prefill_wall_tps".into(), v);
                        }
                    }
                } else if matches!(cols[2], "conv" | "struct" | "prose")
                    && cols[4].trim_end_matches(',') == "tok/s"
                {
                    if let Ok(v) = cols[3].parse::<f64>() {
                        push_metric(
                            &mut p,
                            &mut metric_map,
                            format!("decode_{}_tps", cols[2]),
                            v,
                        );
                    }
                }
            }
        }
        if line.starts_with('|') {
            let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            if cells.first() == Some(&"test") {
                summary_table = cells.get(1) == Some(&"t/s");
                continue;
            }
            if summary_table && cells.len() >= 2 {
                let key = match cells[0] {
                    "tg conv" => "decode_conv_tps",
                    "tg struct" => "decode_struct_tps",
                    "tg prose" => "decode_prose_tps",
                    pp if pp.starts_with("pp") && pp[2..].parse::<u64>().is_ok() => "prefill_tok_s",
                    _ => continue,
                };
                if let Ok(v) = cells[1].parse::<f64>() {
                    table_rows.insert(key.to_string(), v);
                }
            }
            continue;
        }
        summary_table = false;
        // 1) bench row: 한 줄 JSON 객체 (community row의 측정 필드만 인정)
        if line.starts_with('{') && line.ends_with('}') {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(line) {
                if ROW_NUMS.iter().any(|k| m.contains_key(*k)) {
                    for k in ROW_NUMS {
                        if let Some(v) = m.get(*k).and_then(|v| v.as_f64()) {
                            push_metric(&mut p, &mut metric_map, (*k).to_string(), v);
                        }
                    }
                    for (fk, slot) in [
                        ("engine_version", &mut p.engine_version),
                        ("model", &mut p.model),
                        ("quant", &mut p.quant),
                        ("kv", &mut p.kv),
                    ] {
                        if slot.is_none() {
                            if let Some(s) = m.get(fk).and_then(|v| v.as_str()) {
                                if !s.is_empty() {
                                    *slot = Some(clip(s, 60));
                                }
                            }
                        }
                    }
                    continue;
                }
            }
        }
        // 2) PROBE 섹션 줄: PROBE <section> key=value … (gpu/host/pack/link/…/end)
        if let Some(rest) = line.strip_prefix("PROBE ") {
            let mut toks = rest.split_whitespace();
            let Some(sec) = toks.next() else { continue };
            if matches!(sec, "begin" | "set" | "rates") {
                continue;
            }
            for kv in toks {
                if let Some((k, v)) = kv.split_once('=') {
                    if let Ok(f) = v.parse::<f64>() {
                        push_metric(&mut p, &mut metric_map, format!("{sec}.{k}"), f);
                    }
                }
            }
            continue;
        }
        // 3) probe 제안값 (--pool-workers N 등 — 문서에 정의된 제안 플래그)
        let lower = line.to_ascii_lowercase();
        if !["suggest", "recommend", "제안", "추천"]
            .iter()
            .any(|word| lower.contains(word))
        {
            continue;
        }
        for (key, kind) in SUGG_KEYS {
            if p.suggestions.iter().any(|s| s.key == *key) {
                continue;
            }
            let Some(val) = find_flag_value(line, &format!("--{key}")) else {
                continue;
            };
            let ok = match kind {
                Arg::Int => val.parse::<u64>().is_ok(),
                Arg::Ratio => val
                    .parse::<f64>()
                    .map(|f| (0.0..=1.0).contains(&f))
                    .unwrap_or(false),
                _ => false,
            };
            if ok {
                p.suggestions.push(Suggestion {
                    key: (*key).into(),
                    value: val,
                    from: clip(line, 160),
                });
            }
        }
        // 4) 엔진 버전 줄 (--version 출력 형태)
        if p.engine_version.is_none() {
            if let Some(v) = version_from_line(line) {
                p.engine_version = Some(v);
            }
        }
    }
    // One run has more precision than the rounded table. For repeats use the tool's summary.
    // 단, 반복(-r) 표의 '평균 ± 표준편차' 칸은 위 표 파서의 f64 변환에서 빠져 여기까지 오지
    // 않는다(조용한 스킵 → 마지막 반복 정밀값 잔존). 파일 상단의 반복 실행 주의 참조.
    for (key, v) in table_rows {
        if runs > 1 || !metric_map.contains_key(&key) {
            push_metric(&mut p, &mut metric_map, key, v);
        }
    }

    p
}

// ---------------- 실행 결과 · 이벤트 ----------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Ok,
    Fail,
    Cancelled,
    Timeout,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Ok => "성공",
            Outcome::Fail => "실패",
            Outcome::Cancelled => "취소됨",
            Outcome::Timeout => "시간 초과",
        }
    }
    pub fn tag(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Fail => "fail",
            Outcome::Cancelled => "cancelled",
            Outcome::Timeout => "timeout",
        }
    }
    pub fn from_tag(s: &str) -> Outcome {
        match s {
            "ok" => Outcome::Ok,
            "cancelled" => Outcome::Cancelled,
            "timeout" => Outcome::Timeout,
            _ => Outcome::Fail,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub tool: String,
    pub outcome: Outcome,
    pub exit: Option<i32>,
    pub secs: f64,
    pub model_name: String,
    pub gpu: String,
    pub args: Vec<String>,
    pub parsed: Parsed,
    pub raw_tail: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Event {
    Started { pid: u32 },
    Lines(Vec<String>),
    Done(Box<RunResult>),
}

/// 자기 자식 프로세스 트리만 종료한다 (taskkill /T /F, 창 없음).
/// 다른 PID에는 절대 쓰지 않는다 — 취소·타임아웃은 방금 자기가 띄운 프로세스만 겨냥한다.
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.creation_flags(NO_WINDOW);
        let _ = c.status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
}

fn pipe_reader(f: Option<Box<dyn std::io::Read + Send>>, tx: Sender<String>) {
    let Some(f) = f else { return };
    let mut r = BufReader::new(f);
    loop {
        let mut line = String::new();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = line.trim_end_matches(['\r', '\n']).to_string();
                if tx.send(line).is_err() {
                    break;
                }
            }
        }
    }
}

/// 실제 프로세스 실행. 반환값은 취소 플래그 — true를 세우면 이 스레드가 자기 자식을 죽인다.
/// 테스트는 exe/args를 가짜(ping 등)로 넣어 같은 경로를 검증한다.
pub fn start_process(
    tool: String,
    exe: PathBuf,
    args: Vec<String>,
    timeout_s: u64,
    model_name: String,
    gpu: String,
    tx: Sender<Event>,
) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    thread::spawn(move || {
        let t0 = Instant::now();
        let fail = |reason: String, tx: &Sender<Event>| {
            let _ = tx.send(Event::Done(Box::new(RunResult {
                tool: tool.clone(),
                outcome: Outcome::Fail,
                exit: None,
                secs: t0.elapsed().as_secs_f64(),
                model_name: model_name.clone(),
                gpu: gpu.clone(),
                args: args.clone(),
                parsed: Parsed::default(),
                raw_tail: vec![reason],
            })));
        };
        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(NO_WINDOW);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                fail(format!("프로세스 시작 실패: {e}"), &tx);
                return;
            }
        };
        let pid = child.id();
        let _ = tx.send(Event::Started { pid });
        let (ltx, lrx) = channel::<String>();
        {
            use std::io::Read;
            let out = child
                .stdout
                .take()
                .map(|o| Box::new(o) as Box<dyn Read + Send>);
            let err = child
                .stderr
                .take()
                .map(|o| Box::new(o) as Box<dyn Read + Send>);
            let t1 = ltx.clone();
            thread::spawn(move || pipe_reader(out, t1));
            thread::spawn(move || pipe_reader(err, ltx));
        }
        let deadline = Duration::from_secs(timeout_s.max(1));
        let mut acc: Vec<String> = Vec::new();
        let mut unsent: Vec<String> = Vec::new();
        let mut last_flush = Instant::now();
        let mut outcome: Option<Outcome> = None;
        let mut exit: Option<i32> = None;
        loop {
            while let Ok(l) = lrx.try_recv() {
                if acc.len() >= 20_000 {
                    acc.remove(0);
                }
                unsent.push(l.clone());
                acc.push(l);
            }
            if !unsent.is_empty() && last_flush.elapsed() >= Duration::from_millis(400) {
                let _ = tx.send(Event::Lines(std::mem::take(&mut unsent)));
                last_flush = Instant::now();
            }
            match child.try_wait() {
                Ok(Some(st)) => {
                    exit = st.code();
                    if outcome.is_none() {
                        outcome = Some(if exit == Some(0) {
                            Outcome::Ok
                        } else {
                            Outcome::Fail
                        });
                    }
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    if outcome.is_none() {
                        outcome = Some(Outcome::Fail);
                    }
                    break;
                }
            }
            if outcome.is_none() && (c2.load(Ordering::Relaxed) || t0.elapsed() >= deadline) {
                outcome = Some(if c2.load(Ordering::Relaxed) {
                    Outcome::Cancelled
                } else {
                    Outcome::Timeout
                });
                kill_tree(pid);
                if matches!(child.try_wait(), Ok(None)) {
                    let _ = child.kill();
                }
            }
            thread::sleep(Duration::from_millis(120));
        }
        // 종료 후 파이프에 남아있을 마지막 줄들을 한 번 더 긁어온다.
        thread::sleep(Duration::from_millis(120));
        while let Ok(l) = lrx.try_recv() {
            unsent.push(l.clone());
            acc.push(l);
        }
        if !unsent.is_empty() {
            let _ = tx.send(Event::Lines(std::mem::take(&mut unsent)));
        }
        if let Some(dir) = args
            .windows(2)
            .find(|a| a[0] == "--logs")
            .map(|a| Path::new(&a[1]))
        {
            let file = dir.join(format!("console-{}-{pid}.log", crate::basalt::stamp()));
            if let Err(e) = fs::write(&file, acc.join("\n")) {
                acc.push(format!("로그 파일 저장 실패 · {e}"));
            }
        }
        let parsed = parse_lines(&acc);
        let raw_tail: Vec<String> = acc
            .iter()
            .rev()
            .take(60)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let _ = tx.send(Event::Done(Box::new(RunResult {
            tool,
            outcome: outcome.unwrap_or(Outcome::Fail),
            exit,
            secs: t0.elapsed().as_secs_f64(),
            model_name,
            gpu,
            args,
            parsed,
            raw_tail,
        })));
    });
    cancel
}

pub fn device_key(spec: Option<&crate::hw::Spec>, gpu: &str) -> String {
    let Some(hw) = spec else { return String::new() };
    if hw.source != crate::hw::Source::Auto
        || hw.cards.is_empty()
        || hw.driver.is_none()
        || hw.ram_total_gib.is_none()
        || hw.threads.is_none()
        || hw
            .cards
            .iter()
            .any(|c| c.name.is_none() || c.total_gib.is_none() || c.cc.is_none())
    {
        return String::new();
    }
    let cards: Vec<_> = hw
        .cards
        .iter()
        .map(|c| (&c.name, c.cc, c.total_gib))
        .collect();
    format!(
        "hw1:{gpu}:{cards:?}:{:?}:{:?}:{:?}:{:?}",
        hw.driver, hw.threads, hw.cores, hw.ram_total_gib
    )
}

pub fn start(job: &Job, hardware: String, tx: Sender<Event>) -> Arc<AtomicBool> {
    if let Err(e) = fs::create_dir_all(&job.logs) {
        let _ = e; // 로그 폴더 생성 실패는 엔진이 다시 보고한다
    }
    start_process(
        job.tool.clone(),
        job.exe.clone(),
        build_args(job),
        job.timeout_s,
        job.model_name.clone(),
        hardware,
        tx,
    )
}

// ---------------- 지역 이력 · 비교 ----------------

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub at: f64,
    pub tool: String,
    pub status: String,
    pub exit: Option<i32>,
    pub secs: f64,
    pub model: String,
    pub quant: Option<String>,
    pub engine_version: Option<String>,
    pub gpu: String,
    pub args: Vec<String>,
    pub metrics: Vec<(String, f64)>,
    pub suggestions: Vec<Suggestion>,
    pub raw_tail: Vec<String>,
}

impl Entry {
    pub fn from_result(r: &RunResult) -> Entry {
        Entry {
            id: format!("{:.0}", now_unix() * 1000.0),
            at: now_unix(),
            tool: r.tool.clone(),
            status: r.outcome.tag().into(),
            exit: r.exit,
            secs: (r.secs * 10.0).round() / 10.0,
            model: r.model_name.clone(),
            quant: r.parsed.quant.clone(),
            engine_version: r.parsed.engine_version.clone(),
            gpu: r.gpu.clone(),
            args: r.args.clone(),
            metrics: r.parsed.metrics.clone(),
            suggestions: r.parsed.suggestions.clone(),
            raw_tail: r
                .raw_tail
                .iter()
                .rev()
                .take(60)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        }
    }
    pub fn ok(&self) -> bool {
        self.status == "ok"
    }
    pub fn decode_summary(&self) -> Option<String> {
        let mut labels = Vec::new();
        for (key, label) in [
            ("decode_conv_tps", "대화"),
            ("decode_struct_tps", "구조화"),
            ("decode_prose_tps", "산문"),
            ("decode_tps", "생성"),
            ("decode_total_tps", "전체 생성"),
            ("tok_per_s", "처리"),
            ("prefill_tok_s", "입력"),
            ("prefill_wall_tps", "입력(전체 시간)"),
        ] {
            if let Some((_, v)) = self.metrics.iter().find(|(k, _)| k == key) {
                labels.push(format!("{label} {v:.1}"));
            }
        }
        if !labels.is_empty() {
            Some(format!("{} tok/s", labels.join("   ·   ")))
        } else if !self.metrics.is_empty() {
            Some(
                self.metrics
                    .iter()
                    .map(|(k, v)| format!("{k} {v:.2}"))
                    .collect::<Vec<_>>()
                    .join("  ·  "),
            )
        } else {
            None
        }
    }
}

fn entry_to_json(e: &Entry) -> Value {
    json!({
        "id": e.id, "at": e.at, "tool": e.tool, "status": e.status, "exit": e.exit,
        "secs": e.secs, "model": e.model, "quant": e.quant, "engine_version": e.engine_version,
        "gpu": e.gpu, "args": e.args,
        "metrics": e.metrics.iter().map(|(k, v)| json!([k, v])).collect::<Vec<Value>>(),
        "suggestions": e.suggestions.iter().map(|s| json!({"key": s.key, "value": s.value, "from": s.from})).collect::<Vec<Value>>(),
        "raw_tail": e.raw_tail,
    })
}

fn entry_from_json(v: &Value) -> Option<Entry> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|s| s.to_string());
    Some(Entry {
        id: s("id")?,
        at: v.get("at")?.as_f64()?,
        tool: s("tool")?,
        status: s("status")?,
        exit: v.get("exit").and_then(|x| x.as_i64()).map(|x| x as i32),
        secs: v.get("secs").and_then(|x| x.as_f64()).unwrap_or(0.0),
        model: s("model")?,
        quant: s("quant"),
        engine_version: s("engine_version"),
        gpu: s("gpu").unwrap_or_default(),
        args: v
            .get("args")?
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        metrics: v
            .get("metrics")?
            .as_array()?
            .iter()
            .filter_map(|m| {
                let a = m.as_array()?;
                Some((a.first()?.as_str()?.to_string(), a.get(1)?.as_f64()?))
            })
            .collect(),
        suggestions: v
            .get("suggestions")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        Some(Suggestion {
                            key: s.get("key")?.as_str()?.to_string(),
                            value: s.get("value")?.as_str()?.to_string(),
                            from: s
                                .get("from")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        raw_tail: v
            .get("raw_tail")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// 이력 파일 로드. 형상이 망가졌으면 `.corrupt-<id>`로 이름을 바꿔 원본을 보존하고
/// 빈 목록으로 시작한다 (조용히 덮어써 잃는 일은 없다).
pub fn load_history(path: &Path) -> Vec<Entry> {
    let Ok(txt) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(&txt) {
        Ok(Value::Array(items)) => items
            .iter()
            .filter_map(entry_from_json)
            .map(|mut e| {
                if e.ok() && e.tool == TOOL_BENCH && e.metrics.is_empty() && !e.raw_tail.is_empty()
                {
                    let parsed = parse_lines(&e.raw_tail);
                    e.metrics = parsed.metrics;
                    if e.engine_version.is_none() {
                        e.engine_version = parsed.engine_version;
                    }
                }
                e
            })
            .collect(),
        _ => {
            let bad = path.with_extension(format!("corrupt-{}", std::process::id()));
            let _ = fs::rename(path, &bad);
            Vec::new()
        }
    }
}

/// 이력 추가 (최신은 맨 뒤, 표시는 뒤에서부터). 최신 200개 보존, tmp+rename 원자적 저장.
pub fn add_history(path: &Path, e: Entry) -> Result<Vec<Entry>, String> {
    let mut hist = load_history(path);
    hist.push(e);
    if hist.len() > 200 {
        hist.drain(0..hist.len() - 200);
    }
    let items: Vec<Value> = hist.iter().map(entry_to_json).collect();
    let txt = serde_json::to_string_pretty(&Value::Array(items)).unwrap_or_else(|_| "[]".into());
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, txt).map_err(|e| format!("이력 쓰기 실패: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("이력 저장 실패: {e}"))?;
    Ok(hist)
}

/// 두 측정을 견줄 수 있는지 본다. 문서 기준: 같은 모델·양자화·엔진 버전이어야 하고
/// (docs/community.md — "다른 모델의 행은 견줄 수 없다") 워크로드 인수·GPU 구성·팩도 같아야 한다.
/// 견줄 수 없으면 사유 목록을 그대로 보여준다 (조용히 수치를 섞지 않는다).
pub fn incomparable_reasons(a: &Entry, b: &Entry) -> Vec<String> {
    let mut r = Vec::new();
    if !a.ok() || !b.ok() {
        r.push("양쪽 모두 성공한 측정만 견줄 수 있어요".into());
    }
    if a.tool != b.tool {
        r.push(format!("도구가 달라요 ({} vs {})", a.tool, b.tool));
    }
    if a.model != b.model {
        r.push(format!("팩이 달라요 ({} vs {})", a.model, b.model));
    }
    match (&a.quant, &b.quant) {
        (Some(x), Some(y)) if x == y => {}
        (None, None) => {}
        _ => r.push("양자화 기록이 다르거나 없어요".into()),
    }
    match (&a.engine_version, &b.engine_version) {
        (Some(x), Some(y)) if x == y => {}
        _ => r.push("엔진 버전 기록이 다르거나 없어요".into()),
    }
    // Keep flag/value pairs and their order intact.
    if a.args != b.args {
        r.push("워크로드·인수가 달라요".into());
    }
    if a.gpu != b.gpu || !a.gpu.starts_with("hw1:") {
        r.push("하드웨어가 다르거나 사양 기록이 불완전합니다.".into());
    }
    r
}

/// 견줄 수 있는 쌍일 때만 공통 지표의 차이를 낸다. (지표, 이전, 이번, 변화 %)
pub fn diffs(a: &Entry, b: &Entry) -> Vec<(String, f64, f64, Option<f64>)> {
    if !incomparable_reasons(a, b).is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (k, va) in &a.metrics {
        if let Some((_, vb)) = b.metrics.iter().find(|(k2, _)| k2 == k) {
            let pct = if va.abs() > f64::EPSILON {
                Some((vb - va) / va * 100.0)
            } else {
                None
            };
            out.push((k.clone(), *va, *vb, pct));
        }
    }
    out
}

// ---------------- 최적화 제안 적용 (확인 후에만) ----------------

/// 제안의 변경 전후를 만든다 (확인 모달 표시용). 아직 아무것도 고치지 않는다.
fn checked_suggestions(cfg: &Value, sugg: &[Suggestion]) -> Vec<(String, Value)> {
    let mut result: Vec<(String, Value)> = Vec::new();
    for s in sugg {
        let Some(&(_, kind)) = SUGG_KEYS.iter().find(|(k, _)| *k == s.key) else {
            continue;
        };
        let value = match kind {
            Arg::Int => s.value.parse::<u64>().ok().map(|v| json!(v)),
            Arg::Ratio => s
                .value
                .parse::<f64>()
                .ok()
                .filter(|v| (0.0..=1.0).contains(v))
                .map(|v| json!(v)),
            _ => None,
        };
        if let Some(v) = value {
            if !result.iter().any(|(k, _)| k == &s.key) {
                result.push((s.key.clone(), v));
            }
        }
    }
    result
        .into_iter()
        .filter(|(key, v)| cfg["engine"].get(key) != Some(v))
        .collect()
}

pub fn plan_suggestions(cfg: &Value, sugg: &[Suggestion]) -> Vec<(String, String, String)> {
    checked_suggestions(cfg, sugg)
        .into_iter()
        .map(|(key, value)| {
            let old = cfg["engine"]
                .get(&key)
                .map(crate::presets::show_val)
                .unwrap_or_else(|| "기본값".into());
            (key, old, value.to_string())
        })
        .collect()
}

pub fn apply_suggestions(cfg: &mut Value, sugg: &[Suggestion]) -> usize {
    if !cfg.is_object() || cfg.get("engine").is_some_and(|v| !v.is_object()) {
        return 0;
    }
    let updates = checked_suggestions(cfg, sugg);
    for (key, value) in &updates {
        cfg["engine"][key] = value.clone();
    }
    updates.len()
}

// ---------------- 마지막 정상 설정 ----------------

/// 서버가 실제로 응답한 적 있는 설정 스냅샷. 측정·자동 최적화로 망가졌을 때
/// 이 시점으로 되돌릴 수 있다 (복원 시 현재 상태도 백업으로 남는다 — basalt::save_config).
#[derive(Clone, Debug)]
pub struct LastGood {
    pub value: Value,
    pub at: f64,
    pub why: String,
}

impl LastGood {
    pub fn stamp(&self) -> String {
        hm(self.at)
    }
}

/// 표시용 시분초 (KST — basalt.rs의 stamp와 같은 관례: unix+9h).
pub fn hm(at: f64) -> String {
    let secs = ((at as i64 + 9 * 3600) % 86_400 + 86_400) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

// ---------------- 복구 지점 영속화 (v1.3.0 P0-c) ----------------
//
// 마지막 정상 설정을 GUI 메모리에만 보관하면 앱을 다시 열면 사라졌다. 또한
// 서로 다른 설치(D:\Basalt / D:\Basalt2)가 복구 지점을 공유하면 안 된다.
// personal_dir()/recovery/<설치경로 키>.json 으로 설치별로 저장하고,
// 확인된(실제로 모델 준비 완료된) 시점에만 갱신한다.

/// 설치 경로 정규화(대소문자·트레일링 구분자 무시) → FNV-1a 64비트 16진 키.
pub(crate) fn install_key(base: &Path) -> String {
    let canon = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let s = canon
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}")
}

/// 복구 지점 파일 위치 (저장 루트 주입형) — 테스트는 임시 루트를 넘겨 실제
/// 개인 폴더를 건드리지 않는다 (불간섭 원칙).
fn recovery_file_in(root: &Path, base: &Path) -> PathBuf {
    root.join("recovery")
        .join(format!("{}.json", install_key(base)))
}

/// 테스트 전용: 해당 루트·설치의 복구 지점 파일 위치 (바이트 보존 검증용).
#[cfg(test)]
pub(crate) fn recovery_path_for_test(root: &Path, base: &Path) -> PathBuf {
    recovery_file_in(root, base)
}

/// 복구 지점 저장 (임시 파일 후 원자적 교체).
pub fn save_recovery(base: &Path, lg: &LastGood) -> Result<(), String> {
    save_recovery_at(&crate::basalt::personal_dir(), base, lg)
}

/// `save_recovery`의 저장 루트 주입형 (테스트 전용 — 개인 폴더 불간섭).
pub(crate) fn save_recovery_at(root: &Path, base: &Path, lg: &LastGood) -> Result<(), String> {
    let file = recovery_file_in(root, base);
    let dir = file.parent().ok_or("복구 폴더 경로를 얻을 수 없어요")?;
    fs::create_dir_all(dir).map_err(|e| format!("복구 폴더 생성 실패: {e}"))?;
    let body = json!({
        "install": base.display().to_string(),
        "confirmed_at": lg.at,
        "why": lg.why,
        "config": lg.value,
    });
    let tmp = dir.join(format!(".{}.{}.tmp", install_key(base), std::process::id()));
    fs::write(&tmp, serde_json::to_vec_pretty(&body).map_err(|e| e.to_string())?)
        .map_err(|e| format!("복구 지점 쓰기 실패: {e}"))?;
    fs::rename(&tmp, &file).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("복구 지점 저장 실패: {e}")
    })
}

/// (rc2 P3카드) 예전 `load_recovery(base)` 단순 래퍼는 제거 — 규격 검증 없는
/// 무검증 로딩 경로가 남으면 호출부가 언제든 또 우회할 수 있다. 로딩은
/// `load_recovery_checked`(테스트용) / `load_recovery_report`(실경로·로그 고지)만 쓴다.

/// 복구 지점 복원 + 규격 검증 (rc2 P3카드). 검증 순서: 해석 → 필수 필드(형식 포함)
/// → 설정 구조(v2 수용 기준) → 설치 경로 일치. 실패하면 내용을 어떤 형태로도
/// 반환하지 않는다 — 호출 측은 기존 설정을 그대로 두고 사유만 사용자에게 알린다.
/// Ok(None)은 '파일 없음' 또는 '이 설치용이 아님'(손상이 아님)이다.
pub(crate) fn load_recovery_checked(root: &Path, base: &Path) -> Result<Option<LastGood>, String> {
    let file = recovery_file_in(root, base);
    let raw = match fs::read(&file) {
        Ok(r) => r,
        Err(_) => return Ok(None), // 파일 없음 = 정상적인 무기록
    };
    // 손상된 파일은 복원을 거부하되 파일 자체는 지우지 않는다(사후 진단용 보존).
    let body: Value = serde_json::from_slice(&raw).map_err(|e| {
        format!("복구 파일이 손상되어 읽을 수 없어요 ({e}) — 복원을 거부하고 현재 설정을 그대로 둡니다.")
    })?;
    let bad = |f: &str| {
        format!("복구 파일의 '{f}' 필드가 없거나 형식이 잘못됐어요 — 복원을 거부하고 현재 설정을 그대로 둡니다.")
    };
    if !body
        .get("install")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(bad("install"));
    }
    let at = body
        .get("confirmed_at")
        .and_then(Value::as_f64)
        .filter(|t| t.is_finite() && *t >= 0.0)
        .ok_or_else(|| bad("confirmed_at"))?;
    let why = body.get("why").and_then(Value::as_str).ok_or_else(|| bad("why"))?;
    let cfg = body.get("config").ok_or_else(|| bad("config"))?;
    // 복구 지점으로 인정되는 설정 = 저장 경로(load_config)가 정상으로 읽는 설정.
    // 기준을 공유해야 "정상 기록"이 복원 직전에 파손으로 뒤집히는 틈이 없다.
    if !crate::basalt::valid_config_shape(cfg) {
        return Err("복구 파일의 설정이 v2 구조 기준에 맞지 않아요 — 복원을 거부하고 현재 설정을 그대로 둡니다.".into());
    }
    // 키 충돌·수동 복사 방지: 두 경로가 실제로 해석될 때만 비교 (한쪽이라도
    // 해석 불가면 '이 설치용'으로 인정하지 않는다 — 이전보다 보수적).
    let same = match (
        Path::new(body.get("install").and_then(Value::as_str).unwrap_or("")).canonicalize().ok(),
        base.canonicalize().ok(),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    if !same {
        return Ok(None);
    }
    Ok(Some(LastGood { value: cfg.clone(), at, why: why.to_owned() }))
}

/// `load_recovery`의 저장 루트 주입형 (테스트 전용 — 개인 폴더 불간섭).
/// 거부 사유가 필요한 호출은 `load_recovery_checked`를 쓴다.
#[cfg(test)]
pub(crate) fn load_recovery_at(root: &Path, base: &Path) -> Option<LastGood> {
    load_recovery_checked(root, base).ok().flatten()
}

/// (복구 지점, 거부 사유). 검증 실패는 None + 사유이며 기존 설정·복구 파일 모두
/// 그대로 둔다. 생성자·설치 전환에서 사유를 로그로 남기기 위해 쓴다.
pub fn load_recovery_report(base: &Path) -> (Option<LastGood>, Option<String>) {
    match load_recovery_checked(&crate::basalt::personal_dir(), base) {
        Ok(v) => (v, None),
        Err(e) => (None, Some(e)),
    }
}
