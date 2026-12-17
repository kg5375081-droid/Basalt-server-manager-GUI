use crate::basalt::{Paths, CREATE_NO_WINDOW};
use serde_json::Value;
use std::{fs, os::windows::process::CommandExt, path::Path, process::Command};

pub const REQUIRED: &str = "Basalt 0.8.0 이상이 필요합니다";

fn supported(text: &str) -> bool {
    let Some(token) = text.split_whitespace().find(|s| s.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())) else {return false};
    let mut parts=token.trim_start_matches('v').split('.');
    let mut next=|| parts.next()?.parse::<u32>().ok();
    matches!((next(),next(),next()),(Some(a),Some(b),Some(_)) if a>0 || b>=8) && parts.next().is_none()
}

fn command(p:&Paths)->Command {
    let mut cmd=Command::new(&p.exe);
    cmd.current_dir(&p.base).creation_flags(CREATE_NO_WINDOW).env("PYTHONDONTWRITEBYTECODE","1");
    cmd
}
pub fn available(p:&Paths)->bool {
    command(p).arg("--version").output().is_ok_and(|o| o.status.success() && supported(&String::from_utf8_lossy(&o.stdout)))
}

#[derive(Default,Clone)]
pub struct Report {
    pub header:String,
    pub rows:Vec<(String,String)>,
    pub errors:bool,
}
impl Report {
    pub fn note(text:impl Into<String>)->Self { Self{header:text.into(),..Self::default()} }
}
fn parse(doctor:bool, code:i32, stdout:&[u8], stderr:&[u8])->Result<Report,String>{
    if code==2 && !doctor {
        let raw=if stderr.is_empty(){stdout}else{stderr};
        return Ok(Report::note(String::from_utf8_lossy(raw)));
    }
    if !matches!(code,0|1){return Err(format!("검사 실패 (exit {code})"))}
    let invalid="검사 결과 형식을 확인할 수 없습니다.";
    let v:Value=serde_json::from_slice(stdout).map_err(|_|invalid)?;
    let ok=v["ok"].as_bool().ok_or(invalid)?;
    if ok!=(code==0){return Err(invalid.into())}
    let mut r=Report::default();
    if doctor {
        if v["schema"]!=1 {return Err(invalid.into())}
        let names=v["gpus"].as_array().into_iter().flatten().filter_map(|g|g["name"].as_str()).collect::<Vec<_>>().join(", ");
        let gib=|n:&Value,unit:f64| n.as_f64().map(|x|format!("{:.1} GiB",x/unit)).unwrap_or_else(||"—".into());
        r.header=format!("드라이버 {} · GPU {} · 가용 RAM {} · 디스크 여유 {}",v["driver"]["name"].as_str().unwrap_or("—"),if names.is_empty(){"—"}else{&names},gib(&v["ram"]["available_mib"],1024.),gib(&v["disk"]["free_bytes"],1073741824.));
        for c in v["checks"].as_array().ok_or(invalid)? {
            let mark=match c["status"].as_str(){Some("ok")=>"✔",Some("warn")=>"⚠",Some("fail")=>"✖",_=>return Err(invalid.into())};
            r.rows.push((format!("{mark} {}",c["id"].as_str().ok_or(invalid)?),c["message"].as_str().ok_or(invalid)?.into()));
        }
    } else {
        for e in v["errors"].as_array().ok_or(invalid)? {
            r.rows.push((e["path"].as_str().unwrap_or("파일 전체").into(),e["message"].as_str().ok_or(invalid)?.into()));
        }
        r.errors=!r.rows.is_empty();
        if !ok && !r.errors {return Err(invalid.into())}
        r.header=if r.errors {format!("설정 오류 {}건 · 경로 | 메시지",r.rows.len())}else{"설정 검사 통과".into()};
    }
    Ok(r)
}
fn run(p:&Paths,doctor:bool,file:&Path)->Result<Report,String>{
    let mut cmd=command(p);
    if doctor {cmd.args(["doctor","--json","--config"]).arg(file).arg("--models-dir").arg(&p.models_dir);}
    else {cmd.args(["config","check"]).arg(file).arg("--json");}
    let out=cmd.arg("--python").arg(&p.venv_py).output().map_err(|e|e.to_string())?;
    parse(doctor,out.status.code().unwrap_or(-1),&out.stdout,&out.stderr)
}
pub fn inspect(p:&Paths,doctor:bool)->Report {
    if !available(p){return Report::note(REQUIRED)}
    run(p,doctor,&p.config).unwrap_or_else(Report::note)
}
// Close the writer before Python opens the draft (Windows sharing rules).
pub fn check_draft(p:&Paths,value:&Value)->Result<Report,String>{
    if !available(p){return Ok(Report::note(REQUIRED))}
    let path=std::env::temp_dir().join(format!("basalt-check-{}-{}.json",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    let file=fs::File::create_new(&path).map_err(|e|e.to_string())?;
    let result=serde_json::to_writer_pretty(file,value).map_err(|e|e.to_string()).and_then(|_|run(p,false,&path));
    fs::remove_file(&path).map_err(|e|format!("임시 검사 파일 삭제 실패: {e}"))?;
    result
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn version_gate(){
        for v in ["v0.7.3","v0.8.0-rc1","unknown",""] {assert!(!supported(v));}
        for v in ["Basalt v0.8.0","0.10.1","v1.0.0"] {assert!(supported(v));}
        if let Ok(v)=std::env::var("BASALT_LEGACY_VERSION"){assert!(!supported(&v));println!("{}: doctor=false config_check=false",v.trim());}
    }
    #[test] fn doctor_json(){
        let example=br#"{"schema":1,"ok":true,"python":{"version":"3.12.4","executable":"/path/to/python"},"driver":{"name":"610.57.04","cuda":"13.3"},"gpus":[{"index":0,"name":"RTX 5090","arch":"12.0","vram_mib":32607}],"cuda":{"cublas":{"found":true,"path":"/usr/local/cuda/lib64/libcublas.so.13","version":"13.6.0"}},"ram":{"total_mib":124113,"available_mib":89553},"disk":{"path":"/data/models","free_bytes":227761209344,"total_bytes":488420507648},"checks":[{"id":"driver","status":"ok","message":"the NVIDIA driver 610.57.04 (CUDA 13.3)"}]}"#;
        let r=parse(true,0,example,b"noise").unwrap();assert!(r.header.contains("RTX 5090") && r.header.contains("610.57.04"));assert_eq!(r.rows[0].0,"✔ driver");
        let r=parse(true,1,br#"{"schema":1,"ok":false,"checks":[{"id":"ram","status":"warn","message":"low"},{"id":"gpu","status":"fail","message":"missing"}]}"#,b"").unwrap();assert_eq!(r.rows[0].0,"⚠ ram");assert_eq!(r.rows[1].0,"✖ gpu");
    }
    #[test] fn config_json(){
        let example=br#"{"file":"/path/basalt_config.json","ok":false,"errors":[{"path":"server.bogus","message":"not a server option (engine flags go under \"engine\")"},{"path":"engine","message":"--nonesuch is not an engine flag"}]}"#;
        let r=parse(false,1,example,b"noise").unwrap();assert!(r.errors);assert_eq!(r.rows.len(),2);assert_eq!(r.rows[0].0,"server.bogus");
        assert!(parse(false,1,b"",example).is_err());
        let r=parse(false,2,b"",b"no python\n").unwrap();assert!(!r.errors);assert_eq!(r.header,"no python\n");
        assert!(!parse(false,0,br#"{"ok":true,"errors":[]}"#,b"").unwrap().errors);
    }
}
