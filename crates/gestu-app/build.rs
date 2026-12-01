fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icons/gestu.ico");
    let _ = res.compile();
}
