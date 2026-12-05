fn main() {
    #[cfg(windows)]
    {
        const ICON: &str = "../../assets/brand/slipstream.ico";
        println!("cargo:rerun-if-changed={ICON}");
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", "Slipstream")
            .set("FileDescription", "Slipstream PC Agent")
            .set("CompanyName", "Slipstream")
            .compile()
            .expect("embed Slipstream Windows resources");
    }
}
