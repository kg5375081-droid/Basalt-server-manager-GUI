// ================== v1.2 2단계: 사양 감지 + 사전 검사 + 목적별 추천 ==================
// 순수 로직(parse_manual / recommend / for_goal)은 테스트 가능. 감지(detect)는
// kernel32/ntdll/nvml FFI만 사용(신규 패키지 없음) — 실패 항목은 0이 아니라 '확인 불가'.
//
// 근거 (읽기 전용 문서. 값이 바뀌면 이 표와 문구를 문서 기준으로 갱신한다):
//   D:\Basalt\docs\models\models.json      — 모델별 maxGpus·input·maxContext·expertsInRam
//   D:\Basalt\docs\configuration\gpus.md   — 주 카드는 Blackwell(sm_120) 필수, 이후 카드도
//                                            sm_120(예외: -DPEER_ADA=ON 빌드의 peer sm_89),
//                                            모델별 peer/split 카드 한도, tensor는 예약명,
//                                            3장 이상은 커뮤니티 검증 수준
//   D:\Basalt\docs\platforms.md            — Windows x64 + sm_120 필수, 드라이버 R580 이상,
//                                            CUDA 13 런타임이 PATH에 없으면 0xC0000135 종료
//   presets/README.txt                     — RAM 미지정은 요구량 미판정, 설계안은 검증 전
//
// 안전 원칙: 총 VRAM 단순 합산 금지(카드별 요구량↔실제 용량 짝짓기). 근거 없는 속도·
// 최소사양·성공 보장 문구 금지. 근거가 모순되면 보수적으로 제한·안내한다.

use crate::presets::{Preset, KIND_DOC, KIND_NOW, KIND_PERSONAL};
use std::ffi::c_void;

// ---------------- 사양 표현 ----------------

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: Option<String>,
    pub cc: Option<(u32, u32)>, // (major, minor) — None = 아키텍처 확인 불가
    pub total_gib: Option<f64>,
    pub free_gib: Option<f64>, // 참고용(닫지 않은 프로그램이 있으면 줄어듦)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Auto,   // 이 PC 자동 감지
    Manual, // 다른 PC용 수동 입력 — 이 PC에 절대 자동 적용하지 않는다
}

#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub source: Source,
    pub cards: Vec<Card>, // 목록 순서 = GPU 순서(주 카드가 첫 번째, docs/configuration/gpus.md)
    pub ram_total_gib: Option<f64>,
    pub ram_free_gib: Option<f64>,
    pub driver: Option<String>,      // NVIDIA 드라이버 분기(예: "591.86")
    pub cuda_driver: Option<String>, // 드라이버가 지원하는 CUDA(NVML) — 설치 런타임과 별개
    pub cuda_runtime: Vec<String>,   // PATH에서 찾은 cudart/cublas DLL 파일명
    pub runtime_scanned: bool,       // 이 PC PATH를 실제로 스캔했는지(수동 사양은 false)
    pub threads: Option<usize>,
    pub cores: Option<usize>,
}

