use super::bench;
use super::hw;
use super::{
    apply_cfg_edit, basalt::*, g_host, g_num, splice_utf16, validate_option, win, Path, Value,
};
use serde_json::json;
use std::fs;

fn form(cfg: &Value) -> Form {
    Form {
        host: g_host(&cfg["server"]),
        port: g_num(&cfg["server"], "port", "8080"),
        ctx: g_num(&cfg["engine"], "max-context", ""),
        vram: g_num(&cfg["engine"], "vram-reserve-mib", ""),
    }
}

#[test]
fn model_order_and_distinct_paths() {
    let cfg = json!({"models":[{"model":"../data/a.basalt","alias":"external","kv":"fp16"},{"model":"models/a.basalt","temperature":0}]});
    let rows = build_rows(&Paths::new(Path::new("example")), &cfg);
    assert_eq!(rows.len(), 2);
    assert_eq!(edited_config(&cfg, &rows, &form(&cfg)).unwrap(), cfg);
}
#[test]
fn empty_and_duplicate_models() {
    let cfg =
        json!({"models":[{"model":"a.basalt","alias":"dup"},{"model":"b.basalt","alias":"dup"}]});
    let rows = build_rows(&Paths::new(Path::new("example")), &cfg);
    assert!(edited_config(&cfg, &rows, &form(&cfg)).is_err());
    assert!(edited_config(&cfg, &[], &form(&cfg)).is_err());
}
#[test]
fn server_limits() {
    let cfg = json!({"models":[{"model":"m.basalt"}]});
    let rows = build_rows(&Paths::new(Path::new("example")), &cfg);
    let mut f = form(&cfg);
    for invalid in ["0", "65536", "xyz"] {
        f.port = invalid.into();
        assert!(edited_config(&cfg, &rows, &f).is_err());
    }
    f.port = "65535".into();
    f.ctx = "0".into();
    assert!(edited_config(&cfg, &rows, &f).is_err());
    f.ctx = "8192".into();
    f.vram = "0".into();
    assert_eq!(
        edited_config(&cfg, &rows, &f).unwrap()["engine"]["vram-reserve-mib"],
        0
    );
}
#[test]
fn finite_temperature() {
    for invalid in ["NaN", "inf", "-1", "abc"] {
        assert!(temperature(invalid).is_err());
    }
    assert_eq!(temperature("").unwrap(), None);
    assert_eq!(temperature("0.8").unwrap(), Some(0.8));
}
#[test]
fn engine_values() {
    for value in ["off", "dynamic", "cpu", "0", "1", ""] {
        assert!(validate_option("engine.vision", value).is_ok());
    }
    assert!(validate_option("engine.vision", "static").is_err());
    assert!(validate_option("engine.expert-cache", "auto").is_ok());
    for value in ["0", "65", "1.2"] {
        assert!(validate_option("engine.max-running", value).is_err());
    }
    let mut cfg = json!({});
    apply_cfg_edit(&mut cfg, "engine.vision", "0");
    assert_eq!(cfg["engine"]["vision"], "0");
    apply_cfg_edit(&mut cfg, "engine.vision", "");
    assert!(cfg["engine"].get("vision").is_none());
}
#[test]
fn backup_on_change_only() {
    let dir = std::env::temp_dir().join(format!(
        "basalt-gui-test-{}-{}",
        std::process::id(),
        win::now_unix()
    ));
    fs::create_dir(&dir).unwrap();
    let paths = Paths::new(&dir);
    let cfg = json!({"models":[{"model":"x.basalt"}]});
    fs::write(&paths.config, cfg.to_string()).unwrap();
    assert!(!save_config(&paths, &cfg, &cfg).unwrap());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let mut next = cfg.clone();
    next["engine"] = json!({"spec":8});
    assert!(save_config(&paths, &cfg, &next).unwrap());
    assert_eq!(load_config(&paths).0, next);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    assert!(save_config(&paths, &cfg, &cfg).is_err());
    fs::write(&paths.config, "{").unwrap();
    assert!(save_config(&paths, &next, &cfg).is_err());
    assert_eq!(fs::read_to_string(&paths.config).unwrap(), "{");
    for file in fs::read_dir(&dir).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
#[test]
fn unicode_edit() {
    let mut value = "가😀끝".to_owned();
    let mut caret = 3;
    splice_utf16(&mut value, 2..3, "", &mut caret);
    assert_eq!((value.as_str(), caret), ("가끝", 1));
}
#[test]
fn local_install_read_only() {
    let Some(base) = std::env::var_os("BASALT_TEST_ROOT") else {
        return;
    };
    let paths = Paths::new(Path::new(&base));
    let (cfg, note) = load_config(&paths);
    assert!(note.is_none());
    let rows = build_rows(&paths, &cfg);
    assert_eq!(edited_config(&cfg, &rows, &form(&cfg)).unwrap(), cfg);
    let report = scan_deps(&req_file_of("", &paths), &paths.venv_py);
    assert!(!report.lines.is_empty(), "{}", report.summary);
}

// ---------------- v1.2.0 1단계: 프리셋 회귀 테스트 ----------------
use super::presets;
use std::collections::HashSet;

#[test]
fn catalog_loads_completely() {
    let (list, warns) = presets::parse_catalog(presets::CATALOG_JSON);
    assert!(warns.is_empty(), "손상 항목: {warns:?}");
    assert_eq!(list.len(), 51);
    assert_eq!(
        list.iter().filter(|p| p.kind == presets::KIND_NOW).count(),
        1
    );
    assert_eq!(
        list.iter().filter(|p| p.kind == presets::KIND_DOC).count(),
        3
    );
    assert_eq!(
        list.iter()
            .filter(|p| p.kind == presets::KIND_DESIGN)
            .count(),
        47
    );
    assert_eq!(
        list.iter()
            .filter(|p| p.kind == presets::KIND_NOW && !p.personal)
            .count(),
        1
    );
    assert_eq!(
        list.iter()
            .map(|p| p.family.clone())
            .collect::<HashSet<_>>()
            .len(),
        12
    );
    assert_eq!(
        list.iter()
            .map(|p| p.pack.clone())
            .collect::<HashSet<_>>()
            .len(),
        22,
        "pack은 config 경로 기준"
    );
    let codes: HashSet<&str> = list.iter().map(|p| p.code.as_str()).collect();
    assert_eq!(codes.len(), 51, "code는 고유해야 합니다");
    for p in &list {
        assert!(
            !p.title.is_empty() && !p.guide.is_empty(),
            "{} 본문 필수",
            p.code
        );
        assert_eq!(p.config["models"].as_array().map(|a| a.len()), Some(1));
    }
}

#[test]
fn catalog_corrupt_entry_skipped_others_kept() {
    let good = json!({"code":"ok-one","title":"좋음","guide":"g","kind":"설계안",
        "model":"m.basalt","config":{"version":2,"models":[{"model":"m.basalt"}]}});
    let bad = json!({"code":"bad-one","title":"나쁨"}); // config 없음
    let src = format!("{{\"presets\":[{good},{bad},\"문자열-오염\",{{\"code\":\"ok-two\",\"title\":\"둘\",\"guide\":\"g\",\"config\":{{\"version\":2,\"models\":[{{\"model\":\"m2.basalt\"}}]}}}}]}}");
    let (out, warns) = presets::parse_catalog(&src);
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(warns.len(), 2, "{warns:?}");
    assert!(out.iter().any(|p| p.code == "ok-one") && out.iter().any(|p| p.code == "ok-two"));
}

#[test]
fn catalog_duplicate_codes_fixed() {
    let one = |t: &str| json!({"code":"dup","title":t,"guide":"g","config":{"version":2,"models":[{"model":"m.basalt"}]}});
    let src = format!(
        "{{\"presets\":[{},{},{}]}}",
        one("가"),
        one("나"),
        one("다")
    );
    let (out, warns) = presets::parse_catalog(&src);
    assert_eq!(out.len(), 3);
    assert!(!warns.is_empty(), "중복 코드는 기록해야 합니다");
    let codes: HashSet<&str> = out.iter().map(|p| p.code.as_str()).collect();
    assert_eq!(
        codes.len(),
        3,
        "코드가 고유하게 보정되어야 합니다: {:?}",
        out.iter().map(|p| &p.code).collect::<Vec<_>>()
    );
}

#[test]
fn external_import_rejects_commands_and_secrets() {
    for k in [
        "cmd",
        "command",
        "exec",
        "script",
        "env",
        "token",
        "password",
        "Authorization",
        "X-API-Key",
        "api_key",
    ] {
        let src = json!({"version":2,"models":[{"model":"m.basalt",(k):"evil"}]});
        assert!(
            presets::parse_external(&src, "나쁜설정").is_err(),
            "{k}는 거부해야 합니다"
        );
    }
    let src = json!({"version":2,"server":{"token":"x"},"models":[{"model":"m.basalt"}]});
    assert!(
        presets::parse_external(&src, "토큰설정").is_err(),
        "서버 토큰 거부"
    );
    let src = json!({"version":2,"models":[{"model":"a.basalt"},{"model":"b.basalt"}]});
    assert!(
        presets::parse_external(&src, "두개").is_err(),
        "모델 2개 이상 거부"
    );
    let src = json!({"version":3,"models":[{"model":"m.basalt"}]});
    assert!(
        presets::parse_external(&src, "버전3").is_err(),
        "version 3 거부"
    );
    let src = json!({"version":2,"hacker":{"run":1},"models":[{"model":"m.basalt"}]});
    assert!(
        presets::parse_external(&src, "미확인").is_err(),
        "미확인 최상위 키 거부"
    );
    let src = json!({"version":2,"server":{"port":"8081"},"models":[{"model":"m.basalt","temperature":0.5}]});
    let p = presets::parse_external(&src, "내 설정").unwrap();
    assert!(p.personal && p.kind == presets::KIND_PERSONAL);
    assert_eq!(p.config["server"]["port"], "8081");
}

#[test]
fn apply_plan_preserves_server_paths_aliases_and_other_models() {
    let cfg = json!({
        "version": 2,
        "server": {"host":"127.0.0.1","port":"8080","proxy-mode":false},
        "engine": {"spec":"auto","vram-reserve-mib":"20000"},
        "models": [
            {"model":"models/keep-me.basalt","alias":"keep","enabled":true,"temperature":0.7},
            {"model":"models/other.basalt","alias":"other","enabled":false}
        ]
    });
    let preset_src = json!({
        "version": 2,
        "server": {"host":"0.0.0.0","port":"9090"},
        "engine": {"flash-attn":"on"},
        "models": [{"model":"models/keep-me.basalt","temperature":0.2,"chat-template":"newtpl",
            "chat-template-aliases":["b"],"eos":["</s>"],"rope":100000,"extra-key":"keepme"}]
    });
    let p = presets::parse_external(&preset_src, "지정 프리셋").unwrap();
    let merged = cfg.clone();
    let mut rows = build_rows(&Paths::new(Path::new("example")), &merged);
    assert_eq!(rows.len(), 2);
    let plan = presets::plan_apply(
        &p,
        &merged,
        &rows[0].path,
        rows[0].entry.as_ref(),
        rows[0].enabled,
        &rows[0].temp.clone(),
    );
    // 서버 값은 적용 대상이 아니라 '보존' 확인 줄로만 표시
    assert!(plan.model.iter().all(|(k, _)| k != "host" && k != "port"));
    assert!(
        plan.diff
            .iter()
            .any(|d| d.zone == "server" && d.new.contains("보존")),
        "{:?}",
        plan.diff
    );
    presets::apply_plan(&plan, &mut rows, 0).unwrap();
    let form2 = Form {
        host: g_host(&merged["server"]),
        port: g_num(&merged["server"], "port", "8080"),
        ctx: g_num(&merged["engine"], "max-context", ""),
        vram: g_num(&merged["engine"], "vram-reserve-mib", ""),
    };
    let final_cfg = edited_config(&merged, &rows, &form2).unwrap();
    assert_eq!(
        final_cfg["server"]["host"], cfg["server"]["host"],
        "서버 호스트는 절대 바뀌면 안 됩니다"
    );
    assert_eq!(
        final_cfg["server"]["proxy-mode"], cfg["server"]["proxy-mode"],
        "서버 프록시 설정 유지"
    );
    assert_eq!(
        final_cfg["server"]["port"].as_u64(),
        cfg["server"]["port"]
            .to_string()
            .trim_matches('"')
            .parse::<u64>()
            .ok(),
        "포트 값 유지(폼이 숫자 타입으로 정규화하는 것은 기존 동작)"
    );
    assert_eq!(
        final_cfg["models"].as_array().unwrap().len(),
        2,
        "모델 개수 유지"
    );
    assert_eq!(
        final_cfg["models"][1], cfg["models"][1],
        "다른 모델은 원본 그대로"
    );
    let m0 = &final_cfg["models"][0];
    assert_eq!(m0["alias"], "keep", "별칭 유지");
    assert_eq!(m0["model"], "models/keep-me.basalt", "경로 유지");
    assert_eq!(m0["temperature"], 0.2);
    assert_eq!(m0["chat-template"], "newtpl");
    assert_eq!(m0["chat-template-aliases"].as_array().unwrap()[0], "b");
    assert_eq!(m0["eos"].as_array().unwrap()[0], "</s>");
    assert_eq!(m0["rope"], 100000);
    assert_eq!(m0["extra-key"], "keepme", "프리셋의 추가 키도 반영");
    assert_eq!(m0["flash-attn"], "on");
    assert_eq!(
        final_cfg["engine"]["spec"], "auto",
        "프리셋이 지정하지 않은 engine 키는 유지"
    );
}

#[test]
fn backup_restore_regression() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-bk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let paths = Paths::new(&dir);
    let v1 = json!({"version":2,"models":[{"model":"a.basalt"}],"server":{"port":"8080"}});
    let v2 = json!({"version":2,"models":[{"model":"a.basalt"}],"server":{"port":"9090"}});
    fs::write(&paths.config, v1.to_string()).unwrap();
    assert!(save_config(&paths, &v1, &v2).unwrap());
    assert_eq!(load_config(&paths).0, v2);
    let backs = list_backups(&paths);
    assert_eq!(backs.len(), 1);
    restore_backup(&paths, &v2, &backs[0]).unwrap();
    assert_eq!(load_config(&paths).0, v1, "복원 후 원본 값");
    assert_eq!(list_backups(&paths).len(), 2, "복원 직전 설정도 백업");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn personal_save_roundtrip_and_favorite_first() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-pers-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let p = presets::parse_external(
        &json!({"version":2,"models":[{"model":"m.basalt","temperature":0.4}]}),
        "나만의",
    )
    .unwrap();
    assert!(p.personal);
    let code = p.code.clone();
    let store = presets::PersonalStore {
        presets: vec![p.clone()],
        favorites: vec![code.clone()],
    };
    presets::save_personal(&dir, &store).unwrap();
    let (loaded, warns) = presets::load_personal(&dir);
    assert!(warns.is_empty(), "{warns:?}");
    assert_eq!(loaded.presets.len(), 1);
    assert_eq!(loaded.presets[0].code, code);
    assert_eq!(loaded.favorites, vec![code.clone()], "즐겨찾기 유지");
    // 같은 코드 재저장 → 중복 아님(교체)
    let store2 = presets::PersonalStore {
        presets: vec![p],
        favorites: vec![code.clone()],
    };
    presets::save_personal(&dir, &store2).unwrap();
    let (loaded2, _) = presets::load_personal(&dir);
    assert_eq!(loaded2.presets.len(), 1);
    // 병합 목록에서 즐겨찾기 개인이 맨 앞
    let (cat, _) = presets::parse_catalog(presets::CATALOG_JSON);
    let mut all = cat.clone();
    all.extend(loaded2.presets.clone());
    let opts = presets::filter_options(&all);
    let f = presets::Filters {
        q: String::new(),
        kind: 0,
        family: 0,
        pack: 0,
        gpu: 0,
        ram: 0,
        usef: 0,
        fav: false,
    };
    let order = presets::filter_presets(&all, &f, &[code.clone()], &opts);
    assert_eq!(order.len(), all.len());
    assert!(
        all[order[0]].personal && all[order[0]].code == code,
        "즐겨찾기 개인 프리셋 우선"
    );
    // 즐겨찾기 필터
    let f_fav = presets::Filters { fav: true, ..f };
    let only = presets::filter_presets(&all, &f_fav, &[code], &opts);
    assert_eq!(only.len(), 1);
    // 현재 초안 → 개인 캡처
    let cap = presets::capture_personal(
        "내 초안",
        &json!({"version":2,"engine":{"spec":"8bit"}}),
        &json!({"model":"x.basalt","alias":"na"}),
        "0.7",
    )
    .unwrap();
    assert!(cap.personal && cap.kind == presets::KIND_PERSONAL);
    assert_eq!(cap.config["models"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

// ---------------- v1.2 2단계: 사양 감지와 추천 (가상 입력 검증) ----------------

fn healthy(cards: Vec<(f64, Option<(u32, u32)>)>) -> hw::Spec {
    hw::Spec {
        source: hw::Source::Auto,
        cards: cards
            .iter()
            .map(|(g, cc)| hw::Card {
                name: Some(format!("TEST {g}G")),
                cc: *cc,
                total_gib: Some(*g),
                free_gib: Some(*g),
            })
            .collect(),
        ram_total_gib: Some(256.0),
        ram_free_gib: Some(200.0),
        driver: Some("591.86".into()),
        cuda_driver: Some("13.2".into()),
        cuda_runtime: vec!["cudart64_13.dll".into()],
        runtime_scanned: true,
        threads: Some(24),
        cores: Some(16),
    }
}

fn catalog() -> Vec<presets::Preset> {
    presets::parse_catalog(presets::CATALOG_JSON).0
}

fn verdict_of(all: &[presets::Preset], spec: &hw::Spec, code: &str) -> hw::Verdict {
    let p = all
        .iter()
        .find(|p| p.code == code)
        .unwrap_or_else(|| panic!("카탈로그에 {code} 없음"));
    hw::check_preset(p, spec)
}

fn fake(family: &str, mode: &str, gpus: &[u64], ram: Option<u64>, ctx: u64) -> presets::Preset {
    presets::Preset {
        code: "TST".into(),
        title: "테스트".into(),
        model: "t.basalt".into(),
        family: family.into(),
        pack: "t.basalt".into(),
        kind: "설계안".into(),
        note: String::new(),
        guide: String::new(),
        gpus: gpus.to_vec(),
        ram,
        mode: mode.into(),
        img: false,
        parallel: 1,
        kv: "fp8".into(),
        ctx,
        config: json!({"version": 2}),
        personal: false,
    }
}

#[test]
fn hw_goal_list_and_uncertainty_notes() {
    assert_eq!(hw::GOALS.len(), 8);
    for name in [
        "전체",
        "메모리 절약",
        "속도",
        "품질",
        "긴 문맥",
        "코딩",
        "이미지",
        "동시 요청",
    ] {
        assert!(
            hw::GOALS.iter().any(|(n, _)| *n == name),
            "목적 '{name}' 누락"
        );
    }
    // 근거 없는 속도·품질 보장을 금지하는 고지를 각 목적에 붙인다(TASK).
    assert!(hw::goal_note(hw::Goal::Speed).contains("측정되지"));
    assert!(hw::goal_note(hw::Goal::Quality).contains("측정되지"));
    assert!(hw::goal_note(hw::Goal::Parallel).contains("미측정"));
    assert!(hw::goal_note(hw::Goal::LongCtx).contains("미검증"));
}

#[test]
fn hw_single_card_sizes_fit() {
    let all = catalog();
    for size in [8u64, 12, 16, 32, 96] {
        let mut spec = healthy(vec![(size as f64, Some((12, 0)))]);
        spec.ram_total_gib = Some(640.0);
        spec.ram_free_gib = Some(600.0);
        let matching: Vec<&presets::Preset> = all
            .iter()
            .filter(|p| p.mode == "single" && p.gpus == vec![size])
            .collect();
        assert!(
            !matching.is_empty(),
            "{size}GB 단일 카드 프리셋이 카탈로그에 없어요"
        );
        let passes = matching
            .iter()
            .any(|p| hw::check_preset(p, &spec).fit != hw::Fit::No);
        assert!(
            passes,
            "{size}GB 카드에서 {size}GB 요구 프리셋이 전부 제외됨 — 카드별 짝지음 오류"
        );
    }
}

#[test]
fn hw_vram_is_paired_per_card_not_summed() {
    // 총 48 GiB 단일 카드: 요구 [24,24]는 총합은 같아도 카드 수가 모자라 제외된다(총합 합산 금지).
    let spec = healthy(vec![(48.0, Some((12, 0)))]);
    let v = hw::check_preset(
        &fake("Qwen3.8-Flash-Next", "peer", &[24, 24], Some(64), 32),
        &spec,
    );
    assert_eq!(v.fit, hw::Fit::No);
    assert!(
        v.reasons.iter().any(|r| r.contains("GPU가 2장 필요")),
        "사유: {:?}",
        v.reasons
    );
    // 요구 32 ↔ 실제 48(단일)는 통과 — 총합이 아니라 카드별 실제 용량으로만 판단한다.
    let v2 = hw::check_preset(
        &fake("Qwen3.8-Flash-Next", "single", &[32], Some(64), 32),
        &spec,
    );
    assert_ne!(v2.fit, hw::Fit::No);
}

#[test]
fn hw_mixed_32_16_pairing() {
    let all = catalog();
    let spec = healthy(vec![(32.0, Some((12, 0))), (16.0, Some((12, 0)))]);
    assert_eq!(
        verdict_of(&all, &spec, "21").fit,
        hw::Fit::Ok,
        "32+16 peer(근거 있음)가 Ok여야 합니다"
    );
    assert_eq!(verdict_of(&all, &spec, "44").fit, hw::Fit::Ok);
    let v = verdict_of(&all, &spec, "22"); // 요구 [32,32] — 두 번째 카드 16GiB로는 부족
    assert_eq!(v.fit, hw::Fit::No);
    assert!(
        v.reasons.iter().any(|r| r.contains("VRAM 부족")),
        "사유: {:?}",
        v.reasons
    );
}

#[test]
fn hw_dual_16_16() {
    let all = catalog();
    let spec = healthy(vec![(16.0, Some((12, 0))), (16.0, Some((12, 0)))]);
    assert_eq!(verdict_of(&all, &spec, "42").fit, hw::Fit::Ok);
    assert_eq!(verdict_of(&all, &spec, "49").fit, hw::Fit::Ok);
    let v39 = verdict_of(&all, &spec, "39"); // RAM 미지정 → 요구량 미확정(확인 필요)
    assert_eq!(v39.fit, hw::Fit::Warn);
    assert!(v39.reasons.iter().any(|r| r.contains("RAM 미지정")));
    assert_eq!(verdict_of(&all, &spec, "21").fit, hw::Fit::No); // 요구 [32,16]은 16+16에서 제외
}

#[test]
fn hw_insufficient_ram_blocks_and_warns() {
    let all = catalog();
    let mut tight = healthy(vec![(32.0, Some((12, 0)))]);
    tight.ram_total_gib = Some(64.0);
    let v = verdict_of(&all, &tight, "01"); // RAM 요구 192
    assert_eq!(v.fit, hw::Fit::No);
    assert!(
        v.reasons.iter().any(|r| r.contains("RAM 부족")),
        "사유: {:?}",
        v.reasons
    );
    let mut near = healthy(vec![(32.0, Some((12, 0)))]);
    near.ram_total_gib = Some(196.0);
    let v2 = verdict_of(&all, &near, "01");
    assert_eq!(v2.fit, hw::Fit::Warn);
    assert!(v2.reasons.iter().any(|r| r.contains("여유가 8 GiB 미만")));
}

#[test]
fn hw_unsupported_gpu_excludes_everything() {
    let all = catalog();
    // Turing(7,5)·Ada(8,9)·Arm Blackwell(12,1) 주 카드는 Windows x64 빌드에서 전부 거부(docs/platforms.md)
    for cc in [(7u32, 5u32), (8, 9), (12, 1)] {
        let spec = healthy(vec![(32.0, Some(cc))]);
        let vs = hw::recommend(&spec, &all);
        assert!(
            vs.iter().all(|v| v.fit == hw::Fit::No),
            "{cc:?} 주 카드에서 통과 항목이 있어요"
        );
    }
}

#[test]
fn hw_detect_failure_stays_conservative() {
    let all = catalog();
    let spec = hw::Spec::unknown(hw::Source::Auto);
    let vs = hw::recommend(&spec, &all);
    assert!(
        vs.iter().all(|v| v.fit != hw::Fit::Ok),
        "감지 실패 상태에서 확신(Ok)은 금지"
    );
    let v = verdict_of(&all, &spec, "01");
    assert_eq!(v.fit, hw::Fit::Warn);
    assert!(v.reasons.iter().any(|r| r.contains("GPU 확인 불가")));
    assert!(v.reasons.iter().any(|r| r.contains("드라이버")));
}

#[test]
fn hw_variant_pack_and_context_limits() {
    let spec = healthy(vec![(32.0, Some((12, 0)))]);
    let v = hw::check_preset(
        &fake("Qwen3.8-Flash-Next", "single", &[32, 16], None, 32),
        &spec,
    );
    assert!(
        v.reasons.iter().any(|r| r.contains("변형 팩")),
        "사유: {:?}",
        v.reasons
    );
    let v2 = hw::check_preset(
        &fake("Qwen3.8-Flash-Next", "tensor", &[32], None, 32),
        &spec,
    );
    assert_eq!(v2.fit, hw::Fit::No);
    assert!(v2
        .reasons
        .iter()
        .any(|r| r.contains("지원되지 않는 GPU 모드")));
    let v3 = hw::check_preset(&fake("Qwen4-35B-A3B", "peer", &[32, 32], None, 32), &spec);
    assert!(
        v3.reasons.iter().any(|r| r.contains("지원하지 않습니다")),
        "사유: {:?}",
        v3.reasons
    );
    let v4 = hw::check_preset(&fake("Qwen3.8-Flash-Next", "single", &[], None, 32), &spec);
    assert_eq!(v4.fit, hw::Fit::Warn);
    assert!(v4.reasons.iter().any(|r| r.contains("변형 팩 확인 필요")));
    let v5 = hw::check_preset(
        &fake("Qwen3.8-Flash-Next", "single", &[32], None, 512),
        &spec,
    );
    assert!(v5.reasons.iter().any(|r| r.contains("최대 문맥 초과")));
}

#[test]
fn hw_unknown_model_excluded_conservatively() {
    let spec = healthy(vec![(32.0, Some((12, 0)))]);
    let v = hw::check_preset(
        &fake("Unknown-Family-9000", "single", &[32], None, 32),
        &spec,
    );
    assert_eq!(v.fit, hw::Fit::No);
    assert!(v.reasons.iter().any(|r| r.contains("미확인 모델")));
}

#[test]
fn hw_manual_input_is_separate_and_validated() {
    let all = catalog();
    let spec = hw::parse_manual("RTX 5090=32, RTX 4060=16", "256", "591.86", 0).unwrap();
    assert_eq!(spec.source, hw::Source::Manual);
    assert_eq!(spec.cards.len(), 2);
    assert_eq!(spec.cards[1].total_gib, Some(16.0));
    assert!(
        !spec.runtime_scanned,
        "수동 사양은 이 PC PATH를 검사하지 않습니다"
    );
    let v = verdict_of(&all, &spec, "21");
    assert_ne!(v.fit, hw::Fit::No);
    assert!(
        v.reasons.iter().any(|r| r.contains("수동 입력 사양 기준")),
        "이 PC 자동 적용 금지 고지 필수: {:?}",
        v.reasons
    );
    assert!(
        hw::parse_manual("abc", "", "", 0).is_err(),
        "읽을 수 없는 VRAM 값은 거부"
    );
    let old_drv = hw::parse_manual("32", "256", "550.54", 0).unwrap();
    let v2 = verdict_of(&all, &old_drv, "01");
    assert_eq!(v2.fit, hw::Fit::No);
    assert!(v2.reasons.iter().any(|r| r.contains("R580 이상")));
    let unknown_arch = hw::parse_manual("32", "256", "", 2).unwrap();
    let v3 = verdict_of(&all, &unknown_arch, "01");
    assert_eq!(v3.fit, hw::Fit::Warn);
    assert!(v3.reasons.iter().any(|r| r.contains("아키텍처 확인 불가")));
}

#[test]
fn hw_for_goal_orders_and_excludes() {
    let all = catalog();
    let spec = healthy(vec![(32.0, Some((12, 0)))]);
    let vs = hw::recommend(&spec, &all);
    let picks = hw::for_goal(&vs, &all, hw::Goal::Save, 8);
    assert!(!picks.is_empty());
    assert_eq!(
        picks[0].0.title, "메모리 절약",
        "목적 후보가 먼저 와야 합니다"
    );
    assert!(
        picks.iter().all(|(_, v)| v.fit != hw::Fit::No),
        "제외 항목이 후보에 섞였습니다"
    );
    let img = hw::for_goal(&vs, &all, hw::Goal::Image, 8);
    assert!(
        img.first().map_or(true, |(p, _)| p.img),
        "이미지 목적 첫 후보는 이미지여야 합니다"
    );
    // 미지원 GPU에서는 후보가 0개(전부 제외)여야 한다.
    let bad = healthy(vec![(32.0, Some((7, 5)))]);
    let vs_bad = hw::recommend(&bad, &all);
    assert!(hw::for_goal(&vs_bad, &all, hw::Goal::All, 8).is_empty());
}

// ---------------- v1.2 3단계: 로컬 실측량(bench) · 제안 · 복구 ----------------
// 실행 금지 구역이라 검증은 전부 오프라인: 명령 빌더·파서·비교·제안·복구는
// 문자열/JSON 입력과 임시 디렉터리로만 확인한다 (실엔진·실벤치 미실행).

fn bench_fake_install(tag: &str) -> (std::path::PathBuf, Paths) {
    let dir = std::env::temp_dir().join(format!("basalt-gui-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::create_dir_all(dir.join("models")).unwrap();
    fs::write(dir.join("bin").join("basalt.exe"), b"fake").unwrap();
    fs::write(dir.join("bin").join("basalt-bench.exe"), b"fake").unwrap();
    fs::write(dir.join("models").join("pack.basalt"), b"fake").unwrap();
    fs::write(dir.join("basalt_config.json"), "{\"version\":2}").unwrap();
    (dir.clone(), Paths::new(&dir))
}

fn mk_entry(tool: &str, status: &str, model: &str, metrics: &[(&str, f64)]) -> bench::Entry {
    bench::Entry {
        id: format!("{tool}-{status}-{model}"),
        at: 1.0,
        tool: tool.into(),
        status: status.into(),
        exit: if status == "ok" { Some(0) } else { Some(1) },
        secs: 10.0,
        model: model.into(),
        quant: Some("Q4".into()),
        engine_version: Some("0.7.2".into()),
        gpu: "hw1:test".into(),
        args: vec!["--max-context".into(), "8192".into()],
        metrics: metrics.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        suggestions: Vec::new(),
        raw_tail: Vec::new(),
    }
}

#[test]
fn bench_engine_flag_rules() {
    // 허용: 문서 플래그만, 값 형태까지 확인
    assert_eq!(
        bench::validate_engine_flags("").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        bench::validate_engine_flags("--kv int8 --mmap --max-context 8192").unwrap(),
        vec!["--kv", "int8", "--mmap", "--max-context", "8192"]
    );
    // 거부: 단일 대시 · 화이트리스트 밖(시크릿류) · 값 형태 오류 · 값 누락 · 제어문자
    for bad in [
        "-kv int8",
        "--api-key hunter2",
        "--kv q8",
        "--max-context 8k",
        "--max-context",
        "--temp-ratio 7",
        "\u{7}--mmap",
        "--",
    ] {
        assert!(
            bench::validate_engine_flags(bad).is_err(),
            "거부해야 함: {bad}"
        );
    }
}

#[test]
fn bench_validate_job_rejects_and_builds() {
    let (dir, paths) = bench_fake_install("benchjob");
    let personal = dir.join("personal");
    let job = bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "models/pack.basalt",
        "0,1",
        "peer",
        "--kv int8",
        "900",
    )
    .unwrap();
    assert_eq!(job.gpu.as_deref(), Some("0,1"));
    assert_eq!(job.gpu_mode.as_deref(), Some("peer"));
    assert_eq!(job.timeout_s, 900);
    let args = bench::build_args(&job);
    let joined = args.join("|");
    assert!(joined.contains("--model|") && joined.contains("--engine|"));
    assert!(
        joined.ends_with("--|--kv|int8"),
        "'--' 이후 엔진 인수가 끝이어야: {joined}"
    );
    // 표시 형태에는 절대 경로를 넣지 않는다 (파일명만)
    assert!(
        !job.args_display.join(" ").contains(':'),
        "{:?}",
        job.args_display
    );
    // probe는 이 가짜 설치에 없음 → 안내와 함께 거부
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_PROBE,
        "models/pack.basalt",
        "",
        "",
        "",
        "900"
    )
    .is_err());
    // 빈 모델 · 탈출 경로(파일 없음) · 시간제한 범위 · GPU·모드 입력
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "  ",
        "",
        "",
        "",
        "900"
    )
    .is_err());
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "../../windows/system.ini",
        "",
        "",
        "",
        "900"
    )
    .is_err());
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "models/pack.basalt",
        "",
        "",
        "",
        "5"
    )
    .is_err());
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "models/pack.basalt",
        "0",
        "",
        "",
        "abc"
    )
    .is_err());
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "models/pack.basalt",
        "a,b",
        "",
        "",
        "900"
    )
    .is_err());
    assert!(bench::validate_job(
        &paths,
        &personal,
        bench::TOOL_BENCH,
        "models/pack.basalt",
        "",
        "mix",
        "",
        "900"
    )
    .is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bench_guard_server_busy() {
    // 서버 응답 중이거나 GUI 작업 중이면 절대 시작하지 않는다 (자동 중지 없음).
    assert!(bench::guard_server_busy(true, false).is_err());
    assert!(bench::guard_server_busy(false, true).is_err());
    assert!(bench::guard_server_busy(false, false).is_ok());
}

#[test]
fn bench_parse_snapshot_rows_and_probe() {
    let lines = vec![
        "{\"model\":\"pack.basalt\",\"quant\":\"Q4_K\",\"engine_version\":\"0.7.2\",\"decode_tps\":41.25,\"prefill_tok_s\":910.0}".to_string(),
        "PROBE end decode=38.4 host_temp=61".to_string(),
        "suggested run: ... --pool-workers 6 --adapt-every 256 --adapt-decay 0.7".to_string(),
        "아무 수치도 없는 사람 줄".to_string(),
    ];
    let p = bench::parse_lines(&lines);
    assert_eq!(p.engine_version.as_deref(), Some("0.7.2"));
    assert_eq!(p.quant.as_deref(), Some("Q4_K"));
    assert!(p
        .metrics
        .iter()
        .any(|(k, v)| k == "decode_tps" && (*v - 41.25).abs() < 1e-9));
    assert!(p.metrics.iter().any(|(k, _)| k == "end.decode"));
    let keys: Vec<&str> = p.suggestions.iter().map(|s| s.key.as_str()).collect();
    assert!(keys.contains(&"pool-workers"));
    assert!(keys.contains(&"adapt-every"));
    assert!(keys.contains(&"adapt-decay"));
    assert!(!p.raw_only());
    // 해석된 게 없으면 원시 로그만 남긴다 (수치를 만들지 않는다)
    assert!(bench::parse_lines(&["이름만 있는 로그".to_string()]).raw_only());
}

#[test]
fn bench_history_roundtrip_and_corrupt_file() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-hist-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bench-history.json");
    assert!(bench::load_history(&path).is_empty());
    let e1 = mk_entry(
        bench::TOOL_BENCH,
        "ok",
        "pack.basalt",
        &[("decode_tps", 40.0)],
    );
    let h = bench::add_history(&path, e1.clone()).unwrap();
    assert_eq!(h.len(), 1);
    let h = bench::add_history(
        &path,
        mk_entry(bench::TOOL_BENCH, "fail", "pack.basalt", &[]),
    )
    .unwrap();
    assert_eq!(h.len(), 2);
    let loaded = bench::load_history(&path);
    let ids = |v: &Vec<bench::Entry>| v.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&loaded), ids(&h), "저장한 그대로 읽혀야 한다");
    assert_eq!(loaded[0].metrics, h[0].metrics);
    assert_eq!(loaded[0].quant, h[0].quant);
    // 파손 이력 파일은 대피시키고 빈 목록으로 시작 (크래시·침묵 실패 금지)
    fs::write(&path, "{broken json").unwrap();
    assert!(bench::load_history(&path).is_empty());
    assert!(fs::read_dir(&dir).unwrap().filter_map(|d| d.ok()).any(|d| d
        .file_name()
        .to_string_lossy()
        .starts_with("bench-history.corrupt-")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bench_compare_rules() {
    let base = mk_entry(bench::TOOL_BENCH, "ok", "p.basalt", &[("decode_tps", 40.0)]);
    let faster = mk_entry(bench::TOOL_BENCH, "ok", "p.basalt", &[("decode_tps", 44.0)]);
    assert!(bench::incomparable_reasons(&base, &faster).is_empty());
    let d = bench::diffs(&base, &faster);
    assert_eq!(d.len(), 1);
    assert!((d[0].3.unwrap() - 10.0).abs() < 1e-6, "+10%여야 한다");
    // 다른 팩 / 실패한 측정은 견주지 않는다 (수치를 섞지 않는다)
    let other = mk_entry(bench::TOOL_BENCH, "ok", "q.basalt", &[("decode_tps", 44.0)]);
    assert!(!bench::incomparable_reasons(&base, &other).is_empty());
    assert!(bench::diffs(&base, &other).is_empty());
    let failed = mk_entry(
        bench::TOOL_BENCH,
        "fail",
        "p.basalt",
        &[("decode_tps", 44.0)],
    );
    assert!(!bench::incomparable_reasons(&base, &failed).is_empty());
    // 도구 다름(bench vs probe)도 거부
    let probe = mk_entry(bench::TOOL_PROBE, "ok", "p.basalt", &[("decode_tps", 44.0)]);
    assert!(!bench::incomparable_reasons(&base, &probe).is_empty());
}

#[test]
fn bench_suggestions_apply_whitelist_only() {
    let sugg = vec![
        bench::Suggestion {
            key: "pool-workers".into(),
            value: "6".into(),
            from: "x".into(),
        },
        bench::Suggestion {
            key: "adapt-decay".into(),
            value: "0.7".into(),
            from: "y".into(),
        },
        bench::Suggestion {
            key: "api-key".into(),
            value: "secret".into(),
            from: "z".into(),
        },
    ];
    let mut cfg = json!({"engine": {"pool-workers": 4}});
    // 계획(확인 모달 표시용)에도 허용 목록만 오른다
    let plan = bench::plan_suggestions(&cfg, &sugg);
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0], ("pool-workers".into(), "4".into(), "6".into()));
    // 반영은 편집 초안에만 · 숫자 형태로 · 화이트리스트 밖은 절대 쓰지 않는다
    assert_eq!(bench::apply_suggestions(&mut cfg, &sugg), 2);
    assert_eq!(cfg["engine"]["pool-workers"], json!(6));
    assert_eq!(cfg["engine"]["adapt-decay"], json!(0.7));
    assert!(cfg["engine"].get("api-key").is_none());
    // 숫자 아닌 제안값은 조용히 넘긴다
    let junk = vec![bench::Suggestion {
        key: "adapt-every".into(),
        value: "abc".into(),
        from: "w".into(),
    }];
    assert_eq!(bench::apply_suggestions(&mut cfg, &junk), 0);
}

