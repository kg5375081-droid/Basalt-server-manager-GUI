//! v1.3.0 신규 단위 테스트 — 주석 파서(P0-b)·상태 판독(P1)·복구 지점 키(P0-c).
//! 실제 서버나 개인 설정 폴더를 건드리지 않는다 (모의 응답 문자열·경로 키만 사용).
// 테스트 이름은 사람이 읽는 문서다 — 한글 함수명을 허용한다.
#![allow(non_snake_case)]

use crate::bench::{hm, install_key};
use crate::cfgjson;
use crate::status;
use std::path::Path;

// ---------------- P0-b: 주석 보존 파서 ----------------

#[test]
fn 주석제거는_문자열안의_url을_지킨다() {
    let src = "{\n  \"model\": \"D:\\\\Basalt\\\\q.basalt\", // 주석\n  \"url\": \"https://example.com//path\"\n}";
    let stripped = cfgjson::strip_comments(src);
    assert!(stripped.contains("https://example.com//path"), "{stripped}");
    assert!(!stripped.contains("주석"));
    // 줄 수 보존: 원본과 개행 수가 같아야 오류 줄 번호가 어긋나지 않는다
    assert_eq!(src.matches('\n').count(), stripped.matches('\n').count());
}

#[test]
fn 주석제거는_이스케이프된_따옴표를_지킨다() {
    // 문자열 안 \" 다음에 오는 //는 주석이 아니다
    let src = "{\"a\": \"x\\\"y\", \"b\": \"//아니오\"} // 진짜 주석";
    let stripped = cfgjson::strip_comments(src);
    assert!(stripped.contains("//아니오"));
    assert!(!stripped.contains("진짜 주석"));
}

#[test]
fn 한글_주석있는_파일을_정상으론로_읽는다() {
    // 엔진은 이 파일을 정상으로 읽는다 — GUI가 파손으로 오분류하면 안 된다 (P0)
    let src = "{\n  // 모델 목록\n  \"models\": [ { \"name\": \"한글모델\" } ], // 꼬리 주석\n  \"port\": 8080\n}";
    assert!(cfgjson::has_comments(src));
    let v = cfgjson::parse_json(src).expect("주석 있는 정상 JSON을 파손으로 오분류함");
    assert_eq!(v["models"][0]["name"].as_str(), Some("한글모델"));
    assert_eq!(v["port"].as_u64(), Some(8080));
}

#[test]
fn url만_있으면_주석으로_오인하지_않는다() {
    let src = "{\"url\": \"http://a//b\"}";
    assert!(!cfgjson::has_comments(src));
}

#[test]
fn 잘못된_json은_계속_거부한다() {
    assert!(cfgjson::parse_json("{\"a\": }").is_err());
}

#[test]
fn 값_비교는_변경점을_찾는다() {
    let a: serde_json::Value = serde_json::json!({"engine": {"spec": 8}, "port": 8080});
    let b: serde_json::Value = serde_json::json!({"engine": {"spec": 16}, "port": 8080});
    let diff = cfgjson::value_diff(&a, &b);
    assert_eq!(diff.len(), 1, "{diff:?}");
    assert!(diff[0].0.contains("spec"));
    assert!(cfgjson::value_diff(&a, &a).is_empty());
}

// ---------------- P1: 슬롯 경계와 비율 ----------------

fn slot(n_ctx: u64, used: u64) -> status::Slot {
    status::Slot { id: 1, n_ctx, ctx_used: Some(used), processing: false, state: String::new() }
}

#[test]
fn 슬롯_경계_80_95_100() {
    assert!(matches!(slot(1000, 799).warn(), status::Warn::Ok));
    assert!(matches!(slot(1000, 800).warn(), status::Warn::Watch));
    assert!(matches!(slot(1000, 949).warn(), status::Warn::Watch));
    assert!(matches!(slot(1000, 950).warn(), status::Warn::Near));
    assert!(matches!(slot(1000, 1000).warn(), status::Warn::Over));
    assert!(matches!(slot(1000, 1200).warn(), status::Warn::Over));
}

#[test]
fn 한도_0이면_비율과_잔여를_생략한다() {
    let s = slot(0, 123);
    assert!(s.pct().is_none());
    assert!(s.remaining().is_none());
    assert!(matches!(s.warn(), status::Warn::Ok));
}

