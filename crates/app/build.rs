//! Puts the icon and the version details into the Windows executable, which is
//! where Explorer and the taskbar read them from.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/peakmail.ico");
    // The resource compiler is only on Windows, so a cross build goes without.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

#[cfg(windows)]
fn windows_resources() {
    let env = |name: &str| std::env::var(name).unwrap();
    let version = env("CARGO_PKG_VERSION");
    let commas = format!(
        "{},{},{},0",
        env("CARGO_PKG_VERSION_MAJOR"),
        env("CARGO_PKG_VERSION_MINOR"),
        env("CARGO_PKG_VERSION_PATCH"),
    );
    let icon = std::path::Path::new(&env("CARGO_MANIFEST_DIR"))
        .join("icons/peakmail.ico")
        .display()
        .to_string()
        .replace('\\', "/");
    let script = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "PeakMail"
      VALUE "ProductName", "PeakMail"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Based on wes/spool. Copyright (c) 2026 Wes Edling. MIT License."
      VALUE "OriginalFilename", "peakmail.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let path = std::path::Path::new(&env("OUT_DIR")).join("peakmail.rc");
    std::fs::write(&path, script).unwrap();
    embed_resource::compile(&path, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