impl Spec {
    /// 아무것도 확인되지 않은 사양(감지 실패·수동 미입력) — 전부 '확인 불가'로 다룬다.
    pub fn unknown(source: Source) -> Spec {
        Spec {
            source,
            cards: Vec::new(),
            ram_total_gib: None,
            ram_free_gib: None,
            driver: None,
            cuda_driver: None,
            cuda_runtime: Vec::new(),
            runtime_scanned: false,
            threads: None,
            cores: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Detect {
    pub spec: Spec, // source = Auto
    pub os: Option<String>,
    pub os_x64: Option<bool>,
    pub gpu_api: Option<String>, // "NVML" 또는 확인 불가(None)
    pub at: f64,
}

// ---------------- 모델 하드 제약표 (docs/models/models.json + docs/configuration/gpus.md) ----------------
// max_gpus는 models.json 기준. running.md 등에 다중 카드 예시가 있어도 models.json이
// maxGpus:1이면 보수적으로 단일 카드만 허용한다(TASK: 근거가 모순되면 보수적으로 안내).

pub struct ModelCap {
    pub family: &'static str,
    pub max_gpus: usize,
    pub peer_cards: usize, // 0 = peer 미지원
    pub split_cards: usize,
    pub image: bool, // input에 image 포함
    pub experts_in_ram: bool,
    pub sm89_peer: bool, // -DPEER_ADA=ON 빌드에서 peer sm_89 허용(공식 패키지 아님)
    pub max_ctx_k: u64, // docs maxContext (K 단위)
}

pub const MODEL_CAPS: &[ModelCap] = &[
    ModelCap { family: "Qwen3.8-Flash-Next", max_gpus: 8, peer_cards: 4, split_cards: 8, image: true, experts_in_ram: true, sm89_peer: true, max_ctx_k: 256 },
    ModelCap { family: "DeepSeek-V4.1-Flash", max_gpus: 5, peer_cards: 5, split_cards: 2, image: true, experts_in_ram: true, sm89_peer: true, max_ctx_k: 1024 },
    ModelCap { family: "Qwen3.8-27B", max_gpus: 8, peer_cards: 2, split_cards: 8, image: true, experts_in_ram: false, sm89_peer: false, max_ctx_k: 256 },
    ModelCap { family: "Qwen4-35B-A3B", max_gpus: 1, peer_cards: 0, split_cards: 0, image: true, experts_in_ram: true, sm89_peer: false, max_ctx_k: 1024 },
    ModelCap { family: "Qwen3.6-35B-A3B", max_gpus: 1, peer_cards: 0, split_cards: 0, image: true, experts_in_ram: false, sm89_peer: false, max_ctx_k: 256 },
    ModelCap { family: "Hy4-flash", max_gpus: 4, peer_cards: 4, split_cards: 2, image: true, experts_in_ram: true, sm89_peer: true, max_ctx_k: 1024 },
    ModelCap { family: "Inkling-2-Mini", max_gpus: 2, peer_cards: 2, split_cards: 2, image: true, experts_in_ram: true, sm89_peer: false, max_ctx_k: 1024 },
    ModelCap { family: "ERNIE-5.5-Flash", max_gpus: 4, peer_cards: 4, split_cards: 2, image: false, experts_in_ram: true, sm89_peer: false, max_ctx_k: 1024 },
    ModelCap { family: "Gemma-4-26B-A4B", max_gpus: 1, peer_cards: 0, split_cards: 0, image: true, experts_in_ram: true, sm89_peer: false, max_ctx_k: 256 },
    ModelCap { family: "Gemma-4-31B", max_gpus: 1, peer_cards: 0, split_cards: 0, image: true, experts_in_ram: false, sm89_peer: false, max_ctx_k: 256 },
    ModelCap { family: "Gemma-4-12B", max_gpus: 1, peer_cards: 0, split_cards: 0, image: false, experts_in_ram: false, sm89_peer: false, max_ctx_k: 256 },
    ModelCap { family: "GLM-5.3-Flash", max_gpus: 2, peer_cards: 2, split_cards: 0, image: false, experts_in_ram: true, sm89_peer: true, max_ctx_k: 1024 },
];

pub fn cap_for(family: &str) -> Option<&'static ModelCap> {
    MODEL_CAPS.iter().find(|c| c.family == family)
}

// ---------------- 사전 검사·추천 ----------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Ok,    // 확인된 근거상 호환
    Warn,  // 후보이긴 하나 확인이 필요한 조건이 있음
    No,    // 근거상 제외
}

#[derive(Clone, Debug)]
pub struct Verdict {
    pub fit: Fit,
    pub reasons: Vec<String>, // 제외 사유(block) + 확인 필요 조건(warn) 순
}

fn arch_label(cc: (u32, u32)) -> String {
    format!("sm_{}{}", cc.0, cc.1)
}

/// 드라이버 분기 번호 추출 ("591.86"→591). 실패 시 None.
fn driver_branch(d: &str) -> Option<u32> {
    let digits: String = d.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

/// 프리셋 1건 → 판정. 근거 없는 최소사양·속도는 만들지 않는다(카탈로그 설계치 인용만).
pub fn check_preset(p: &Preset, spec: &Spec) -> Verdict {
    let mut block: Vec<String> = Vec::new();
    let mut warn: Vec<String> = Vec::new();

    if spec.source == Source::Manual {
        warn.push("수동 입력 사양 기준 — 이 PC에서 검증되지 않았고 이 PC 설정에 자동 적용되지 않습니다".into());
    }

    let cap = cap_for(&p.family);
    match cap {
        None => block.push(format!(
            "미확인 모델 — '{}'가 docs/models/models.json에 없어 호환 근거를 판단할 수 없습니다(보수적 제외)",
            if p.family.is_empty() { "(패밀 없음)" } else { &p.family }
        )),
        Some(cap) => {
            // ---- 모드·카드 수 ----
            let need = p.gpus.len();
            if need == 0 {
                warn.push("프리셋에 GPU 요구량이 기록되지 않았어요 — 카드 적합성을 판단할 수 없습니다(변형 팩 확인 필요)".into());
            }
            match p.mode.as_str() {
                "single" => {
                    if need > 1 {
                        block.push(format!("구성 불일치(변형 팩): mode는 single인데 GPU 요구 {}장입니다", need));
                    }
                }
                "peer" | "split" => {
                    let is_peer = p.mode == "peer";
                    let limit = if is_peer { cap.peer_cards } else { cap.split_cards };
                    let kind = if is_peer { "peer" } else { "split" };
                    if limit == 0 {
                        block.push(format!("이 모델은 {kind} 모드를 지원하지 않습니다(docs/configuration/gpus.md)"));
                    } else if need > limit {
                        block.push(format!("{kind}는 최대 {limit}장입니다(프리셋 요구 {need}장)"));
                    }
                    if need > cap.max_gpus {
                        block.push(format!("문서는 이 모델 최대 {}장까지 허용합니다(프리셋 요구 {need}장)", cap.max_gpus));
                    }
                    if need < 2 && need > 0 {
                        block.push(format!("GPU가 {need}장인데 mode={kind}입니다 — 단일 카드에서 gpu-mode는 시작 오류입니다"));
                    }
                    if need >= 3 {
                        warn.push("3장 이상 경로는 커뮤니티 검증 수준입니다(문서 검증 경로는 2장)".into());
                    }
                }
                other => block.push(format!(
                    "지원되지 않는 GPU 모드 '{other}' — tensor 등 예약·미실행 모드는 공식 패키지에서 동작하지 않습니다"
                )),
            }

            // ---- 카드별 VRAM(총합 합산 금지) + 아키텍처 ----
            if need > 0 {
                if spec.cards.is_empty() {
                    warn.push("GPU 확인 불가 — 카드별 VRAM·아키텍처를 판단할 수 없습니다(수동 입력 이용)".into());
                } else if spec.cards.len() < need {
                    block.push(format!("GPU가 {}장 필요하지만 사양에 {}장만 있습니다", need, spec.cards.len()));
                } else {
                    // 주 카드: 목록 순서에서 첫 sm_120 카드. 없으면 첫 카드를 주 카드로 보되 판정.
                    let main_idx = spec
                        .cards
                        .iter()
                        .position(|c| c.cc == Some((12, 0)))
                        .unwrap_or(0);
                    let main = &spec.cards[main_idx];
                    match main.cc {
                        Some((12, 0)) => {}
                        Some((12, 1)) => block.push("주 카드가 sm_121 — Arm64 빌드(RTX Spark) 전용이고 Windows x64 빌드는 거부합니다(docs/platforms.md)".into()),
                        Some(cc) => block.push(format!(
                            "주 카드는 Blackwell sm_120 필수 — 발견: {} ({})",
                            main.name.as_deref().unwrap_or("이름 확인 불가"), arch_label(cc)
                        )),
                        None => warn.push(format!(
                            "주 카드 '{}'의 아키텍처 확인 불가 — sm_120 조건을 보장할 수 없습니다",
                            main.name.as_deref().unwrap_or("이름 확인 불가")
                        )),
                    }
                    // 나머지 카드는 용량 큰 순으로 peer/split에 배정
                    let mut rest: Vec<&Card> =
                        spec.cards.iter().enumerate().filter(|(i, _)| *i != main_idx).map(|(_, c)| c).collect();
                    rest.sort_by(|a, b| {
                        b.total_gib.unwrap_or(-1.0).partial_cmp(&a.total_gib.unwrap_or(-1.0)).unwrap_or(std::cmp::Ordering::Equal)
                    });
                    // 주 카드 요구량(p.gpus[0]) ↔ 주 카드
                    if need >= 1 {
                        check_card_pair("주 카드", p.gpus[0], main, &mut block, &mut warn);
                    }
                    let req_rest = &p.gpus[1..];
                    if rest.len() < req_rest.len() {
                        block.push(format!("추가 카드 {}장이 부족합니다", req_rest.len() - rest.len()));
                    }
                    for (i, req) in req_rest.iter().enumerate() {
                        check_card_pair(&format!("{}번째 카드", i + 2), *req, rest[i], &mut block, &mut warn);
                        // 아키텍처: 이후 카드는 sm_120 필수(peer + 지원 모델만 sm_89 예외)
                        let card = rest[i];
                        match card.cc {
                            Some((12, 0)) => {}
                            Some((12, 1)) => block.push("이후 카드가 sm_121 — 아키텍처가 다른 카드 조합은 공식 빌드가 거부합니다(docs/configuration/gpus.md)".into()),
                            Some((8, 9)) => {
                                if p.mode == "peer" && cap.sm89_peer {
                                    warn.push("이후 카드가 sm_89(Ada) — peer 허용은 -DPEER_ADA=ON 직접 빌드 전용(공식 패키지는 거부). 직접 빌드 가정임을 확인하세요".into());
                                } else {
                                    block.push("공식 빌드는 이 모델·모드에서 sm_89 카드를 거부합니다(docs/configuration/gpus.md)".into());
                                }
                            }
                            Some(cc) => block.push(format!("이후 카드는 sm_120 필수 — 발견: {}", arch_label(cc))),
                            None => warn.push("이후 카드의 아키텍처 확인 불가 — 지원 여부를 단정할 수 없습니다".into()),
                        }
                    }
                }
            }

            // ---- 문맥·이미지 ----
            if p.ctx == 0 {
                warn.push("문맥 요구량 미지정 — 최대 문맥 조건을 판단할 수 없습니다".into());
            } else if p.ctx > cap.max_ctx_k {
                block.push(format!(
                    "모델 최대 문맥 초과 — 프리셋 {}K, 문서 기준 최대 {}K(docs/models/models.json)",
                    p.ctx, cap.max_ctx_k
                ));
            }
            if p.img && !cap.image {
                block.push("문서는 이 모델 입력을 텍스트로만 안내합니다 — 이미지 프리셋과 모순(보수적 제외)".into());
            }
            if p.parallel >= 2 {
                warn.push(format!("동시 요청 {} 설정 — 처리량은 Windows에서 미측정입니다", p.parallel));
            }

            // ---- RAM ----
            match p.ram {
                None => warn.push(format!(
                    "RAM 미지정 — 요구량 미확정입니다{}(README: 미지정은 요구 없음이 아님)",
                    if cap.experts_in_ram { " · 이 모델은 전문가 가중치를 RAM에 올리는 형태라 RAM 여유가 특히 중요합니다" } else { "" }
                )),
                Some(r) => match spec.ram_total_gib {
                    None => warn.push(format!("RAM 확인 불가 — 요구량 {} GiB를 판단할 수 없습니다", r)),
                    Some(t) => {
                        if t + 0.01 < r as f64 {
                            block.push(format!("RAM 부족 — 요구 {} GiB, 사양 {:.0} GiB", r, t));
                        } else if (t - r as f64) < 8.0 {
                            warn.push(format!("RAM 여유가 8 GiB 미만입니다(요구 {} GiB / 사양 {:.0} GiB) — 다른 프로그램을 닫는 것이 안전합니다", r, t));
                        }
                    }
                },
            }
        }
    }

    // ---- 드라이버 / CUDA (모델과 무관한 플랫폼 조건, docs/platforms.md) ----
    match spec.driver.as_deref() {
        None => warn.push("드라이버 버전 확인 불가 — R580 이상 조건을 판단할 수 없습니다".into()),
        Some(d) => match driver_branch(d) {
            None => warn.push(format!("드라이버 버전 '{}'에서 분기 번호를 읽을 수 없습니다 — R580 이상 조건 확인 필요", d)),
            Some(b) if b < 580 => block.push(format!("드라이버 R580 이상 필요(docs/platforms.md) — 발견: {}", d)),
            Some(_) => {}
        },
    }
    if spec.runtime_scanned && spec.cuda_runtime.iter().all(|f| !f.starts_with("cudart64_13")) {
        if spec.cuda_runtime.iter().any(|f| f.starts_with("cudart64_12")) {
            warn.push("PATH에서 CUDA 12 런타임만 발견 — Basalt 0.7은 CUDA 13 런타임이 필요합니다(없으면 0xC0000135로 종료)".into());
        } else {
            warn.push("PATH에서 CUDA 13 런타임(cudart64_13·cublas64_13) 발견 실패 — 없으면 엔진이 0xC0000135로 종료합니다".into());
        }
    }
    if let Some(t) = spec.threads {
        if t < 8 {
            warn.push(format!("CPU 논리 스레드 {}개 — 문서에 최소 사양은 없지만 전문가 캐시·전처리에서 여유가 적을 수 있습니다(참고용)", t));
        }
    }
    if p.kind == KIND_NOW {
        warn.push("내장 '현재 설정'은 작성 당시 스냅샷입니다 — 실제 현재 설정과 다를 수 있어요".into());
    }

    let fit = if !block.is_empty() {
        Fit::No
    } else if !warn.is_empty() {
        Fit::Warn
    } else {
        Fit::Ok
    };
    let mut reasons = block;
    reasons.extend(warn);
    Verdict { fit, reasons }
}

/// 카드 1장 ↔ 요구량 GiB. 총합 합산 금지 — 이 카드 실제 용량과 직접 비교만 한다.
fn check_card_pair(label: &str, req_gib: u64, card: &Card, block: &mut Vec<String>, warn: &mut Vec<String>) {
    match card.total_gib {
        None => warn.push(format!("{} VRAM 확인 불가 — 요구 {} GiB 판단 불가", label, req_gib)),
        Some(t) => {
            if t + 0.01 < req_gib as f64 {
                block.push(format!(
                    "{} VRAM 부족 — 요구 {} GiB, 실제 {:.0} GiB{}",
                    label, req_gib, t,
                    card.name.as_deref().map(|n| format!(" ({n})")).unwrap_or_default()
                ));
            } else if let Some(f) = card.free_gib {
                if f + 0.01 < req_gib as f64 {
                    warn.push(format!("{} 현재 여유 VRAM {:.1} GiB가 설계치 {} GiB보다 적습니다 — GPU 사용 프로그램을 종료하세요", label, f, req_gib));
                }
            }
        }
    }
}

pub fn recommend(spec: &Spec, presets: &[Preset]) -> Vec<Verdict> {
    presets.iter().map(|p| check_preset(p, spec)).collect()
}

// ---------------- 목적별 정렬 ----------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    All,
    Save,
    Speed,
    Quality,
    LongCtx,
    Coding,
    Image,
    Parallel,
}

pub const GOALS: &[(&str, Goal)] = &[
    ("전체", Goal::All),
    ("메모리 절약", Goal::Save),
    ("속도", Goal::Speed),
    ("품질", Goal::Quality),
    ("긴 문맥", Goal::LongCtx),
    ("코딩", Goal::Coding),
    ("이미지", Goal::Image),
    ("동시 요청", Goal::Parallel),
];

/// 목적별 안내에 붙이는 불확실성 고지(TASK: 추정치에는 근거와 불확실성 표시).
pub const fn goal_note(g: Goal) -> &'static str {
    match g {
        Goal::All => "후보와 제외 사유는 카탈로그 설계치·docs 하드 제약 기준이며 실행 성공을 보장하지 않습니다.",
        Goal::Save => "메모리 수치는 카탈로그 설계 목표치이며 실측이 아닙니다.",
        Goal::Speed => "속도는 Windows에서 측정되지 않았습니다(docs/models/index.md) — 이 순서는 속도 보장이 아닙니다.",
        Goal::Quality => "품질 점수는 측정되지 않았습니다 — 양자화·문맥 설정 기준의 잠정 안내입니다.",
        Goal::LongCtx => "실제 장문 안정성·속성은 미검증입니다(최대 문맥은 문서 기준 하드 제약만 검사).",
        Goal::Coding => "작업 품질은 미측정입니다 — 용도 태그와 문맥·양자화 설정 기준입니다.",
        Goal::Image => "비전 입력은 실제 사용 확인이 필요합니다(문서는 입력 지원 여부만 안내).",
        Goal::Parallel => "동시 요청 처리량은 미측정입니다.",
    }
}

