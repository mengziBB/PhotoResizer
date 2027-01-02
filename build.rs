fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app_icon.ico");
        res.set("FileDescription", "照片尺寸调整工具");
        res.set("ProductName", "照片尺寸调整工具");
        res.compile()
            .expect("Failed to embed Windows icon resource");
    }
}
