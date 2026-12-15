//! v1.3.0 rc2 P0-a 회귀 테스트 — 주석 손실 동의의 1회성(파일·내용·동작 바인딩),
//! 저장/시작/재시작 구별 재개, 정상본 복원 전 주석 고지.
//! 실제 서버·개인 설정 폴더는 건드리지 않는다(순수 판정 함수 + 시스템 임시 폴더만 사용).
//! 글롭 use 금지: main의 use gpui::*가 test 매크로를 끌어들여 #[test]가 재귀 전개됨(rc_tests 경고).
use crate::basalt::{load_config, save_config, Paths};
use crate::cfgjson::has_comments;
use crate::win;
use crate::{
    decide_save_gate, restore_strip_warn, save_action_for, strip_resume_kind, ConfirmKind,
    SaveGate, StripTicket,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "rc2-{}-{}-{}",
        name,
        std::process::id(),
        win::now_unix()
    ));
    fs::create_dir_all(&d).unwrap();
    d
}

/// 주석 있는 v2 설정 원문(load_config의 구조 검증: version 2 + models[].model 문자열).
const RAW_WITH_COMMENTS: &str = "{\n  // 포트 지정\n  \"version\": 2,\n  \"models\": [{\"model\": \"x.basalt\"}],\n  \"url\": \"https://x/\"\n} // 끝";
/// 편집/복원 대상이 되는 다른 값(원문과 다른 url — 실제 변경을 일으키는 타깃).
fn other_cfg() -> Value {
    json!({"version": 2, "models": [{"model": "x.basalt"}], "url": "https://y/"})
}

#[test]
fn 동의티켓은_파일_내용_동작이_모두_맞을때만_통과한다() {
    let file = PathBuf::from("D:\\fake\\basalt_a\\basalt_config.json");
    let original = json!({"port": 8080});
    let content = json!({"port": 8081});
    let g = StripTicket {
        file: file.clone(),
        content: content.clone(),
        action: 1,
    };
    let d =
        |grant: Option<&StripTicket>, f: &PathBuf, a: u8, c: &Value| {
            decide_save_gate(grant, f, a, c, &original, Some(RAW_WITH_COMMENTS), false)
        };
    // 3요소가 정합한 경우에만 Proceed
    assert!(matches!(d(Some(&g), &file, 1, &content), SaveGate::Proceed));
    // 동작이 다르면(시작↔재시작·저장) 다시 동의
    assert!(matches!(d(Some(&g), &file, 2, &content), SaveGate::Ask));
    assert!(matches!(d(Some(&g), &file, 3, &content), SaveGate::Ask));
    // 내용이 다르면(새 편집) 다시 동의
    assert!(matches!(d(Some(&g), &file, 1, &json!({"port": 9090})), SaveGate::Ask));
    // 파일이 다르면(다른 설치) 다시 동의 — 후보본은 strip_ok 때문에 무동의 통과였다
    assert!(matches!(
        d(
            Some(&g),
            &PathBuf::from("E:\\fake\\basalt_b\\basalt_config.json"),
            1,
            &content
        ),
        SaveGate::Ask
    ));
    // 그랜트 없음(첫 저장·소비 후·취소·실패) → 매번 Ask
    assert!(matches!(d(None, &file, 1, &content), SaveGate::Ask));
}