fn goal_match(p: &Preset, g: Goal) -> bool {
    match g {
        Goal::All => true,
        Goal::Save => p.title == "메모리 절약",
        Goal::Speed => ["짧은 대화", "첫 실행", "일반 대화"].contains(&p.title.as_str()),
        Goal::Quality => p.kv == "fp16" || p.title == "고정밀 가중치",
        Goal::LongCtx => ["장문", "최대 문맥"].contains(&p.title.as_str()) || p.ctx >= 128,
        Goal::Coding => p.title == "코딩",
        Goal::Image => p.img,
        Goal::Parallel => p.title == "동시 요청" || p.parallel >= 2,
    }
}

fn kv_rank(kv: &str) -> i64 {
    match kv {
        "fp16" => 4,
        "fp8" => 3,
        "int8" | "자동" => 2,
        "nvfp4" | "q4_0" => 1,
        _ => 0,
    }
}

fn kind_rank(p: &Preset) -> i64 {
    match p.kind.as_str() {
        KIND_NOW => 0,
        KIND_DOC => 1,
        KIND_PERSONAL => 2,
        _ => 3,
    }
}

fn goal_tie(p: &Preset, g: Goal, idx: usize) -> i64 {
    match g {
        Goal::All => kind_rank(p) * 1000 + idx as i64,
        Goal::Save => p.gpus.first().copied().unwrap_or(999) as i64 * 10_000 + p.ctx as i64,
        Goal::Speed => p.ctx as i64,
        Goal::Quality => -(kv_rank(&p.kv) * 100_000 + p.ctx as i64),
        Goal::LongCtx | Goal::Coding | Goal::Image => -(p.ctx as i64),
        Goal::Parallel => -(p.parallel as i64 * 1_000 + p.ctx as i64),
    }
}

