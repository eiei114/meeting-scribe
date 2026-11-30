//! Windows resources: the app icon as resource 1 and a version block.
//!
//! Explorer shows resource 1 on the exe, and GPUI loads resource 1 for the
//! window and taskbar icon, so one ICO covers all three. Rebuild the ICO from
//! a PNG with `scripts/make-icon.ps1`.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest.join("assets").join("icon").join("meeting-scribe.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = |key: &str| std::env::var(key).unwrap_or_else(|_| "0".into());
    let (major, minor, patch) =
        (version("CARGO_PKG_VERSION_MAJOR"), version("CARGO_PKG_VERSION_MINOR"), version("CARGO_PKG_VERSION_PATCH"));
    let full = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();

    let mut rc = String::new();
    if ico.is_file() {
        rc.push_str(&format!("1 ICON \"{}\"\n\n", ico.display().to_string().replace('\\', "\\\\")));
    } else {
        println!("cargo:warning=assets/icon/meeting-scribe.ico がないため、アイコンなしでビルドします");
    }
    rc.push_str(&format!(
        r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "meeting-scribe"
      VALUE "ProductName", "meeting-scribe"
      VALUE "FileVersion", "{full}"
      VALUE "ProductVersion", "{full}"
      VALUE "OriginalFilename", "meeting-scribe.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    ));

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("meeting-scribe.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().unwrap();
}