#[test]
fn 연속_저장은_그랜트_소비후_다시_동의받는다() {
    // 후보본 결함 회귀: strip_ok=true가 세션에 남아 두 번째 저장부터 게이트가 영구 소멸.
    let file = PathBuf::from("D:\\fake\\basalt_a\\basalt_config.json");
    let original = json!({"port": 8080});
    let edit1 = json!({"port": 8081});
    // 1차 저장: 그랜트 없음 → Ask(동의 전 저장 금지)
    assert!(matches!(
        decide_save_gate(None, &file, 1, &edit1, &original, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Ask
    ));
    // 동의(그랜트 발급) → 1차 저장 Proceed(여기서 소비되어 None이 됨)
    let grant = StripTicket {
        file: file.clone(),
        content: edit1.clone(),
        action: 1,
    };
    assert!(matches!(
        decide_save_gate(Some(&grant), &file, 1, &edit1, &original, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Proceed
    ));
    // 저장 성공으로 original이 edit1로 갱신됨. 같은 내용 재저장은 변경 없음 → 무동의
    assert!(matches!(
        decide_save_gate(None, &file, 1, &edit1, &edit1, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Proceed
    ));
    // 새 편집은 그랜트 소진 후이므로 반드시 다시 Ask
    assert!(matches!(
        decide_save_gate(
            None,
            &file,
            1,
            &json!({"port": 9090}),
            &edit1,
            Some(RAW_WITH_COMMENTS), false
        ),
        SaveGate::Ask
    ));
}

#[test]
fn 시작은_시작으로_재시작은_재시작으로_재개한다() {
    // 후보본 회귀: 시작·재시작을 2로 합쳐 저장 → 동의 후 항상 Start 재개 → 재시작이
    // "서버를 세우지 않는 시작"이 되어 포트 사용 중으로 실패했다.
    assert_eq!(save_action_for(&ConfirmKind::Start), 2);
    assert_eq!(save_action_for(&ConfirmKind::Restart), 3);
    assert_eq!(save_action_for(&ConfirmKind::Stop), 0);
    // 왕복 고정: 저장 동작 코드로 되돌아갈 모달을 복원한다
    assert!(matches!(
        strip_resume_kind(save_action_for(&ConfirmKind::Start)),
        Some(ConfirmKind::Start)
    ));
    assert!(matches!(
        strip_resume_kind(save_action_for(&ConfirmKind::Restart)),
        Some(ConfirmKind::Restart)
    ));
    // 저장만(action=1)은 모달 없이 바로 저장 재개
    assert!(strip_resume_kind(1).is_none());
}

#[test]
fn 복원은_주석_파일을_실제로_덮을때만_고지한다() {
    let lg = other_cfg();
    let disk = json!({"port": 8081}); // 현재(주석 있는) 파일의 파싱 결과
    // 주석 정상본을 다른 내용으로 덮음 → 고지 필수 (후보본은 무고지 직행이었다)
    assert!(restore_strip_warn(&lg, false, Some(&disk), Some(RAW_WITH_COMMENTS)));
    // 파손 파일은 recover_corrupted가 .broken-*로 원문 보존 → 조용한 손실 아님, 고지 불요
    assert!(!restore_strip_warn(&lg, true, Some(&disk), Some(RAW_WITH_COMMENTS)));
    // 현재 파일에 주석이 없으면 지울 주석이 없다
    assert!(!restore_strip_warn(&lg, false, Some(&disk), Some("{\"port\": 8081}")));
    // 복원 내용이 디스크와 같으면 save_config가 쓰기를 건너뜀 — 헛고지 금지
    assert!(!restore_strip_warn(&lg, false, Some(&lg), Some(RAW_WITH_COMMENTS)));
    // 파일 읽기 실패 → 고지 근거 없음(저장부가 읽기 오류를 보고한다)
    assert!(!restore_strip_warn(&lg, false, Some(&disk), None));
    // 파싱 실패(disk 없음) → 고지 없이 진행, 저장이 실패를 보고한다
    assert!(!restore_strip_warn(&lg, false, None, Some(RAW_WITH_COMMENTS)));
}

#[test]
fn 동의전_파일은_그대로_동의후_주석원본은_백업에_보존된다() {
    // 실제 저장 메커니즘(임시 폴더): 게이트 Ask에서 멈추면 파일 무변경, Proceed 후
    // 저장하면 원본(주석 포함)이 백업에 남고 새 파일은 주석 없이 저장된다.
    let dir = tmp("save-gate");
    let p = Paths::new(&dir);
    fs::write(&p.config, RAW_WITH_COMMENTS).unwrap();
    let (disk, e) = load_config(&p);
    assert_eq!(e, None);
    let updated = other_cfg();
    // 동의 전: 게이트가 Ask → 이 시점에 저장을 호출하지 않으므로 바이트 그대로
    assert!(matches!(
        decide_save_gate(None, &p.config, 1, &updated, &disk, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Ask
    ));
    assert_eq!(fs::read_to_string(&p.config).unwrap(), RAW_WITH_COMMENTS);
    // 동의(그랜트) 후: 게이트 Proceed → 저장 실행
    let grant = StripTicket {
        file: p.config.clone(),
        content: updated.clone(),
        action: 1,
    };
    assert!(matches!(
        decide_save_gate(Some(&grant), &p.config, 1, &updated, &disk, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Proceed
    ));
    assert!(save_config(&p, &disk, &updated).unwrap());
    // 자동 백업 1건 = 원본(주석 포함)과 바이트 동일
    let baks: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|q| {
            q.file_name()
                .map(|n| n.to_string_lossy().starts_with("basalt_config.json.bak-gui-"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(baks.len(), 1, "자동 백업이 정확히 1건이어야 한다");
    assert_eq!(
        fs::read_to_string(&baks[0]).unwrap(),
        RAW_WITH_COMMENTS,
        "백업이 주석 원본과 다르다"
    );
    // 새 파일은 주석 없이, 저장한 내용과 동일
    let after = fs::read_to_string(&p.config).unwrap();
    assert!(!has_comments(&after), "저장 결과에 주석이 남으면 안 된다");
    let (now, e2) = load_config(&p);
    assert_eq!(e2, None);
    assert_eq!(now, updated);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn 복원도_현재파일을_백업한_뒤_정상본으로_돌린다() {
    // 복원 = save_config(original=현재, target=정상본) 경로 재사용 검증(수용 기준의
    // '복원에서 백업·원본 보존'): 고지 통과 후 실행되면 현재 주석 파일이 백업에 남는다.
    let dir = tmp("restore");
    let p = Paths::new(&dir);
    fs::write(&p.config, RAW_WITH_COMMENTS).unwrap();
    let (disk, e) = load_config(&p);
    assert_eq!(e, None);
    let lg = other_cfg();
    // 고지 조건 성립 → (동의 후) 실행
    assert!(restore_strip_warn(&lg, false, Some(&disk), Some(RAW_WITH_COMMENTS)));
    assert!(save_config(&p, &disk, &lg).unwrap());
    let baks: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|q| {
            q.file_name()
                .map(|n| n.to_string_lossy().starts_with("basalt_config.json.bak-gui-"))
                .unwrap_or(false)
        })
        .collect();
    assert!(!baks.is_empty(), "복원 저장 시 백업이 생성되지 않았다");
    assert_eq!(
        fs::read_to_string(&baks[0]).unwrap(),
        RAW_WITH_COMMENTS,
        "복원 백업이 복원 전 주석 원본과 다르다"
    );
    let (now, e2) = load_config(&p);
    assert_eq!(e2, None);
    assert_eq!(now, lg, "정상본 내용으로 복원되어야 한다");
    fs::remove_dir_all(dir).unwrap();
}

// ---------------- v1.3.0 rc2 P0-2: 복구 지점 서버·모델 일치 검증 ----------------

use crate::bench::{load_recovery_at, save_recovery_at, LastGood};
use crate::{expected_models, judge_good, GoodVerdict, LaunchProof, PendingGood};

/// 바인딩이 완전한 대기 티켓 샘플 (설치 D:\fake\basalt_a · 127.0.0.1:8080 · 모델 X).
fn sample_pg(now: f64) -> PendingGood {
    let cfg = json!({
        "version": 2,
        "models": [
            {"model": "models/X.basalt", "alias": "Flash-X"},
            {"model": "D:\\m\\Y.basalt"}
        ],
        "port": 8080
    });
    PendingGood {
        attempt: 7,
        base: PathBuf::from("D:\\fake\\basalt_a"),
        host: "127.0.0.1".into(),
        port: "8080".into(),
        expects: expected_models(&cfg),
        cfg,
        set_at: now,
        launch: Some(LaunchProof { wrapper: 111, listener: 222 }),
        warned: false,
    }
}

#[test]
fn 기대모델로_확인된_ready만_확정_자격이다() {
    let now = 1_000.0;
    let pg = sample_pg(now);
    let a = PathBuf::from("D:\\fake\\basalt_a");
    let j = |h: &str, pt: &str, m: &str, base: &PathBuf, t: f64| {
        judge_good(&pg, t, base, h, pt, m, Some(222), true)
    };
    // 별칭 일치 → Confirm (docs: alias가 API 보고 이름)
    assert_eq!(j("127.0.0.1", "8080", "Flash-X", &a, now), GoodVerdict::Confirm);
    // 별칭 대소문자·공백 무시
    assert_eq!(j("127.0.0.1", "8080", " flash-x ", &a, now), GoodVerdict::Confirm);
    // 별칭 없는 항목은 파일 이름으로 보고 — basename/stem 모두 허용
    assert_eq!(j("127.0.0.1", "8080", "Y.basalt", &a, now), GoodVerdict::Confirm);
    assert_eq!(j("127.0.0.1", "8080", "Y", &a, now), GoodVerdict::Confirm);
    // 다른 모델이 Ready → 후보본은 무조건 확정했었다. 이제 대기 유지·기존 보존
    assert_eq!(j("127.0.0.1", "8080", "Other-Model", &a, now), GoodVerdict::KeepWaiting);
    // 모델 이름 미보고 응답은 확정 근거 없음
    assert_eq!(j("127.0.0.1", "8080", "", &a, now), GoodVerdict::KeepWaiting);
}

#[test]
fn 무관한_응답과_이전요청_만료는_기존_복구지점을_건드리지_않는다() {
    let now = 1_000.0;
    let pg = sample_pg(now);
    let a = PathBuf::from("D:\\fake\\basalt_a");
    let b = PathBuf::from("E:\\fake\\basalt_b");
    // 무관한 엔드포인트(다른 포트/호스트)의 Ready → Ignore: 대기 티켓도 유지
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "9999", "Flash-X", None, false),
        GoodVerdict::Ignore
    );
    assert_eq!(
        judge_good(&pg, now, &a, "10.0.0.5", "8080", "Flash-X", None, false),
        GoodVerdict::Ignore
    );
    // 설치 경로 전환 후 도착한 응답 → Drop (대기 폐기·기존 복구 지점 보존)
    assert_eq!(
        judge_good(&pg, now, &b, "127.0.0.1", "8080", "Flash-X", None, false),
        GoodVerdict::Drop
    );
    // 타임아웃 초과(이전 요청 취급) → Drop. 경계 직전은 아직 유효.
    assert_eq!(
        judge_good(&pg, now + crate::GOOD_WAIT_TTL + 1.0, &a, "127.0.0.1", "8080", "Flash-X", None, false),
        GoodVerdict::Drop
    );
    // 경계 직전은 아직 유효 — 단 수정 후에는 증거(각인+현재 리스너 일치+혈연)가
    // 갖춰질 때만 Confirm으로 승격된다(재검수 t_077b570a P0).
    assert_eq!(
        judge_good(&pg, now + crate::GOOD_WAIT_TTL - 1.0, &a, "127.0.0.1", "8080", "Flash-X", Some(222), true),
        GoodVerdict::Confirm
    );
}

#[test]
fn 기대모델집합은_별칭_파일명_stem을_정규화해_담는다() {
    let names = expected_models(&json!({
        "models": [
            {"model": "models\\Mixed Case.basalt", "alias": "Flash-X"},
            {"model": "D:\\m\\y.basalt"},
            {"model": ""},
            {"alias": "   "}
        ]
    }));
    for want in ["flash-x", "mixed case.basalt", "mixed case", "y.basalt", "y"] {
        assert!(names.iter().any(|n| n == want), "누락: {want} (got {names:?})");
    }
    // 빈 값은 어떤 이름과도 매치되면 안 된다
    assert!(!names.iter().any(|n| n.is_empty()));
    // 모델 배열이 없으면 기대 이름 없음 = 확정 자격 없음(무관 서버 확정 방지)
    assert!(expected_models(&json!({"port": 8080})).is_empty());
}

#[test]
fn 설치_경로를_옮기면_새_설치의_복구지점을_디스크에서_다시_읽는다() {
    // 임시 루트로만 검증 — 실 개인 폴더(%APPDATA%\BasaltGUI) 불간섭.
    let dir = tmp("recovery-ab");
    let root = dir.join("personal");
    let a = dir.join("install_a");
    let b = dir.join("install_b");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let cfg_a = json!({"version": 2, "models": [{"model": "x.basalt"}], "port": 8080});
    let cfg_b = json!({"version": 2, "models": [{"model": "z.basalt"}], "port": 9090});
    let lg_a = LastGood { value: cfg_a.clone(), at: 100.0, why: "A 확인".into() };
    let lg_b = LastGood { value: cfg_b.clone(), at: 200.0, why: "B 확인".into() };
    // A 저장 → A 재실행(재로드)에서 복원. 다른 설치 B는 절대 읽지 않는다.
    save_recovery_at(&root, &a, &lg_a).unwrap();
    let back = load_recovery_at(&root, &a).expect("A 복구 지점 재실행 후 복원 실패");
    assert_eq!(back.value, cfg_a);
    assert_eq!(back.at, 100.0);
    assert!(load_recovery_at(&root, &b).is_none(), "B가 A의 복구 지점을 보면 안 된다");
    // A→B 전환: B의 복구 지점 없음 → None(이전 설치 정상본 미끌고다님)
    // B에서 새 확인 → B 저장. A 파일은 그대로(설치별 격리).
    save_recovery_at(&root, &b, &lg_b).unwrap();
    assert_eq!(load_recovery_at(&root, &b).unwrap().value, cfg_b);
    assert_eq!(load_recovery_at(&root, &a).unwrap().value, cfg_a, "A 파일이 오염됐다");
    // B→A 회귀: A의 기존 정상본을 디스크에서 다시 읽는다(do_apply_path 고정 동작)
    assert_eq!(load_recovery_at(&root, &a).unwrap().why, "A 확인");
    // 저장 실패를 성공으로 표시하지 말 것: 실패는 Err 반환 + 기존 파일 바이트 보존
    let before = fs::read(crate::bench::recovery_path_for_test(&root, &a)).unwrap();
    let bad_root = dir.join("a-file-not-dir");
    fs::write(&bad_root, b"x").unwrap(); // create_dir_all 실패 유발
    let err = save_recovery_at(&bad_root, &a, &lg_b).expect_err("실패해야 한다");
    assert!(err.contains("복구"), "실패 사유를 전달해야 한다: {err}");
    assert_eq!(
        fs::read(crate::bench::recovery_path_for_test(&root, &a)).unwrap(),
        before,
        "저장 실패 후 기존 복구 지점이 변하면 안 된다"
    );
    assert_eq!(load_recovery_at(&root, &a).unwrap().value, cfg_a);
    fs::remove_dir_all(dir).unwrap();
}

// ═══════════════════════════════════════════════════════════════════════════
// rc2 P3카드(t_1e40e7dc): 복구 파일 규격 검증 · 비교 화면 인증값 마스킹 ·
// 주석 검사 불능 시 저장 중단. 시스템 임시 폴더만 사용(개인 폴더 불간섭).
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn 손상되거나_필드_없는_복구파일은_복원을_거부한다() {
    // 후보본 결함 회귀: load_recovery_at이 install 경로만 보고 파일 안 설정을
    // 검사하지 않아 — 손상 본문이 화면에 뜨거나 복원 대상으로 쓰였다.
    let dir = tmp("p3-rec");
    let root = dir.join("gui");
    let base = dir.join("install");
    fs::create_dir_all(&base).unwrap();
    let lg = crate::bench::LastGood {
        value: other_cfg(),
        at: win::now_unix(),
        why: "정상".into(),
    };
    crate::bench::save_recovery_at(&root, &base, &lg).unwrap();
    assert!(
        crate::bench::load_recovery_checked(&root, &base).unwrap().is_some(),
        "정상 파일은 불러와야 한다"
    );
    let file = crate::bench::recovery_path_for_test(&root, &base);
    let good_raw = fs::read(&file).unwrap();
    // 1) 손상 JSON — 사유로 거부, 파일은 그대로(조용히 지우면 사후 진단이 사라진다)
    fs::write(&file, b"{broken").unwrap();
    let e = crate::bench::load_recovery_checked(&root, &base).expect_err("손상 파일은 거부해야 한다");
    assert!(e.contains("손상") && e.contains("거부"), "사유가 고지를 담아야 한다: {e}");
    assert_eq!(fs::read(&file).unwrap(), b"{broken", "거부한 파일을 지우면 안 된다");
    // 2) 필수 필드 누락 / 3) 형식 불일치 / 4) 비-v2 설정
    let mut body: serde_json::Map<String, Value> = serde_json::from_slice(&good_raw).unwrap();
    body.remove("config");
    fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(crate::bench::load_recovery_checked(&root, &base)
        .expect_err("config 누락은 거부해야 한다")
        .contains("config"));
    body.insert("config".into(), other_cfg());
    body.insert("confirmed_at".into(), json!("어제"));
    fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(crate::bench::load_recovery_checked(&root, &base)
        .expect_err("confirmed_at 형식 오류는 거부해야 한다")
        .contains("confirmed_at"));
    body.insert("confirmed_at".into(), json!(win::now_unix()));
    body.insert("config".into(), json!({"version": 1, "models": []}));
    fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(crate::bench::load_recovery_checked(&root, &base)
        .expect_err("비-v2 설정은 거부해야 한다")
        .contains("v2"));
    // 5) install 불일치는 손상이 아니다: Ok(None) — 다른 설치 파일을 이 설치의
    //    거부 사유로 취급하지 않는다(경고 없이 무시 = 기존 동작 유지).
    let other = dir.join("install_other");
    fs::create_dir_all(&other).unwrap();
    body.insert("install".into(), json!(other.to_string_lossy()));
    body.insert("config".into(), other_cfg());
    fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(crate::bench::load_recovery_checked(&root, &base).unwrap().is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn 비교화면은_중첩_인증값을_가린다() {
    use crate::cfgjson::{hides_secret, value_diff};
    let mask = "*".repeat(6);
    let a = json!({
        "server": {
            "api_key": "OLDKEY",
            "api-key-file": "OLDPATH",
            "reasoning-budget-tokens": 8,
            "tls": { "psk": "OLDPSK", "cert": "PUB1" },
            "auth": { "headers": { "anything": "OLDHEADER" } },
            "cookies": ["OLDCOOKIE"],
            "port": 8080
        },
        "models": [{ "model": "x.basalt", "password": "OLDPW" }]
    });
    let b = json!({
        "server": {
            "api_key": "NEWKEY",
            "api-key-file": "NEWPATH",
            "reasoning-budget-tokens": 16,
            "tls": { "psk": "NEWPSK", "cert": "PUB2" },
            "auth": { "headers": { "anything": "NEWHEADER" } },
            "cookies": ["NEWCOOKIE"],
            "port": 8081
        },
        "models": [{ "model": "x.basalt", "password": "NEWPW" }]
    });
    let diff = value_diff(&a, &b);
    let flat = diff.iter().map(|(p, x, y)| format!("{p}:{x}:{y}")).collect::<Vec<_>>().join("|");
    // 어느 경로에도 구·신 비밀이 남아선 안 된다 (직접/중첩/서브트리/배열 안 포함)
    for leak in ["OLDKEY", "NEWKEY", "OLDPATH", "NEWPATH", "OLDPSK", "NEWPSK",
                 "OLDHEADER", "NEWHEADER", "OLDCOOKIE", "NEWCOOKIE", "OLDPW", "NEWPW"] {
        assert!(!flat.contains(leak), "비교 화면에 인증값 노출: {leak} · {flat}");
    }
    // 직접 키(server.api_key), 중첩(server.tls.psk), 객체 서브트리(server.auth —
    // 자식 키 이름이 가림 기준을 비켜감), 배열(server.cookies), 배열 안 요소
    // (models[0].password) 모두 가려지고 변경으로는 남는다.
    for p in ["server.api_key", "server.api-key-file", "server.tls.psk",
              "server.auth", "server.cookies", "models[0].password"] {
        let hit = diff
            .iter()
            .find(|(k, _, _)| k == p)
            .unwrap_or_else(|| panic!("가려진 변경 항목이 없다: {p} · {flat}"));
        assert_eq!((hit.1.as_str(), hit.2.as_str()), (mask.as_str(), mask.as_str()), "{p}는 양쪽 가림");
    }
    // 위양성 금지: 엔진의 정수형 토큰 수량 키와 비인증 중첩 값은 그대로 표시
    let t = diff
        .iter()
        .find(|(k, _, _)| k == "server.reasoning-budget-tokens")
        .expect("정수형 토큰 수량 키는 오검출되면 안 된다");
    assert_eq!((t.1.as_str(), t.2.as_str()), ("8", "16"));
    let c = diff.iter().find(|(k, _, _)| k == "server.tls.cert").expect("cert는 인증성 키가 아니다");
    assert_eq!((c.1.as_str(), c.2.as_str()), ("PUB1", "PUB2"));
    // 추가/삭제: 한쪽이 없어도 다른 쪽 값은 노출되지 않는다
    let add = value_diff(&json!({ "server": {} }), &json!({ "server": { "token": "ADDTOKEN" } }));
    assert_eq!((add[0].1.as_str(), add[0].2.as_str()), ("(없음)", mask.as_str()));
    assert!(!format!("{add:?}").contains("ADDTOKEN"));
    let del = value_diff(&json!({ "token": "DELSECRET" }), &json!({}));
    assert_eq!((del[0].1.as_str(), del[0].2.as_str()), (mask.as_str(), "(삭제)"));
    assert!(!format!("{del:?}").contains("DELSECRET"));
    // 가림 값은 원본과 다르다 = 표시 전용. 저장·복원 경로는 이 함수를 거치지
    // 않는다(value_diff는 모달 표시 전용, 복원 원문 바이트 보존과 양립).
    assert_ne!(add[0].2, "ADDTOKEN".to_string());
    // 단위 판정
    assert!(hides_secret("api-key", Some(&json!("x"))));
    assert!(hides_secret("X-Api-Key", Some(&json!("x"))));
    assert!(hides_secret("client_secret", None), "강등급은 값 형식과 무관");
    assert!(!hides_secret("reasoning-budget-tokens", Some(&json!(8))));
    assert!(!hides_secret("model", Some(&json!("x.basalt"))));
}

#[test]
fn 주석_검사_불능은_동의가_있어도_저장을_중단한다() {
    // 후보본 결함 회귀: raw=None(검사 실패)을 '주석 없음'으로 취급해 통과 — 실존
    // 파일의 읽기 실패(잠금·권한)는 주석 유무를 판단할 근거 자체가 없다.
    let file = PathBuf::from("D:\\fake\\basalt_a\\basalt_config.json");
    let original = json!({"port": 8080});
    let edit = json!({"port": 8081});
    let grant = StripTicket { file: file.clone(), content: edit.clone(), action: 1 };
    // 유효한 티켓이 있어도 검사 불능이면 Abort (후보본은 grant+raw=None → Proceed)
    assert!(matches!(
        decide_save_gate(Some(&grant), &file, 1, &edit, &original, None, true),
        SaveGate::Abort
    ));
    assert!(matches!(
        decide_save_gate(None, &file, 1, &edit, &original, None, true),
        SaveGate::Abort
    ));
    // 파일 없음(NotFound → probe_failed=false·raw=None)은 생성 저장 — 지울 주석이
    // 없으므로 무동의 통과가 맞다.
    assert!(matches!(
        decide_save_gate(None, &file, 1, &edit, &original, None, false),
        SaveGate::Proceed
    ));
    // raw가 있는 정상 경로는 기존 게이트 동작 그대로
    assert!(matches!(
        decide_save_gate(None, &file, 1, &edit, &original, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Ask
    ));
    assert!(matches!(
        decide_save_gate(Some(&grant), &file, 1, &edit, &original, Some(RAW_WITH_COMMENTS), false),
        SaveGate::Proceed
    ));
}

// ═══════════════════════════════════════════════════════════════════════════
// rc2 P1-1카드(t_1e40e7dc): 슬롯 필드 '0'과 '수신되지 않음' 구분 (모의 응답).
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn 슬롯은_사용량_0과_미수신을_구분한다() {
    // 모의 /slots 응답: 1번은 필드 누락, 2번은 명시적 0, 3번은 한도 미수신.
    let body = r#"[{"id":1,"n_ctx":4096,"is_processing":false,"state":"idle"},
                   {"id":2,"n_ctx":4096,"ctx_used":0,"is_processing":false,"state":"idle"},
                   {"id":3,"ctx_used":10,"is_processing":true,"state":"busy"}]"#;
    let v = crate::status::parse_slots(body).unwrap();
    assert_eq!(v.len(), 3);
    // 누락 → 계산 생략 + 사유. 후보본은 0으로 대체해 잔여 4,096(한도 전체)로 보였다.
    assert_eq!(v[0].ctx_used, None);
    assert!(v[0].pct().is_none() && v[0].remaining().is_none());
    assert_eq!(v[0].missing_reason(), Some("사용량 미수신"));
    assert!(matches!(v[0].warn(), crate::status::Warn::Ok));
    // 명시적 0 → 정상 계산 (누락과 같은 취급이면 안 된다)
    assert_eq!(v[1].ctx_used, Some(0));
    assert_eq!(v[1].missing_reason(), None);
    assert_eq!(v[1].remaining(), Some(4096));
    assert_eq!(v[1].pct(), Some(0.0));
    // 한도 미수신도 별도 사유로 고지
    assert_eq!(v[2].missing_reason(), Some("한도 값 미수신"));
    assert!(v[2].pct().is_none() && v[2].remaining().is_none());
}

// ═══════════════════════════════════════════════════════════════════════════
// rc2 P1-2카드(t_1e40e7dc): 보관함 이동의 원본 보호 (임시 폴더 주입).
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn 보관함_이동은_동명_충돌과_실패에서_원본을_지킨다() {
    let dir = tmp("p12-keep");
    let kept = dir.join("kept");
    let bak = dir.join("basalt_config.json.bak-gui-20261215-000000-1");
    fs::write(&bak, "원본 내용").unwrap();
    // 1) 성공 경로: 파일이 보관함으로 옮겨지고 원본 자리는 비는다
    crate::move_to_kept(&kept, &bak).expect("정상 이동");
    assert!(!bak.exists(), "이동 후 원본은 삭제되어야 한다");
    assert_eq!(fs::read_to_string(kept.join(bak.file_name().unwrap())).unwrap(), "원본 내용");
    // 2) 동명 충돌: 보관본을 덮지 않고 거부 — 후보본은 Windows rename이
    //    REPLACE_EXISTING이라 지난 보관본이 조용히 사라졌다
    fs::write(&bak, "새 원본").unwrap();
    let e = crate::move_to_kept(&kept, &bak).expect_err("동명 충돌은 거부해야 한다");
    assert!(e.contains("동명"), "사유에 충돌을 명시: {e}");
    assert_eq!(fs::read_to_string(&bak).unwrap(), "새 원본", "충돌 시 원본 보존");
    assert_eq!(
        fs::read_to_string(kept.join(bak.file_name().unwrap())).unwrap(),
        "원본 내용",
        "충돌 시 기존 보관본 보존"
    );
    // 3) 보관함 경로가 파일로 점유된 충돌: 생성 실패를 보고하고 원본은 그대로
    let bad_kept = dir.join("kept-blocked");
    fs::write(&bad_kept, "디렉터리가 아니라 파일").unwrap();
    let e2 = crate::move_to_kept(&bad_kept, &bak).expect_err("생성 실패를 보고해야 한다");
    assert!(e2.contains("실패"), "사유 보고: {e2}");
    assert_eq!(fs::read_to_string(&bak).unwrap(), "새 원본", "어떤 실패에서도 원본 보존");
    fs::remove_dir_all(dir).unwrap();
}

// ═══════════════════════════════════════════════════════════════════════════
// rc2 P1-2카드 재검증(t_6e2adc97): 다른 볼륨 rename 실패 → 복사 폴백의 실측.
// 같은 볼륨 단위 테스트는 절대 ERROR_NOT_SAME_DEVICE 경로를 지나지 않으므로,
// 서로 다른 볼륨의 루트 두 개를 환경변수로 주입할 때만 실행된다. 미설정 시
// 스킵(통과로 계상하지 말 것 — 수동 실측 기록으로만 근거가 된다).
// 실행: BASALT_TEST_XVOL_SRC=<볼륨1 임시루트> BASALT_TEST_XVOL_KEPT=<볼륨2 임시루트>
//       cargo test --release --offline --locked -- 다른_볼륨 -- --nocapture
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn 다른_볼륨_이동은_복사_폴백으로_원본을_옮긴다() {
    let (Some(src_root), Some(kept_root)) = (
        std::env::var_os("BASALT_TEST_XVOL_SRC"),
        std::env::var_os("BASALT_TEST_XVOL_KEPT"),
    ) else {
        eprintln!("SKIP 다른_볼륨_이동은_복사_폴백으로_원본을_옮긴다: BASALT_TEST_XVOL_SRC/KEPT 미설정 (동일 볼륨 환경에서는 rename 폴백 경로를 만들 수 없다)");
        return;
    };
    let (src_root, kept_root) = (PathBuf::from(src_root), PathBuf::from(kept_root));
    fs::create_dir_all(&src_root).unwrap();
    fs::create_dir_all(&kept_root).unwrap();
    // 주입된 두 루트가 실제로 다른 볼륨인지 먼저 검증 — 같으면 이 테스트는
    // 통과해도 근거가 되지 못하므로 일부러 실패시킨다.
    let vol = |p: &PathBuf| -> String {
        p.canonicalize()
            .unwrap_or_else(|e| panic!("루트 해석 실패 {p:?}: {e}"))
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let (vs, vk) = (vol(&src_root), vol(&kept_root));
    assert_ne!(vs, vk, "두 루트가 같은 볼륨({vs}) — 다른 볼륨 실측이 성립하지 않는다");
    let kept = kept_root.join("kept");
    let bak = src_root.join("basalt_config.json.bak-gui-20261215-130000-9");
    fs::write(&bak, "D볼륨 원본 내용").unwrap();
    // 1) 실제 크로스 볼륨 이동: rename이 ERROR_NOT_SAME_DEVICE로 실패하고
    //    복사→크기 확인→원본 삭제가 도는지 검증 (후보본은 여기서 영구 실패였다).
    crate::move_to_kept(&kept, &bak).expect("다른 볼륨 이동이 실패했다 — 복사 폴백이 동작하지 않는다");
    assert!(!bak.exists(), "이동 후 원본 자리는 비어야 한다");
    let dest = kept.join(bak.file_name().unwrap());
    assert_eq!(fs::read_to_string(&dest).unwrap(), "D볼륨 원본 내용", "사본 내용이 달라선 안 된다");
    // 2) 크로스 볼륨 동명 충돌도 원본·보관본 모두 보존 (충돌 거부는 rename 이전이라 볼륨 무관)
    fs::write(&bak, "두 번째 원본").unwrap();
    let e = crate::move_to_kept(&kept, &bak).expect_err("동명 충돌은 볼륨과 무관하게 거부");
    assert!(e.contains("동명"), "사유 명시: {e}");
    assert_eq!(fs::read_to_string(&bak).unwrap(), "두 번째 원본", "원본 보존");
    assert_eq!(fs::read_to_string(&dest).unwrap(), "D볼륨 원본 내용", "보관본 보존");
    fs::remove_file(&bak).unwrap();
    fs::remove_file(&dest).unwrap();
    let _ = fs::remove_dir(&kept);
}

// ═══════════════════════════════════════════════════════════════════════════
// rc2 P1-1카드 재검증(t_82e8768c): 연결 전환 시 구 세션 상태 묶음 소거.
// 후보본은 watch_key 경로가 load_started를, 연결 해제 경로가 load_started와
// slots를 남겼다. 소거 집합은 단일 함수(purge_session_state)로 단위 고정하고,
// 두 경로(watch_key 변경·연결 해제 분기)가 이를 호출하는지는 정적 배선 확인
// (이벤트 루프 자체는 단위 테스트 불가 — 미검증 항목에 명시).
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn 접속_전환은_구_세션의_슬롯과_로딩시각을_함께_비운다() {
    // 더러운 상태 생성: 로딩 표본은 '속도 계산 가능' 직전까지 채운다
    // (소거 후에도 표본이 남아 있으면 속도 재계산으로 들통난다).
    let dirty = || {
        let mut trace = crate::status::LoadTrace::default();
        assert!(trace.push(0.0, Some(10.0)).is_some());
        assert!(trace.push(6.0, Some(40.0)).is_some());
        let (_, rate) = trace.push(10.0, Some(60.0)).unwrap();
        assert!(rate.is_some(), "전제: 속도가 나오는 표본 상태");
        (trace, Some((60.0, rate)), 1234.5f64)
    };
    let dirty_slots = || {
        (
            crate::status::parse_slots(r#"[{"id":0,"n_ctx":4096,"ctx_used":10}]"#)
                .unwrap(),
            Some("슬롯 조회 실패".to_string()),
        )
    };
    // 1) 모델 전환·호스트 변경(watch_key 경로, clear_trends=true): 전부 소거
    let (mut trace, mut prog, mut started) = dirty();
    let (mut slots, mut serr) = dirty_slots();
    let (mut gt, mut ct) = (crate::status::Trend::default(), crate::status::Trend::default());
    gt.push(1.0, 50.0);
    ct.push(1.0, 30.0);
    crate::purge_session_state(
        &mut trace, &mut prog, &mut started, &mut slots, &mut serr, &mut gt, &mut ct, true,
    );
    assert_eq!(started, 0.0, "로딩 시작 시각은 반드시 초기화 (후보본 watch_key 경로 누락)");
    assert!(prog.is_none(), "진행률 표시가 남았다");
    assert!(slots.is_empty() && serr.is_none(), "구 슬롯/사유가 유령으로 남았다");
    assert!(gt.pts.is_empty() && ct.pts.is_empty(), "감시 대상 전환 시 추이도 비운다");
    let (_, rate) = trace.push(20.0, Some(80.0)).unwrap();
    assert!(rate.is_none(), "로딩 표본이 남아 있으면 속도가 재계산된다");
    // 2) 연결 해제(clear_trends=false): 세션 상태는 소거, 로컬 자원 추이는 유지
    let (mut trace, mut prog, mut started) = dirty();
    let (mut slots, mut serr) = dirty_slots();
    let (mut gt, mut ct) = (crate::status::Trend::default(), crate::status::Trend::default());
    gt.push(1.0, 50.0);
    ct.push(1.0, 30.0);
    crate::purge_session_state(
        &mut trace, &mut prog, &mut started, &mut slots, &mut serr, &mut gt, &mut ct, false,
    );
    assert_eq!(started, 0.0);
    assert!(prog.is_none() && slots.is_empty() && serr.is_none());
    assert!(
        !gt.pts.is_empty() && !ct.pts.is_empty(),
        "연 해제만으로 로컬 측정 이력을 지우면 안 된다"
    );
}

// ---------------------------------------------------------------------------
// RC2 재검수 카드(t_077b570a) — P0 기동 실패·복구 오인 차단, P1 Python 진단 중복
// ---------------------------------------------------------------------------

/// P1: diagnose의 중복검사 키와 표시 제목 일치(수정 전: 키가 달라 seen_title
/// 영구 미히트 → 반복 줄마다 중복 출력). 두 종류 오류를 반복·교차 입력해도
/// 종류별 Exactly 한 번만 나와야 한다.
#[test]
fn 재검수_p1_파이썬_오류는_종류별_한_번만_출력() {
    use crate::status::diagnose;
    let lines: Vec<String> = [
        "ModuleNotFoundError: No module named 'numpy'",
        "basalt serve: error: cannot run python: No such file or directory",
        "ModuleNotFoundError: No module named 'torch'",
        "python.exe: No such file or directory",
        "ModuleNotFoundError: No module named 'av'",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = diagnose(&lines);
    let titles: Vec<&str> = out.iter().map(|(t, _)| t.as_str()).collect();
    let pkg = titles.iter().filter(|t| **t == "Python 패키지 누락").count();
    let path = titles.iter().filter(|t| **t == "Python 실행 실패").count();
    assert_eq!(pkg, 1, "패키지 누락이 반복 줄마다 중복 출력됨: {titles:?}");
    assert_eq!(path, 1, "Python 실행 실패가 중복 출력됨: {titles:?}");
}

/// P0-①: 포트 대기 소진은 명시적 실패(수정 전: 루프 종료 후 Ok → 실패한
/// 기동이 복구 대기 티켓에 성공으로 새어 들었다). 느린 로딩(포트 개방 후
/// Loading)과 포트 미개방을 구별한다.
#[test]
fn 재검수_p0_포트_대기_소진은_명시적_실패() {
    use crate::{decide_port_wait, PortWait};
    // 여유 남아·미관측 → 대기 유지 (느린 로딩 오폐칭 방지)
    assert_eq!(decide_port_wait(None, None, 8080, true), PortWait::Wait);
    // 포트 개방 → 각인할 리스너 pid와 함께 성공
    assert_eq!(decide_port_wait(None, Some(222), 8080, true), PortWait::Opened(222));
    // 자식 종료 → 리스너가 보여도 실패 우선(죽은 래퍼 시도의 포트는 증거 아님)
    assert!(matches!(
        decide_port_wait(Some("exit code: 1"), Some(222), 8080, true),
        PortWait::Failed(_)
    ));
    // 소진(예산 없음·리스너 없음) → 실패. 수정 전 여기가 Ok였다.
    match decide_port_wait(None, None, 8080, false) {
        PortWait::Failed(msg) => assert!(msg.contains("기동 실패"), "{msg}"),
        other => panic!("소진은 명시적 실패여야 한다: {other:?}"),
    }
}

/// P0-②: 확정 판정에 리스너 신원이 필요하다(수정 전: 호스트/포트/모델만
/// 보고 확정 → 같은 포트·모델의 다른 프로세스나 이전 시도 지연 응답을
/// 구별 못 함). 타임아웃 뒤 동일 모델 Ready(=Foreign/Unproven), 다른
/// 리스너(Foreign), 정상 성공(Confirm)을 각각 회귀 검증한다.
#[test]
fn 재검수_p0_리스너_신원_없으면_확정_금지() {
    use crate::LaunchProof;
    let now = 1_000.0;
    let a = PathBuf::from("D:\\fake\\basalt_a");
    let mut pg = sample_pg(now);
    // 1) 티켓에 각인된 신원 없음(예: 타임아웃 뒤 등장한 동일 모델 Ready) → 보류
    pg.launch = None;
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "8080", "Flash-X", Some(222), true),
        GoodVerdict::Unproven
    );
    // 2) 각인됨·현재 리스너 조회 실패(신원 증명 불가) → 확정 금지
    pg.launch = Some(LaunchProof { wrapper: 111, listener: 222 });
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "8080", "Flash-X", None, false),
        GoodVerdict::Unproven
    );
    // 3) 현재 리스너가 다른 프로세스(타 프로그램 점유/이전 시도 잔존) → 확정 금지
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "8080", "Flash-X", Some(999), false),
        GoodVerdict::Foreign
    );
    // 4) 같은 pid이나 래퍼→리스너 혈연 미확인 → 확정 금지
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "8080", "Flash-X", Some(222), false),
        GoodVerdict::Unproven
    );
    // 5) 정상 기동 성공 경로: 각인 + 현재 리스너 일치 + 혈연 확인 → Confirm
    assert_eq!(
        judge_good(&pg, now, &a, "127.0.0.1", "8080", "Flash-X", Some(222), true),
        GoodVerdict::Confirm
    );
}

/// P0-③: 워커 통지 세대 대조 — 기동 세대 교체 후 도착하는 이전 세대
/// Finished/LaunchProof는 현재 상태를 덮지 못하고, 기동 실패(Err)는
/// 정확히 '이 시도'의 티켓만 폐기한다(다른 세대 티켓은 불침범).
#[test]
fn 재검수_p0_워커_통지_세대_대조() {
    use crate::{accept_worker_event, finished_clears_ticket, stamp_launch, LaunchProof};
    let mut pg = Some(sample_pg(1_000.0)); // sample_pg의 attempt = 7
    // 세대 수렴: 현재 시도(7)만 수용, 구 세대(6)는 폐기
    assert!(accept_worker_event(7, 7));
    assert!(!accept_worker_event(6, 7), "이전 세대 통지가 통과했다");
    // 신원 각인은 자기 시도만; 구 세대 각인 시도와 실패 통지는 불침범
    assert!(stamp_launch(&mut pg, 7, LaunchProof { wrapper: 111, listener: 222 }));
    assert_eq!(pg.as_ref().unwrap().launch.map(|p| p.listener), Some(222));
    assert!(!stamp_launch(&mut pg, 6, LaunchProof { wrapper: 1, listener: 2 }),
        "구 세대 각인이 통과했다");
    assert_eq!(pg.as_ref().unwrap().launch.map(|p| p.listener), Some(222));
    assert!(finished_clears_ticket(&pg, 7, false), "자기 세대의 실패가 티켓을 폐기해야 한다");
    assert!(!finished_clears_ticket(&pg, 6, false), "구 세대 실패가 현재 티켓을 죽인다");
    assert!(!finished_clears_ticket(&pg, 7, true), "성공 통지는 티켓을 폐기하지 않는다");
    assert!(!finished_clears_ticket(&None, 7, false), "티켓 없음에 폐기 없음");
}

#[test]
fn dotted_model_identity() {
    let mut pg = sample_pg(1.0);
    pg.cfg = json!({"models":[{"alias":"Qwen3.8-KO","model":"Qwen3.8-KO.basalt"},
        {"alias":"org/Name.gguf","model":"other.gguf"}]});
    pg.expects = expected_models(&pg.cfg);
    let verdict = |m| judge_good(&pg, 2.0, &pg.base, &pg.host, &pg.port, m, Some(222), true);
    for name in ["Qwen3.5-OTHER", "Qwen3", "Name", "org/Name", "Qwen3.8-KO.gguf"] {
        assert_eq!(verdict(name), GoodVerdict::KeepWaiting, "{name}");
    }
    for name in ["Qwen3.8-KO", "Qwen3.8-KO.basalt", "org/Name.gguf", "other"] {
        assert_eq!(verdict(name), GoodVerdict::Confirm, "{name}");
    }
}

#[test]
fn restart_discards_delayed_ready_and_slots_before_recovery() {
    use crate::{bench, Ev, Shared};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let dir = tmp("poll-epoch");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut sh = Shared {
        paths: Paths::new(&dir), host: "127.0.0.1".into(), port: port.to_string(),
        poll_epoch: 0, log_path: None, log_pos: 0, wake: false,
    };
    let mut pg = sample_pg(win::now_unix());
    pg.base = dir.clone();
    pg.port = sh.port.clone();
    let previous = bench::LastGood { value: other_cfg(), at: 1.0, why: "prior".into() };
    bench::save_recovery_at(&dir, &dir, &previous).unwrap();
    let file = dir.join("recovery").join(format!("{}.json", bench::install_key(&dir)));
    let prior = fs::read(&file).unwrap();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0; 1024];
            assert!(socket.read(&mut buf).unwrap() > 0);
            let body = json!({"service":"basalt", "loaded":true, "model":"Flash-X", "uptime_s":10});
            write!(socket, "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n{body}").unwrap();
        }
    });
    let poll = |sh: &Shared| {
        let key = sh.poll_key();
        let snap = crate::basalt::poll_status(&key.host, port).unwrap();
        Ev::Status(key, Some(snap))
    };
    let old = poll(&sh);
    let slots = Ev::Slots(sh.poll_key(), Ok(vec![]));
    let offline = Ev::Status(sh.poll_key(), None);
    assert!(sh.accepts(&old, false));
    assert!(!sh.accepts(&old, true));
    sh.invalidate_polls();
    assert!(!sh.accepts(&slots, false));
    assert!(!sh.accepts(&offline, false));
    let mut pending = Some(pg);
    let mut deliver = |ev: Ev| {
        if !sh.accepts(&ev, false) { return false; }
        let Ev::Status(key, Some(d)) = ev else { panic!() };
        let s = crate::status::parse_status_value(&d, true);
        assert!(s.phase.is_ready());
        let pg = pending.take().unwrap();
        assert_eq!(judge_good(&pg, win::now_unix(), &dir, &key.host, &key.port,
            &s.model, Some(222), true), GoodVerdict::Confirm);
        let good = bench::LastGood { value: pg.cfg, at: win::now_unix(), why: "ready".into() };
        bench::save_recovery_at(&dir, &dir, &good).unwrap();
        true
    };
    assert!(!deliver(old));
    assert_eq!(fs::read(&file).unwrap(), prior);
    assert!(deliver(poll(&sh)));
    assert!(pending.is_none());
    assert_ne!(fs::read(file).unwrap(), prior);
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

