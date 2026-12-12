fn main() {
    println!("cargo:rerun-if-changed=basalt_gui.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("basalt_gui.ico");
    res.set("ProductName", "Basalt Server Manager");
    res.set("FileDescription", "Basalt Server Manager");
    // winresource 기본 매니페스트(스케일링 선언 없음) 억제 — RT_MANIFEST 는
    // gpui crate 의 gpui.manifest.xml (dpiAwareness=PerMonitorV2) 단독 사용.
    // 중복 임베드 시 CVTRES CVT1100(MANIFEST 이름 1 중복) + LNK1123 발생.
    res.set_manifest("");
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource: {}", e);
    }
}
