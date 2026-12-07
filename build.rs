fn main() {
    println!("cargo:rerun-if-changed=basalt_gui.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("basalt_gui.ico");
    res.set("ProductName", "Basalt Server Manager");
    res.set("FileDescription", "Basalt Server Manager");
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource: {}", e);
    }
}
