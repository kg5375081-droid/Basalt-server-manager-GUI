//! v1.3.0 P1: `/v1/status`·`/slots` 응답을 화면용 스냅샷으로 해석한다.
//!
//! 설계 규칙 (카드 §3):
//! - 포트가 열렸다는 사실만으로 준비 완료로 표시하지 않는다(Phase::Waking).
//! - `load`는 존재하는 값(kind/percent/gib)만 표시한다.
//! - 진행률·속도는 "증가하는 표본이 충분할 때"(3개 이상, 5초 이상 간격)만 계산한다.
//! - 슬롯은 요청 처리 중/유휴를 구분하고, 슬롯별 비율을 따로 계산한다(합산 금지).
//! - 잔여량 = max(0, n_ctx - ctx_used). 한도 0·값 누락·권한 없음은 계산 생략 + 사유.
//! - 프롬프트 본문·인증 정보는 이 모듈로 절대 흐르지 않는다(수치와 상태만).

use serde_json::Value;

/// 서버 준비 단계. 포트 리스너 유무와 HTTP 응답을 구분한다.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// 리스너 없음
    Stopped,
    /// 포트는 열렸는데 /v1/status가 아직 응답하지 않음 — 준비 완료로 보지 않음
    Waking,
    /// 응답은 왔으나 service 확인 전
    Handshake,
    /// 로딩 중 (가중치 또는 절전 해제)
    Loading {
        kind: Option<String>,
        percent: Option<f64>,
        gib: Option<f64>,
    },
    /// 추론 준비 완료
    Ready,
    /// 절전 상태
    Asleep,
    /// 응답했지만 모델 미탑재
    WaitingModel,
}

impl Phase {
    pub fn label(&self) -> String {
        match self {
            Phase::Stopped => "중지됨".into(),
            Phase::Waking => "포트 열림 · 응답 대기".into(),
            Phase::Handshake => "서비스 응답 확인 중".into(),
            Phase::Loading { kind: Some(k), .. } if k == "wake" => "절전 해제 중".into(),
            Phase::Loading { .. } => "모델 로딩 중".into(),
            Phase::Ready => "준비 완료".into(),
            Phase::Asleep => "절전 중".into(),
            Phase::WaitingModel => "실행 중 · 모델 대기".into(),
        }
    }
    pub fn is_ready(&self) -> bool {
        matches!(self, Phase::Ready)
    }
}

