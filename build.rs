fn main() {
    println!("cargo:rerun-if-changed=basalt_gui.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("basalt_gui.ico");
    res.set("ProductName", "Basalt Server Manager");
    res.set("FileDescription", "Basalt Server Manager");
    // winresource 기본 매니페스트(system-aware) 제거 — pm2.manifest 가 링크 단계에서 대체.
    res.set_manifest("");
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource: {}", e);
    }
    // 매니페스트는 gpui crate 의 gpui.manifest.xml(PerMonitorV2) 단독 사용.
}