/// 제외(No)를 제외한 후보를 목적 순으로 정렬. (프리셋, 판정) 쌍을 최대 limit개.
pub fn for_goal<'a>(verdicts: &'a [Verdict], presets: &'a [Preset], g: Goal, limit: usize) -> Vec<(&'a Preset, &'a Verdict)> {
    let mut rows: Vec<(bool, u8, i64, usize)> = Vec::new();
    for (i, (p, v)) in presets.iter().zip(verdicts.iter()).enumerate() {
        if v.fit == Fit::No {
            continue;
        }
        rows.push((goal_match(p, g), if v.fit == Fit::Ok { 0 } else { 1 }, goal_tie(p, g, i), i));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    rows.into_iter().take(limit).map(|(_, _, _, i)| (&presets[i], &verdicts[i])).collect()
}

/// 추천 행의 근거 요약(카탈로그 설계치 인용만 — 발명한 최소사양·속도 금지).
pub fn why(p: &Preset) -> String {
    let gpus = if p.gpus.is_empty() {
        "미기록".to_string()
    } else {
        p.gpus.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(" + ")
    };
    format!(
        "요구 {} GiB · {} · 문맥 {}K · KV {} · RAM {}",
        gpus,
        p.mode,
        if p.ctx > 0 { p.ctx.to_string() } else { "미지정".into() },
        if p.kv.is_empty() { "표준" } else { &p.kv },
        p.ram.map(|r| format!("{r} GiB")).unwrap_or_else(|| "미지정".into())
    )
}

