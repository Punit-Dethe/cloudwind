fn main() {
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new()
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles),
    )
    .expect("compile ui/main.slint");
    #[cfg(windows)]
    {
        const ICON: &str = "../../assets/brand/slipstream.ico";
        println!("cargo:rerun-if-changed={ICON}");
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", "Slipstream")
            .set("FileDescription", "Slipstream Desktop")
            .set("CompanyName", "Slipstream")
            .compile()
            .expect("embed Slipstream Windows resources");
    }
}
