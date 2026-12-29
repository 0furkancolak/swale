//! Gives `swale.exe` its icon.

fn main() {
    println!("cargo:rerun-if-changed=packaging/windows");
    // `rust_i18n::i18n!` reads these files without telling Cargo about them.
    println!("cargo:rerun-if-changed=locales");
    #[cfg(windows)]
    embed_resource::compile("packaging/windows/swale.rc", embed_resource::NONE).manifest_optional().unwrap();
}