// ---------------- 수동 사양 입력 ----------------

/// "32, 16" 또는 "RTX 5090=32, 4060 Ti=16" 형태의 카드 목록 → Spec.
/// arch_mode: 0=Blackwell sm_120 가정, 1=Ada sm_89, 2=확인 불가(모든 카드에 동일 적용).
pub fn parse_manual(gpus: &str, ram: &str, driver: &str, arch_mode: usize) -> Result<Spec, String> {
    parse_manual_cc(gpus, ram, driver, match arch_mode {
        0 => Some((12, 0)),
        1 => Some((8, 9)),
        _ => None,
    })
}

pub fn parse_manual_cc(gpus: &str, ram: &str, driver: &str, cc: Option<(u32, u32)>) -> Result<Spec, String> {
    let mut cards = Vec::new();
    for raw in gpus.split([',', '+', ';', '\n']) {
        let tok = raw.trim();
        if tok.is_empty() {
            continue;
        }
        let (name, num) = match tok.split_once('=') {
            Some((n, v)) => (Some(n.trim().to_string()), v.trim()),
            None => (None, tok),
        };
        let gib: f64 = num
            .parse()
            .map_err(|_| format!("VRAM 값을 읽을 수 없어요: '{tok}' (예: 32, 16 또는 RTX 5090=32)"))?;
        if !(0.5..=2048.0).contains(&gib) {
            return Err(format!("VRAM이 비정상적입니다: {gib} GiB"));
        }
        cards.push(Card { name, cc, total_gib: Some(gib), free_gib: None });
    }
    let ram_t = ram.trim();
    let ram_total_gib = if ram_t.is_empty() {
        None
    } else {
        Some(ram_t.parse::<f64>().map_err(|_| "RAM을 읽을 수 없어요 (GiB 숫자, 예: 64)".to_string())?)
    };
    Ok(Spec {
        source: Source::Manual,
        cards,
        ram_total_gib,
        ram_free_gib: None,
        driver: if driver.trim().is_empty() { None } else { Some(driver.trim().to_string()) },
        cuda_driver: None,
        cuda_runtime: Vec::new(),
        runtime_scanned: false, // 다른 PC를 이 PC PATH로 검사하지 않는다
        threads: None,
        cores: None,
    })
}