#[test]
fn corrupt_config_emergency_restore() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-brk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let paths = Paths::new(&dir);
    // 정상 파일은 파손이 아니에요
    fs::write(&paths.config, "{\"version\":2}").unwrap();
    assert!(!is_corrupted(&paths));
    // 파일이 없는 것도 파손으로 보지 않는다 (다른 경로가 보고한다)
    fs::remove_file(&paths.config).unwrap();
    assert!(!is_corrupted(&paths));
    // 파손 파일 → 긴급 복귀: 파손본을 .broken-…로 남기고 새 내용을 쓴다 (삭제 없음)
    fs::write(&paths.config, "{\"version\":2, \"engine\": {").unwrap();
    assert!(is_corrupted(&paths));
    let good = json!({"version": 2, "engine": {}, "server": {}, "models": []});
    let kept = recover_corrupted(&paths, &good).unwrap();
    assert!(kept.starts_with("basalt_config.json.broken-"));
    assert!(dir.join(&kept).is_file(), "파손본이 보존돼 있어야 한다");
    assert!(!is_corrupted(&paths));
    let (disk, err) = load_config(&paths);
    assert!(err.is_none());
    assert_eq!(disk, good);
    // 정상 상태에서는 긴급 복귀를 거부한다 (일반 저장은 save_config가 담당)
    assert!(recover_corrupted(&paths, &good).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bench_hm_kst_display() {
    assert_eq!(bench::hm(0.0), "09:00:00"); // unix 0 = KST 09시
    assert_eq!(bench::hm(86_399.0), "08:59:59");
}

#[test]
fn preset_effective_values_are_scoped_to_one_model() {
    let cfg = json!({"engine":{"max-context":8192,"vram-reserve-mib":100},"models":[{"model":"a.basalt","max-context":4096},{"model":"b.basalt"}],"server":{"port":8080}});
    let preset = json!({"engine":{"max-context":16384,"vram-reserve-mib":200},"models":[{"model":"a.basalt","max-context":32768}]});
    let p = presets::parse_external(&preset, "시험").unwrap();
    let mut rows = build_rows(&Paths::new(Path::new("example")), &cfg);
    let plan = presets::plan_apply(&p, &cfg, "a.basalt", rows[0].entry.as_ref(), true, "");
    presets::apply_plan(&plan, &mut rows, 0).unwrap();
    let updated = edited_config(&cfg, &rows, &form(&cfg)).unwrap();
    assert_eq!(cfg["engine"], updated["engine"]);
    assert_eq!(cfg["models"][1], updated["models"][1]);
    assert_eq!(updated["models"][0]["max-context"], 32768);
    assert_eq!(updated["models"][0]["vram-reserve-mib"], 200);
}

#[test]
fn personal_save_validates_and_clears_temperature() {
    let cfg = json!({"version":2});
    let row = json!({"model":"m.basalt","temperature":0.77});
    assert!(presets::capture_personal("test", &cfg, &row, "")
        .unwrap()
        .config["models"][0]
        .get("temperature")
        .is_none());
    assert!(presets::capture_personal("test", &cfg, &row, "NaN").is_err());
    assert!(
        presets::capture_personal("test", &cfg, &json!({"model":"m","api-key":"x"}), "").is_err()
    );
    assert!(presets::capture_personal("test", &cfg, &json!({"gpu":"0"}), "").is_err());
}

#[test]
fn bench_unicode_and_command_echo() {
    let p = bench::parse_lines(&[
        "사용한 명령 --pool-workers 99".into(),
        "한글 출력 🎯 추천 --pool-workers 8".into(),
    ]);
    assert_eq!(p.suggestions.len(), 1);
    assert_eq!(p.suggestions[0].value, "8");
    let bad = bench::Suggestion {
        key: "adapt-decay".into(),
        value: "1.5".into(),
        from: String::new(),
    };
    let mut cfg = json!({});
    assert!(bench::plan_suggestions(&cfg, &[bad.clone()]).is_empty());
    assert_eq!(bench::apply_suggestions(&mut cfg, &[bad]), 0);
    assert_eq!(cfg, json!({}));
}

#[test]
fn bench_comparison_checks_argument_pairs_and_hardware() {
    let mut a = mk_entry("bench", "ok", "m", &[]);
    a.args = vec!["--a".into(), "8".into(), "--b".into(), "2".into()];
    let mut b = a.clone();
    b.args.swap(1, 3);
    assert!(!bench::incomparable_reasons(&a, &b).is_empty());
    a.gpu.clear();
    assert!(!bench::incomparable_reasons(&a, &a).is_empty());
}

#[test]
fn bench_mock_child_cancel_timeout_and_error() {
    use std::sync::{atomic::Ordering, mpsc::channel};
    use std::time::{Duration, Instant};
    for mode in ["cancel", "timeout", "fail"] {
        let (tx, rx) = channel();
        let args = vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            if mode == "fail" {
                "exit 3".into()
            } else {
                "Start-Sleep -Seconds 12".into()
            },
        ];
        let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let stop = bench::start_process(
            "mock".into(),
            exe,
            args,
            if mode == "timeout" { 1 } else { 10 },
            "fake".into(),
            "".into(),
            tx,
        );
        let start = Instant::now();
        loop {
            match rx
                .recv_timeout(Duration::from_secs(7))
                .expect("mock child timed out")
            {
                bench::Event::Started { .. } if mode == "cancel" => {
                    stop.store(true, Ordering::Relaxed)
                }
                bench::Event::Done(r) => {
                    match mode {
                        "cancel" => assert!(matches!(r.outcome, bench::Outcome::Cancelled)),
                        "timeout" => assert!(matches!(r.outcome, bench::Outcome::Timeout)),
                        _ => assert_eq!(r.exit, Some(3)),
                    }
                    assert!(start.elapsed().as_secs() < 8);
                    break;
                }
                _ => {}
            }
        }
    }
}