#[test]
fn 잔여량은_음수가_되지_않는다() {
    // 초과 사례: max(0, n_ctx - ctx_used)
    assert_eq!(slot(131072, 132805).remaining(), Some(0));
}

#[test]
fn 슬롯_응답은_개별로_파싱한다() {
    let body = r#"[{"id":0,"n_ctx":131072,"ctx_used":1000,"is_processing":true,"state":"busy"},
                    {"id":1,"n_ctx":131072,"ctx_used":0,"is_processing":false,"state":"idle"}]"#;
    let v = status::parse_slots(body).unwrap();
    assert_eq!(v.len(), 2);
    assert!(v[0].processing && !v[1].processing);
    // 합산 금지: 각 슬롯의 비율은 독립
    assert!((v[0].pct().unwrap() - 0.76).abs() < 0.01);
    assert_eq!(v[1].pct().unwrap(), 0.0);
}

#[test]
fn 슬롯_응답_파손은_이유를_담아_실패한다() {
    // /slots만 실패해도 서버 상태·자원은 유지되어야 한다 — 사유 문자열이 필요 조건
    let e = status::parse_slots("<html>502</html>").unwrap_err();
    assert!(e.contains("슬롯"), "{e}");
}

// ---------------- P1: 상태 단계 판독 ----------------

