//! v1.3.0 P0-b: 엔진과 같은 주석 규칙의 JSON 해석 (serve/util/config_json.py 기준).
//!
//! 엔진은 문자열 밖의 `//` 줄 주석을 읽는다. GUI의 불러오기·파손 판정·복원이
//! 일반 JSON으로 해석하면 주석 있는 정상 파일을 파손으로 오분류했다(전 릴리스 결함).
//! 세 경로는 반드시 이 모듈의 `parse_json()`을 통과시킬 것.
//!
//! 줄 수 보존 원칙: 주석 본문만 지우고 줄 바꿈은 남긴다 — 그래야 serde 줄 번호가
//! 원본 파일과 일치하고 "줄 N" 오류 안내가 정확하다.

use serde_json::Value;

/// 문자열 밖 `//` 주석을 제거한다. 문자열 안의 `//`(URL 등)와 이스케이프된
/// 따옴표(`\"`)는 건드리지 않는다. 개행은 그대로 유지해 줄 번호가 어긋나지 않는다.
pub fn strip_comments(src: &str) -> String {
    // ASCII만 상태 전이를 하므로 문자 단위 순회도 바이트와 동일하게 안전하고,
    // 비ASCII(한글)를 `as char`로 분해하는 사고가 없다.
    let mut out = String::with_capacity(src.len());
    let mut it = src.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = it.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push('"');
            continue;
        }
        if c == '/' && it.peek() == Some(&'/') {
            // 줄 끝까지 폐기 (개행 자체는 보존해 줄 번호를 지킨다)
            for n in it.by_ref() {
                if n == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// 원본에 문자열 밖 주석이 하나라도 있으면 true. 저장 시 주석 손실 안내의 근거.
pub fn has_comments(src: &str) -> bool {
    let mut it = src.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = it.next() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == '/' && it.peek() == Some(&'/') {
            return true;
        }
    }
    false
}

/// 주석을 제거한 뒤 해석한다. 실패 메시지는 원본 기준 "줄 N 열 M"을 포함한다.
pub fn parse_json(src: &str) -> Result<Value, String> {
    let stripped = strip_comments(src);
    serde_json::from_str::<Value>(stripped.trim_start_matches('\u{feff}')).map_err(|e| {
        // 줄 수 보존 스트립을 썼으므로 e.line()이 원본 줄과 일치한다.
        format!("줄 {} 열 {}: {}", e.line(), e.column(), e)
    })
}

/// 인증성 키 이름 판정 (rc2 P3카드). 강등급은 값 형식과 무관하게 항상 가린다.
const SECRET_STRONG: [&str; 5] = ["password", "passwd", "pwd", "psk", "secret"];
/// 약등급은 문자열·객체·배열 값만 가린다 — 엔진의 토큰 수량 키
/// (reasoning-budget-tokens, thinking-loop-tokens 등 정수) 위양성을 막는 경계다.
/// 인증값은 문자열(Bearer·x-api-key)이므로 이 제외로 새는 비밀은 없다.
const SECRET_WEAK: [&str; 8] = ["key", "token", "auth", "credential", "bearer", "cookie", "session", "otp"];

fn name_hits(k: &str, needles: &[&str]) -> bool {
    let l = k.to_lowercase();
    needles.iter().any(|n| l.contains(n))
}

/// 이 키의 값을 비교 화면에서 가릴지. `v`가 None(한쪽에만 존재)인 경우도 각 쪽을
/// 따로 판정해 어느 한쪽라도 숨김 대상이면 전체를 가린다.
pub fn hides_secret(key: &str, v: Option<&Value>) -> bool {
    if name_hits(key, &SECRET_STRONG) {
        return true;
    }
    if !name_hits(key, &SECRET_WEAK) {
        return false;
    }
    matches!(v, Some(Value::String(_) | Value::Object(_) | Value::Array(_)))
}

/// 두 값의 차이를 `경로: 이전 → 새` 목록으로 (모달의 변경점 표시용, 상한 60건).
/// 인증성 키는 서브트리 통째로 별표 가림 표시로 바꾼다 — 자식 키 이름이 가림 기준을
/// 비켜가면 값이 새므로, 이름이 걸린 키 아래로는 내려가지 않는다.
pub fn value_diff(a: &Value, b: &Value) -> Vec<(String, String, String)> {
    /// 가림 표시 토큰 (비밀의 길이조차 드러내지 않는다)
    fn masked() -> String {
        "*".repeat(6)
    }
    fn leaf(v: &Value) -> String {
        let s = match v {
            Value::String(t) => t.clone(),
            other => other.to_string(),
        };
        let t: String = s.chars().take(48).collect();
        if t.chars().count() < s.chars().count() {
            format!("{t}…")
        } else {
            t
        }
    }
    fn walk(a: &Value, b: &Value, path: &str, out: &mut Vec<(String, String, String)>) {
        if out.len() >= 60 {
            return;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
                keys.sort();
                keys.dedup();
                for k in keys {
                    if out.len() >= 60 {
                        return;
                    }
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    let (xa, yb) = (x.get(k), y.get(k));
                    // 인증성 키는 서브트리 통째로 가림 (rc2 P3카드): 자식 키 이름이
                    // 가림 기준을 비켜가면 값이 새므로 이름이 걸린 키 아래로는
                    // 내려가지 않는다. 한쪽만 숨김 대상(형식 변경)이어도 양쪽 다 가린다.
                    if hides_secret(k, xa) || hides_secret(k, yb) {
                        if xa != yb {
                            out.push((
                                p,
                                if xa.is_some() { masked() } else { "(없음)".into() },
                                if yb.is_some() { masked() } else { "(삭제)".into() },
                            ));
                        }
                        continue;
                    }
                    match (xa, yb) {
                        (Some(xv), Some(yv)) => walk(xv, yv, &p, out),
                        (Some(xv), None) => out.push((p, leaf(xv), "(삭제)".into())),
                        (None, Some(yv)) => out.push((p, "(없음)".into(), leaf(yv))),
                        (None, None) => {}
                    }
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                if x.len() != y.len() {
                    out.push((format!("{path}.개수"), x.len().to_string(), y.len().to_string()));
                }
                for i in 0..x.len().min(y.len()) {
                    walk(&x[i], &y[i], &format!("{path}[{i}]"), out);
                }
            }
            _ => {
                if a != b {
                    out.push((path.to_string(), leaf(a), leaf(b)));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(a, b, "", &mut out);
    out
}