#[test]
fn hw_auto_keeps_nominal_capacity_and_device_order() {
    let mut spec = hw::Spec::unknown(hw::Source::Auto);
    hw::parse_gpu_csv(
        "NVIDIA GeForce RTX 5090, 12.0, 32607, 1807, 610.88\nNVIDIA GPU, 8.9, 16384, 9000, 610.88",
        &mut spec,
    );
    assert_eq!(spec.cards[0].cc, Some((12, 0)));
    assert_eq!(spec.driver.as_deref(), Some("610.88"));
    spec.ram_total_gib = Some(191.8);
    let p = fake("Qwen3.8-Flash-Next", "single", &[32], Some(192), 32);
    let v = hw::check_preset(&p, &spec);
    assert_ne!(v.fit, hw::Fit::No, "{:?}", v.reasons);
    assert!(v.reasons.iter().any(|s| s.contains("여유 VRAM")));
    spec.cards.swap(0, 1);
    assert_eq!(hw::check_preset(&p, &spec).fit, hw::Fit::No);
}

#[test]
fn bench_text_results_and_table_history() {
    let lines = [
        "  run 1 conv    181.0 tok/s, 1126 tokens",
        "  run 1 struct  308.7 tok/s, 7230 tokens",
        "  run 1 prose   170.1 tok/s, 1200 tokens",
        "  run 1 pp16384 16676 tokens, 9612 t/s engine, 9381 t/s wall",
        "basalt-bench  build fc721dec25  power limit 800 W",
        "| test      |  t/s | accept % | draft len |",
        "| --------- | ---: | -------: | --------: |",
        "| pp16384   | 9612 |        - |         - |",
        "| tg conv   |  181 |     73.7 |      2.36 |",
        "| tg struct |  309 |     98.2 |      6.86 |",
        "| tg prose  |  170 |     63.5 |      1.92 |",
    ]
    .map(String::from);
    let parsed = bench::parse_lines(&lines);
    assert_eq!(parsed.engine_version.as_deref(), Some("build fc721dec25"));
    assert_eq!(parsed.metrics.len(), 5);
    for (k, v) in [
        ("decode_conv_tps", 181.),
        ("decode_struct_tps", 308.7),
        ("decode_prose_tps", 170.1),
        ("prefill_tok_s", 9612.),
        ("prefill_wall_tps", 9381.),
    ] {
        assert!(parsed.metrics.contains(&(k.into(), v)));
    }
    let table = bench::parse_lines(&lines[5..]);
    assert!(table.metrics.contains(&("decode_struct_tps".into(), 309.)));
    let dir = std::env::temp_dir().join(format!("basalt-history-review-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.json");
    let mut old = mk_entry("bench", "ok", "test.basalt", &[]);
    old.raw_tail = lines.to_vec();
    bench::add_history(&path, old).unwrap();
    let original = fs::read(&path).unwrap();
    assert!(bench::load_history(&path)[0]
        .decode_summary()
        .unwrap()
        .contains("구조화 308.7"));
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::remove_file(&path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn preset_dropdown_options_match_actual_candidates() {
    let all = catalog();
    let opts = presets::filter_options(&all);
    let mut f = presets::Filters::default();
    for (id, values) in [
        &opts.families,
        &opts.packs,
        &opts.gpus,
        &opts.rams,
        &opts.uses,
    ]
    .iter()
    .enumerate()
    {
        for i in 1..=values.len() {
            f.select(id, i);
            let count = presets::filter_presets(&all, &f, &[], &opts).len();
            assert!(count > 0 && count < all.len());
        }
        f.select(id, 0);
        assert_eq!(presets::filter_presets(&all, &f, &[], &opts).len(), 51);
    }
    f.select(1, 3);
    f.select(0, 2);
    assert_eq!(f.pack, 0);
}

// ---------------- v1.2.1b: Python 해석 폴백 (서버 시작 인수 · 패키지 검사) ----------------
// 실설치·실서버를 건드리지 않는 오프라인 고정: 임시 디렉터리에 가짜 설치 트리만 만들어
// 시작 인수 조합(a·b)과 해석 순서(c)를 검증한다.

fn serve_fake_install(tag: &str, venv_py: bool, venv_pyw: bool) -> (std::path::PathBuf, Paths) {
    let dir = std::env::temp_dir().join(format!("basalt-gui-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("bin").join("basalt.exe"), b"fake").unwrap();
    if venv_py || venv_pyw {
        fs::create_dir_all(dir.join("venv").join("Scripts")).unwrap();
        if venv_py {
            fs::write(dir.join("venv").join("Scripts").join("python.exe"), b"fake").unwrap();
        }
        if venv_pyw {
            fs::write(dir.join("venv").join("Scripts").join("pythonw.exe"), b"fake").unwrap();
        }
    }
    (dir.clone(), Paths::new(&dir))
}

fn arg_join(args: &[std::ffi::OsString]) -> String {
    args.iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("|")
}

// (a) venv 없음 → 시작 커맨드에 --python이 존재하면 안 된다 (P0 회귀 고정).
#[test]
fn serve_launch_omits_python_flag_without_venv() {
    let (dir, paths) = serve_fake_install("launch-novenv", false, false);
    let plan = serve_launch(&paths);
    assert_eq!(plan.exe, paths.exe, "venv 없으면 basalt.exe 직접 기동");
    let joined = arg_join(&plan.args);
    assert!(
        !joined.contains("--python"),
        "venv 경로가 실재하지 않으면 --python을 생략해야 해요: {joined}"
    );
    assert_eq!(joined, format!("serve|--config|{}", paths.config.display()));
    assert_eq!(
        plan.creation_flags,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
    );
    let _ = fs::remove_dir_all(&dir);
}

// (b) venv 있음 → 기존(v1.2.1a까지)과 동일한 인수. 트레이너 환경 회귀 방지.
#[test]
fn serve_launch_keeps_python_flag_when_venv_exists() {
    let (dir, paths) = serve_fake_install("launch-venv", true, false);
    let plan = serve_launch(&paths);
    assert_eq!(plan.exe, paths.exe);
    let joined = arg_join(&plan.args);
    assert_eq!(
        joined,
        format!(
            "serve|--config|{}|--python|{}",
            paths.config.display(),
            paths.venv_py.display()
        ),
        "venv가 실재하면 이전과 동일한 인자여야 합니다"
    );
    assert_eq!(
        plan.creation_flags,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
    );
    let _ = fs::remove_dir_all(&dir);
}

// pythonw 분기 로직은 그대로(pythonw 우선, --python 없음, NO_WINDOW 플래티 없음).
#[test]
fn serve_launch_pythonw_branch_unchanged() {
    let (dir, paths) = serve_fake_install("launch-pyqw", true, true);
    let plan = serve_launch(&paths);
    assert_eq!(
        plan.exe,
        paths.venv_py.parent().unwrap().join("pythonw.exe"),
        "pythonw 실재 시 pythonw 기동(기존 동작)"
    );
    let joined = arg_join(&plan.args);
    assert_eq!(
        joined,
        format!(
            "-m|serve.server|--engine-bin|{}|--config|{}",
            paths.exe.display(),
            paths.config.display()
        )
    );
    assert_eq!(
        plan.creation_flags,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    );
    let _ = fs::remove_dir_all(&dir);
}

// (c) 해석 순서 고정: venv 우선 → PATH 차선. 후보 나열 순서도 확인.
#[test]
fn python_resolution_prefers_venv_then_path() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-pyres-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let venv_py = dir.join("venv").join("Scripts").join("python.exe");
    let a = dir.join("pathA");
    let b = dir.join("pathB");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let fake_path = format!("{};{}", a.display(), b.display());
    // 둘 다 없음 → 실패 메시지
    assert!(scan_python_or_message(&venv_py, &fake_path).is_err());
    // PATH만 실재 → PATH 차선으로 해석
    let a_py = a.join("python.exe");
    fs::write(&a_py, b"fake").unwrap();
    assert_eq!(scan_python_or_message(&venv_py, &fake_path).unwrap(), a_py);
    // venv도 생겨야 → venv 우선
    fs::create_dir_all(venv_py.parent().unwrap()).unwrap();
    fs::write(&venv_py, b"fake").unwrap();
    assert_eq!(scan_python_or_message(&venv_py, &fake_path).unwrap(), venv_py);
    // 후보 나열 순서: venv → PATH 폴더 순서 그대로. 빈 항목은 버린다.
    let cands = python_candidates(&venv_py, &format!("{};;{};", a.display(), b.display()));
    assert_eq!(cands, vec![venv_py.clone(), a_py.clone(), b.join("python.exe")]);
    let _ = fs::remove_dir_all(&dir);
}

// 실패 메시지는 시도한 경로를 적는다 (사용자가 뭘 확인해야 하는지 알 수 있게).
#[test]
fn scan_python_failure_lists_tried_paths() {
    let dir = std::env::temp_dir().join(format!("basalt-gui-pymsg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("pathA")).unwrap();
    let missing = dir.join("venv").join("Scripts").join("python.exe");
    let err = scan_python_or_message(&missing, &dir.join("pathA").display().to_string()).unwrap_err();
    assert!(err.contains(&missing.display().to_string()), "{err}");
    assert!(err.contains("PATH"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}