// ---------------- 자동 감지 (FFI) ----------------

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

struct Nvml {
    init: Option<unsafe extern "system" fn() -> i32>,
    device_count: Option<unsafe extern "system" fn(*mut u32) -> i32>,
    handle_by_index: Option<unsafe extern "system" fn(u32, *mut *mut c_void) -> i32>,
    get_name: Option<unsafe extern "system" fn(*mut c_void, *mut u8, u32) -> i32>,
    get_cc: Option<unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32>,
    get_mem: Option<unsafe extern "system" fn(*mut c_void, *mut NvmlMemory) -> i32>,
    driver_version: Option<unsafe extern "system" fn(*mut u8, u32) -> i32>,
    cuda_version: Option<unsafe extern "system" fn(*mut i32) -> i32>,
}

const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0400;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

unsafe fn sym(h: *mut c_void, name: &str) -> Option<usize> {
    let cname = std::ffi::CString::new(name).ok()?;
    let p = GetProcAddress(h, cname.as_ptr());
    if p.is_null() {
        None
    } else {
        Some(p as usize)
    }
}

unsafe fn fn_of<F: Copy>(h: *mut c_void, name: &str) -> Option<F> {
    let addr = sym(h, name)?;
    // Win64: 함수 포인터와 크기는 같은 크기(포인터). NVML은 system(cdecl) 호출.
    Some(std::mem::transmute_copy::<usize, F>(&addr))
}

