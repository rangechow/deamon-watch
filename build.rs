fn main() {
    println!("cargo:rerun-if-changed=src/platform/macos_proc.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new().file("src/platform/macos_proc.c").compile("dw_macos_proc");
    }
}
