fn main() {
    const ICON_PATH: &str = "../../assets/icons/gestu.ico";
    println!("cargo:rerun-if-changed={ICON_PATH}");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ICON_PATH);
        res.compile()
            .expect("failed to compile Windows application icon and version resources");
    }
}
