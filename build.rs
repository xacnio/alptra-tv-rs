//! Gives `Alptra.Tv.App.exe` its icon, manifest and version information.

fn main() {
    #[cfg(windows)]
    embed();
}

#[cfg(windows)]
fn embed() {
    use std::env;
    use std::path::Path;

    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let icon = root.join("alptra-icon.ico");
    let manifest = root.join("app.manifest");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed={}", manifest.display());

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let numbers: Vec<u16> = version.split('.').map(|part| part.parse().unwrap_or(0)).chain([0; 4]).take(4).collect();
    let [a, b, c, d] = [numbers[0], numbers[1], numbers[2], numbers[3]];
    let path = |p: &Path| p.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "Alptra TV"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "Alptra.Tv.App"
      VALUE "OriginalFilename", "Alptra.Tv.App.exe"
      VALUE "ProductName", "Alptra TV"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = path(&icon),
        manifest = path(&manifest),
    );
    let rc_path = Path::new(&env::var("OUT_DIR").unwrap()).join("alptra.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile_for_everything(&rc_path, embed_resource::NONE).manifest_required().unwrap();
}