#[test]
fn 포트만_열린_상태를_준비완료로_보지_않는다() {
    // 응답 본문이 파손/비basalt → Ready면 안 된다
    let s = status::parse_status("<not json>", true);
    assert!(!matches!(s.phase, status::Phase::Ready));
    assert!(matches!(s.phase, status::Phase::Waking));
    let s2 = status::parse_status(r#"{"service":"other"}"#, true);
    assert!(matches!(s2.phase, status::Phase::Handshake));
}

#[test]
fn 로딩과_준비완료를_구분한다() {
    let s = status::parse_status(
        r#"{"service":"basalt","loading":true,"load":{"kind":"weights","percent":42.0,"gib":69.1},"model":"Qwen3.8"}"#,
        true,
    );
    match s.phase {
        status::Phase::Loading { kind, percent, gib } => {
            assert_eq!(kind.as_deref(), Some("weights"));
            assert_eq!(percent, Some(42.0));
            assert_eq!(gib, Some(69.1));
        }
        other => panic!("로딩으로 봐야 함: {other:?}"),
    }
    let r = status::parse_status(r#"{"service":"basalt","loaded":true,"uptime_s":3725}"#, true);
    assert!(matches!(r.phase, status::Phase::Ready));
    assert_eq!(r.uptime_s, Some(3725.0)); // 엔진 키 uptime_s (secs 오기 회귀 방지)
    let a = status::parse_status(r#"{"service":"basalt","asleep":true}"#, true);
    assert!(matches!(a.phase, status::Phase::Asleep));
    let w = status::parse_status(r#"{"service":"basalt"}"#, true);
    assert!(matches!(w.phase, status::Phase::WaitingModel));
}

#[test]
fn 마지막_속도와_자원을_읽는다() {
    let s = status::parse_status(
        r#"{"service":"basalt","loaded":true,
            "last_timings":{"prompt_per_second":9381.0,"predicted_per_second":170.1,"at":100.0},
            "concurrency":{"running":2,"queued":1},
            "machine":{"gpu":{"name":"RTX 5090","util_pct":63.0,"used_mib":24000.0,"total_mib":32607.0,"temp_c":61.0,"power_w":320.0},"ram":{"used_gib":40.0,"total_gib":64.0}},
            "context":{"native":131072}}"#,
        true,
    );
    assert_eq!(s.last_prompt_tok_s, Some(9381.0));
    assert_eq!(s.last_gen_tok_s, Some(170.1));
    assert_eq!((s.running, s.queued), (Some(2), Some(1)));
    let m = s.machine.clone().expect("machine");
    assert_eq!(m.gpu_name.as_deref(), Some("RTX 5090"));
    assert_eq!(m.gpu_temp, Some(61.0));
    assert_eq!(s.ctx_native, Some(131072));
}

#[test]
fn 센서_누락은_None으로_둔다() {
    // 없는 필드는 0이 아니라 None — '센서 없음' 안내의 근거
    let s = status::parse_status(r#"{"service":"basalt","loaded":true,"machine":{"gpu":{"name":"X"}}}"#, true);
    let m = s.machine.clone().unwrap();
    assert!(m.gpu_util.is_none() && m.gpu_temp.is_none() && m.gpu_power.is_none());
    assert!(m.ram_total.is_none());
}

// ---------------- P1: 진단 문구 ----------------

#[test]
fn 컨텍스트_초과_사례를_카드로_안내한다() {
    // 12-12 실사례: 입력 132,805 > 한도 131,072 → 1,733
    let n = status::overflow_notice("ERR context_overflow prompt=132805 context=131072").unwrap();
    assert!(n.contains("1,733토큰"), "{n}");
    assert!(status::overflow_notice("ERR context_overflow prompt=100 context=131072").is_none());
}

#[test]
fn 로그_진단은_중복없이_사유를_나눈다() {
    let logs = vec![
        "[video] off (FFmpeg not found)".to_string(),
        "OSError: [WinError 10048] Only one usage of each socket address".to_string(),
        "only one usage of each socket address".to_string(), // 중복
        "ModuleNotFoundError: No module named 'numpy'".to_string(),
    ];
    let d = status::diagnose(&logs);
    let titles: Vec<&str> = d.iter().map(|(t, _)| t.as_str()).collect();
    assert!(titles.contains(&"FFmpeg 미검출"), "{titles:?}");
    assert!(titles.contains(&"포트 사용 중"), "{titles:?}");
    assert!(titles.contains(&"Python 패키지 누락"), "{titles:?}");
    assert_eq!(titles.iter().filter(|t| **t == "포트 사용 중").count(), 1);
}

#[test]
fn ffmpeq는_서버오류와_분리된다() {
    // FFmpeg 줄이 있어도 서버 자체는 준비된 상태로 볼 수 있다(별도 안내만)
    // 실엔진 실측 줄(server.py가 state,why를 조합): FFmpeg 부재는 서버 오류가 아닌 영상 입력 안내
    let d = status::diagnose(&["[server] video    off, no FFmpeg libraries found (tried avformat-61.dll)".into()]);
    assert_eq!(d.len(), 1);
    assert!(d[0].1.contains("영상 입력"));
}

// ---------------- P1: 표본 규칙 ----------------

#[test]
fn 로딩속도는_증가표본_충분할때만() {
    let mut t = status::LoadTrace::default();
    assert!(t.push(0.0, None).is_none()); // 수치 없음 → 단계만
    assert_eq!(t.push(0.0, Some(10.0)).map(|x| x.1), Some(None)); // 표본 1개
    assert_eq!(t.push(2.0, Some(20.0)).map(|x| x.1), Some(None)); // 5초 미만
    let r = t.push(10.0, Some(40.0)).expect("push 실패");
    assert!(r.1.is_some(), "3개·5초·순증가면 예상 잔여가 나와야 함");
    // 정체 표본은 속도를 내지 않는다
    let mut f = status::LoadTrace::default();
    f.push(0.0, Some(30.0));
    f.push(10.0, Some(30.0));
    assert_eq!(f.push(20.0, Some(30.0)).map(|x| x.1), Some(None));
}

#[test]
fn 시간_표기는_방금과_초를_구분한다() {
    assert_eq!(status::fmt_age(100.0, 96.0), "방금");
    assert_eq!(status::fmt_age(100.0, 90.0), "10초 전");
    assert_eq!(status::fmt_age(100.0, -20.0), "2분 전");
    assert_eq!(status::fmt_uptime(3725.0), "1시간 2분");
}

// ---------------- P0-c: 복구 지점 설치 격리 ----------------

#[test]
fn 설치키는_대소문자_트레일링을_무시한다() {
    // 실제 존재하지 않는 경로도 canonicalize 실패 시 원문으로 폴백 — 키만 비교한다
    let a = install_key(Path::new("D:\\BasaltGUI"));
    let b = install_key(Path::new("d:\\basaltgui\\"));
    let c = install_key(Path::new("D:\\BasaltGUI2"));
    assert_eq!(a, b, "같은 설치는 대소문자·구분자와 무관해야 함");
    assert_ne!(a, c, "다른 설치는 격리되어야 함");
}

#[test]
fn 복구_시각은_한국시간_시분초다() {
    // unix 0 → KST 09:00:00
    assert_eq!(hm(0.0), "09:00:00");
}
