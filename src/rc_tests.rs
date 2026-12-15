use crate::basalt::*; // Paths/load_config/save_config/is_corrupted/restore_backup
use crate::win; // 글롭(use super::*) 금지: main의 use gpui::*가 test 매크로를 끌어들여 #[test]가 재귀 전개됨
use std::fs;
#[test]
fn comments_roundtrip(){
 let dir=std::env::temp_dir().join(format!("rc-comments-{}-{}",std::process::id(),win::now_unix())); fs::create_dir_all(&dir).unwrap();let p=Paths::new(&dir);
 let raw=r#"{ // 주석
 "version":2,"models":[{"model":"x.basalt"}],"url":"https://x/\"//y"}// end"#;
 fs::write(&p.config,raw).unwrap();let (v,e)=load_config(&p);assert_eq!(e,None);assert!(!is_corrupted(&p));assert_eq!(v["url"],"https://x/\"//y");assert!(!save_config(&p,&v,&v).unwrap());assert_eq!(fs::read_to_string(&p.config).unwrap(),raw);
 let bak=dir.join("basalt_config.json.bak-gui-20261215-123456-1");fs::write(&bak,raw).unwrap();
 let list=|d:&std::path::Path|->Vec<std::path::PathBuf>{let mut v:Vec<_>=fs::read_dir(d).unwrap().filter_map(|e|e.ok()).map(|e|e.path()).filter(|q|q.file_name().map(|n|n.to_string_lossy().starts_with("basalt_config.json.bak-gui-")).unwrap_or(false)).collect();v.sort();v};
 let next=serde_json::json!({"version":2,"models":[]});
 // rc2 P3카드: 사전에 만든 파일을 포함해 baks[0]을 보면 사전 파일이 사전에 만들어졌다는
 // 사실만 검증된다(시간순 정렬로 새 백업 뒤에 숨음). 저장 전 목록을 기준선으로 두고
 // 차이로 새 백업을 특정한다.
 let before=list(&dir);
 assert!(save_config(&p,&v,&next).is_ok()) /* 동의 게이트는 main.rs 모달 계층(P0-a) — 여긴 저장 메커니즘 */;
 let fresh:Vec<_>=list(&dir).into_iter().filter(|q|!before.contains(q)).collect();
 assert_eq!(fresh.len(),1,"편집 저장 시 새 자동 백업이 정확히 1개 생성되어야 한다");
 assert_eq!(fs::read_to_string(&fresh[0]).unwrap(),raw,"새 자동 백업이 원본(주석 포함)과 다름");
 fs::write(&p.config,next.to_string()).unwrap();restore_backup(&p,&next,&bak).unwrap();assert_eq!(fs::read_to_string(&p.config).unwrap(),raw);
 // 복원 전 백업과 자동 백업이 구별되는지 검증 (rc2 P3카드): 복원은 '-pre-restore'
 // 접미 사본을 새로 만들고 내용은 복원 직전 디스크(next)여야 한다.
 let pre:Vec<_>=list(&dir).into_iter().filter(|q|!before.contains(q)&&!fresh.contains(q)).collect();
 assert_eq!(pre.len(),1,"복원 시 복원 전 보존 사본이 생성되어야 한다");
 assert!(pre[0].file_name().unwrap().to_string_lossy().ends_with("-pre-restore"),"복원 전 백업 이름이 자동 백업과 구별되지 않음: {:?}",pre[0]);
 assert_eq!(fs::read_to_string(&pre[0]).unwrap(),next.to_string(),"복원 전 백업이 복원 직전 디스크 내용과 다름");
 fs::write(&p.config,"{// test\n bad}").unwrap();assert!(is_corrupted(&p));assert!(load_config(&p).1.unwrap().contains("line 2"));fs::remove_dir_all(dir).unwrap();
}