unsafe fn load_nvml() -> Option<Nvml> {
    let wide: Vec<u16> = "nvml.dll\x00".encode_utf16().collect();
    let h = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    if h.is_null() {
        return None;
    }
    Some(Nvml {
        init: fn_of(h, "nvmlInit_v2"),
        device_count: fn_of(h, "nvmlDeviceGetCount_v2"),
        handle_by_index: fn_of(h, "nvmlDeviceGetHandleByIndex_v2"),
        get_name: fn_of(h, "nvmlDeviceGetName"),
        get_cc: fn_of(h, "nvmlDeviceGetComputeCapability"),
        get_mem: fn_of(h, "nvmlDeviceGetMemoryInfo"),
        driver_version: fn_of(h, "nvmlSystemGetDriverVersion"),
        cuda_version: fn_of::<unsafe extern "system" fn(*mut i32) -> i32>(h, "nvmlSystemGetCudaDriverVersion_v2")
            .or_else(|| fn_of(h, "nvmlSystemGetCudaDriverVersion")),
    })
}

fn read_cstr(buf: &[u8]) -> Option<String> {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = std::str::from_utf8(&buf[..end]).ok()?;
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// PATH에서 CUDA 런타임 DLL 존재 확인 (파일명만 반환. 실행·로드하지 않는다).
fn scan_cuda_runtime() -> Vec<String> {
    const NAMES: [&str; 4] = ["cudart64_13.dll", "cublas64_13.dll", "cudart64_12.dll", "cublas64_12.dll"];
    let mut out = Vec::new();
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for n in NAMES {
                if !out.iter().any(|f| f == n) && dir.join(n).is_file() {
                    out.push(n.to_string());
                }
            }
        }
    }
    out
}

