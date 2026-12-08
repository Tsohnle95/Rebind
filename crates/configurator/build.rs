fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/design_lab.slint");
    println!("cargo:rerun-if-changed=ui/mouse");
    println!("cargo:rerun-if-changed=ui/keyboard");
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    // The design lab is a second, self-contained window. It compiles first so
    // that the app's generated module stays the one `slint::include_modules!()`
    // picks up in main.rs; lab.rs includes its own `<OUT_DIR>/design_lab.rs`.
    slint_build::compile_with_config("ui/design_lab.slint", config.clone())
        .expect("compile ui/design_lab.slint");
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
}