#[derive(Clone, Debug)]
pub struct Machine {
    pub gpu_name: Option<String>,
    pub gpu_util: Option<f64>,
    pub gpu_used_mib: Option<f64>,
    pub gpu_total_mib: Option<f64>,
    pub gpu_temp: Option<f64>,
    pub gpu_power: Option<f64>,
    pub ram_used: Option<f64>,
    pub ram_total: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Snap {
    pub phase: Phase,
    pub model: String,
    pub uptime_s: Option<f64>,
    pub running: Option<u64>,
    pub queued: Option<u64>,
    pub last_prompt_tok_s: Option<f64>,
    pub last_gen_tok_s: Option<f64>,
    pub last_at: Option<f64>,
    pub machine: Option<Machine>,
    pub ctx_native: Option<u64>,
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

/// `GET /v1/status` JSON 본문 → Snap. 없는 필드는 None으로 둔다(엔진 버전차 내성).
/// 폴러는 이미 파싱된 Value를 받는 parse_status_value를 쓰고, 이 문자열 진입점은
/// 테스트 전용이다 — 실행 파일에서 호출자를 만들 의도가 없으면 이 표기를 유지할 것.
#[cfg(test)]
pub fn parse_status(body: &str, listener_up: bool) -> Snap {
    match serde_json::from_str::<Value>(body) {
        Ok(v) => parse_status_value(&v, listener_up),
        Err(_) => Snap {
            phase: if listener_up { Phase::Waking } else { Phase::Stopped },
            model: String::new(),
            uptime_s: None,
            running: None,
            queued: None,
            last_prompt_tok_s: None,
            last_gen_tok_s: None,
            last_at: None,
            machine: None,
            ctx_native: None,
        },
    }
}

/// 이미 파싱된 `/v1/status` 객체 → Snap (GUI 폴러는 Value로 받는다).
pub fn parse_status_value(v: &Value, listener_up: bool) -> Snap {
    let phase = if v.get("service").and_then(Value::as_str) != Some("basalt") {
        if listener_up {
            Phase::Handshake
        } else {
            Phase::Stopped
        }
    } else if v["loading"].as_bool().unwrap_or(false) {
        let load = &v["load"];
        Phase::Loading {
            kind: load.get("kind").and_then(Value::as_str).map(str::to_owned),
            percent: num(load, "percent"),
            gib: num(load, "gib"),
        }
    } else if v["asleep"].as_bool().unwrap_or(false) {
        Phase::Asleep
    } else if v["loaded"].as_bool().unwrap_or(false) {
        Phase::Ready
    } else {
        Phase::WaitingModel
    };
    let machine = v.get("machine").map(|m| Machine {
        gpu_name: m["gpu"]
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        gpu_util: num(&m["gpu"], "util_pct"),
        gpu_used_mib: num(&m["gpu"], "used_mib"),
        gpu_total_mib: num(&m["gpu"], "total_mib"),
        gpu_temp: num(&m["gpu"], "temp_c"),
        gpu_power: num(&m["gpu"], "power_w"),
        ram_used: num(&m["ram"], "used_gib"),
        ram_total: num(&m["ram"], "total_gib"),
    });
    Snap {
        phase,
        model: v["model"].as_str().unwrap_or("").to_owned(),
        // 엔진 키는 uptime_s (v1.2.x에서 uptime_secs로 읽어 항상 None이던 결함)
        uptime_s: num(&v, "uptime_s"),
        running: v["concurrency"]["running"].as_u64(),
        queued: v["concurrency"]["queued"].as_u64(),
        last_prompt_tok_s: num(&v["last_timings"], "prompt_per_second"),
        last_gen_tok_s: num(&v["last_timings"], "predicted_per_second"),
        last_at: num(&v["last_timings"], "at"),
        machine,
        ctx_native: v["context"]["native"].as_u64(),
    }
}

/// 진행률 표본 (초, 백분율). 증가하는 표본이 충분할 때만 속도를 내준다.
#[derive(Default)]
pub struct LoadTrace {
    samples: std::collections::VecDeque<(f64, f64)>,
}

impl LoadTrace {
    pub fn push(&mut self, now: f64, percent: Option<f64>) -> Option<(f64, Option<f64>)> {
        match percent {
            None => None,
            Some(p) => {
                self.samples.push_back((now, p));
                while self.samples.len() > 40 {
                    self.samples.pop_front();
                }
                let (t0, p0) = *self.samples.front()?;
                let span = now - t0;
                // 증가하는 표본이 충분할 때만: 3개 이상 + 5초 이상 + 순증가
                if self.samples.len() < 3 || span < 5.0 || p0 >= p {
                    return Some((p, None));
                }
                let rate = (p - p0) / span; // %/초
                if rate <= 0.0 {
                    return Some((p, None));
                }
                Some((p, Some((100.0 - p) / rate)))
            }
        }
    }
    pub fn reset(&mut self) {
        self.samples.clear();
    }
}

/// 60초 자원 추이(메모리 전용, 저장하지 않음).
pub struct Trend {
    pub pts: std::collections::VecDeque<(f64, f64)>,
}

impl Default for Trend {
    fn default() -> Self {
        Self {
            pts: std::collections::VecDeque::new(),
        }
    }
}

impl Trend {
    pub fn push(&mut self, now: f64, value: f64) {
        self.pts.push_back((now, value));
        while let Some(&(t, _)) = self.pts.front() {
            if now - t > 60.0 {
                self.pts.pop_front();
            } else {
                break;
            }
        }
    }
    pub fn reset(&mut self) {
        self.pts.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Warn {
    Ok,
    Watch,
    Near,
    Over,
}

impl Warn {
    pub fn color(&self) -> u32 {
        match self {
            Warn::Ok => super::pal().green,
            Warn::Watch => super::pal().amber,
            Warn::Near | Warn::Over => super::pal().red,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Warn::Ok => "",
            Warn::Watch => "주의",
            Warn::Near => "한도 임박",
            Warn::Over => "초과",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Slot {
    pub id: u64,
    pub n_ctx: u64,
    /// rc2 P1-1카드: 응답에 필드가 없으면 None("수신되지 않음"). 0과 구분하지
    /// 않으면 누락이 "0토큰 사용"으로 계산되어 잔여량이 한도 전체로 부풀려진다.
    pub ctx_used: Option<u64>,
    pub processing: bool,
    // 엔진 원문 상태 문자열(idle/processing/…). UI는 처리중/유휴로 축약해 쓰지만
    // 진단 확장을 위해 파싱은 유지한다 — 제거하지 말 것.
    #[allow(dead_code)]
    pub state: String,
}

impl Slot {
    /// 한도 0/누락이면 비율 계산 생략(None). 사용량 미수신도 계산하지 않는다.
    pub fn pct(&self) -> Option<f64> {
        match (self.n_ctx, self.ctx_used) {
            (0, _) => None,
            (_, None) => None,
            (n, Some(u)) => Some(u as f64 * 100.0 / n as f64),
        }
    }
    pub fn remaining(&self) -> Option<u64> {
        match (self.n_ctx, self.ctx_used) {
            (0, _) => None,
            (_, None) => None,
            (n, Some(u)) => Some(n.saturating_sub(u)),
        }
    }
    /// 계산 생략 사유를 화면 고지용으로 구분한다 (0과 누락은 다른 문제다).
    pub fn missing_reason(&self) -> Option<&'static str> {
        if self.n_ctx == 0 {
            Some("한도 값 미수신")
        } else if self.ctx_used.is_none() {
            Some("사용량 미수신")
        } else {
            None
        }
    }
    /// 80%부터 주의, 95%부터 한도 임박(카드 제안 기준). 데이터 없으면 경고 없음.
    pub fn warn(&self) -> Warn {
        match self.pct() {
            None => Warn::Ok,
            Some(p) if p >= 100.0 => Warn::Over,
            Some(p) if p >= 95.0 => Warn::Near,
            Some(p) if p >= 80.0 => Warn::Watch,
            Some(_) => Warn::Ok,
        }
    }
}

/// `GET /slots` 배열 본문 → 슬롯 목록. 여러 슬롯을 한 요청으로 합산하지 않는다.
/// ctx_used 누락은 0으로 대체하지 않고 None으로 둔다 (수신되지 않음 구분).
pub fn parse_slots(body: &str) -> Result<Vec<Slot>, String> {
    let v: Vec<Value> = serde_json::from_str(body)
        .map_err(|_| "슬롯 응답 형식을 알아볼 수 없어요".to_owned())?;
    Ok(v.iter()
        .map(|s| Slot {
            id: s["id"].as_u64().unwrap_or(0),
            n_ctx: s["n_ctx"].as_u64().unwrap_or(0),
            ctx_used: s["ctx_used"].as_u64(),
            processing: s["is_processing"].as_bool().unwrap_or(false),
            state: s["state"].as_str().unwrap_or("").to_owned(),
        })
        .collect())
}

/// 컨텍스트 초과 로그(`ERR context_overflow prompt=N ... context=C`) → 한국어 안내.
/// 12-12 사례: 입력 132,805 > 한도 131,072 → "1,733토큰 많습니다…".
pub fn overflow_notice(line: &str) -> Option<String> {
    let after = line.split("context_overflow").nth(1)?;
    let grab = |key: &str| -> Option<u64> {
        let rest = after.split(key).nth(1)?;
        let rest = rest.strip_prefix('=').unwrap_or(rest); // 엔진 서식: prompt=N
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    };
    let prompt = grab("prompt")?;
    let ctx = grab("context")?;
    if prompt <= ctx {
        return None;
    }
    Some(format!(
        "입력이 한도보다 {}토큰 많습니다. 이전 대화를 줄이거나 새 대화를 시작하고 답변 공간을 확보하세요.",
        fmt_ko(prompt - ctx)
    ))
}

/// 천 단위 콤마(카드 문구 예시 준수).
pub fn fmt_ko(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 로그 줄에서 진단 항목(원인 + 권장 조치)을 뽑는다. 원본 로그 경로는 호출자가 붙인다.
/// 프롬프트·대화 본문·인증 정보는 스캔 대상이 아니다(줄 두개로 판정 패턴만 본다).
pub fn diagnose(lines: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    fn seen_title(out: &[(String, String)], t: &str) -> bool {
        out.iter().any(|(x, _)| x == t)
    }
    for line in lines.iter().rev().take(400) {
        let l = line.to_ascii_lowercase();
        if l.contains("context_overflow") && !seen_title(&out, "컨텍스트 초과") {
            let msg = overflow_notice(line).unwrap_or_else(|| {
                "요청이 컨텍스트 한도를 초과해 실패했어요. 이전 대화를 줄이거나 새 대화를 시작하세요.".into()
            });
            out.push((
                "컨텍스트 초과".into(),
                format!("{msg} (요청 크기는 도착 전에 알 수 없어 다음 요청의 성공은 보장하지 않아요.)"),
            ));
        } else if l.contains("ffmpeg") && (l.contains("[video] off") || l.contains("off,"))
            && !seen_title(&out, "FFmpeg 미검출")
        {
            out.push((
                "FFmpeg 미검출".into(),
                "이 서버는 영상 입력을 읽지 못해요(이미지 입력과 나머지는 정상). 영상 입력을 쓰려면 FFmpeg 설치 후 서버를 재시작하세요.".into(),
            ));
        } else if (l.contains("address already in use") || l.contains("only one usage of each socket address"))
            && !seen_title(&out, "포트 사용 중")
        {
            out.push((
                "포트 사용 중".into(),
                "지정 포트와 호스트를 이미 다른 프로그램이 사용 중이에요. 서버 설정에서 포트를 바꾸거나 기존 프로그램을 종료하세요.".into(),
            ));
        // 재검수(t_077b570a) P1: 검사 키가 출력 제목("Python 패키지 누락")과
        // 달라 seen_title이 영구 미히트 → 반복 줄마다 중복 출력됐다.
        // 검사 키와 표시 제목을 일치시킨다(아래 두 분기 전부).
        } else if l.contains("no module named") && !seen_title(&out, "Python 패키지 누락") {
            out.push((
                "Python 패키지 누락".into(),
                "엔진에 필요한 Python 패키지가 없어요. '필수 패키지 점검'으로 설치하거나 설치본의 venv를 확인하세요.".into(),
            ));
        } else if (l.contains("cannot run") || l.contains("no such file or directory"))
            && l.contains("python")
            && !seen_title(&out, "Python 실행 실패")
        {
            out.push((
                "Python 실행 실패".into(),
                "엔진 라운처가 Python을 찾지 못했어요. Basalt 설치 경로가 올바른지, venv가 삭제되지 않았는지 확인하세요.".into(),
            ));
        } else if (l.contains("out of memory") || l.contains("cuda out of memory"))
            && !seen_title(&out, "메모리 부족")
        {
            out.push((
                "메모리 부족".into(),
                "GPU/시스템 메모리가 부족해요. 컨텍스트를 줄이거나 다른 GPU 프로그램을 종료하고 재시작하세요.".into(),
            ));
        }
    }
    out
}

/// 가동 시간 초 → "3시간 12분" 같은 짧은 한국어.
pub fn fmt_uptime(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s < 60 {
        format!("{s}초")
    } else if s < 3600 {
        format!("{}분 {}초", s / 60, s % 60)
    } else {
        format!("{}시간 {}분", s / 3600, (s % 3600) / 60)
    }
}

/// 경과 시각(unix) → "1분 전" 같은 상대 시간.
pub fn fmt_age(now: f64, at: f64) -> String {
    let d = (now - at).max(0.0);
    if d < 5.0 {
        "방금".into()
    } else if d < 60.0 {
        format!("{}초 전", d as u64)
    } else if d < 3600.0 {
        format!("{}분 전", d as u64 / 60)
    } else {
        format!("{}시간 전", d as u64 / 3600)
    }
}