/// GPU/드라이버/CUDA/OS/코어/RAM 감지. 실패 항목은 None('확인 불가')으로 남긴다.
/// NVML 조회는 드라이버 상태 읽기만 한다 — 엔진 기동·모델 로드·벤치마크가 아니다.
pub fn detect() -> Detect {
    let mut spec = Spec::unknown(Source::Auto);
    spec.runtime_scanned = true;
    spec.cuda_runtime = scan_cuda_runtime();

    let nvml = unsafe { load_nvml() };
    let gpu_api = if nvml.is_some() { Some("NVML".to_string()) } else { None };
    if let Some(n) = nvml {
        let ok = unsafe { n.init.map_or(1, |f| f()) == 0 };
        if ok {
            let mut count: u32 = 0;
            if let Some(f) = n.device_count {
                if unsafe { f(&mut count) } == 0 {
                    for i in 0..count.min(16) {
                        let mut h: *mut c_void = std::ptr::null_mut();
                        if n.handle_by_index.map_or(true, |f| unsafe { f(i, &mut h) } != 0) {
                            continue;
                        }
                        let name = n.get_name.and_then(|f| {
                            let mut buf = [0u8; 128];
                            if unsafe { f(h, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                                read_cstr(&buf)
                            } else {
                                None
                            }
                        });
                        let cc = n.get_cc.and_then(|f| {
                            let (mut a, mut b) = (0i32, 0i32);
                            if unsafe { f(h, &mut a, &mut b) } == 0 && a > 0 {
                                Some((a as u32, b.max(0) as u32))
                            } else {
                                None
                            }
                        });
                        let mem = n.get_mem.and_then(|f| {
                            let mut m: NvmlMemory = unsafe { std::mem::zeroed() };
                            if unsafe { f(h, &mut m) } == 0 && m.total > 0 {
                                Some(m)
                            } else {
                                None
                            }
                        });
                        spec.cards.push(Card {
                            name,
                            cc,
                            total_gib: mem.map(|m| m.total as f64 / (1024.0f64).powi(3)),
                            free_gib: mem.map(|m| m.free as f64 / (1024.0f64).powi(3)),
                        });
                    }
                }
            }
            spec.driver = n.driver_version.and_then(|f| {
                let mut buf = [0u8; 80];
                if unsafe { f(buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                    read_cstr(&buf)
                } else {
                    None
                }
            });
            spec.cuda_driver = n.cuda_version.and_then(|f| {
                let mut v = 0i32;
                if unsafe { f(&mut v) } == 0 && v > 0 {
                    Some(format!("{}.{:02}", v / 1000, (v / 10) % 100))
                } else {
                    None
                }
            });
        }
    }

    spec.ram_total_gib = crate::win::memory().map(|(t, _)| t / (1024.0f64).powi(3));
    spec.ram_free_gib = crate::win::memory().map(|(_, f)| f / (1024.0f64).powi(3));
    let (cores, threads) = crate::win::cpu_topology();
    spec.cores = cores;
    spec.threads = threads;

    let (os, os_x64) = match crate::win::os_info() {
        Some((label, x64)) => (Some(label), Some(x64)),
        None => (None, None),
    };

    Detect { spec, os, os_x64, gpu_api, at: crate::win::now_unix() }
}

// ---------------- 표시 헬퍼 ----------------

pub fn card_line(c: &Card) -> String {
    let name = c.name.as_deref().unwrap_or("이름 확인 불가");
    let arch = c.cc.map(arch_label).unwrap_or_else(|| "아키텍처 확인 불가".into());
    let total = c.total_gib.map(|t| format!("{t:.0} GiB")).unwrap_or_else(|| "VRAM 확인 불가".into());
    let free = c.free_gib.map(|f| format!(" (여유 {f:.1})")).unwrap_or_default();
    format!("{name} · {arch} · {total}{free}")
}
