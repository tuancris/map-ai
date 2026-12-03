//! Windows builds embed the icon, version info and application manifest when a
//! resource compiler (`rc.exe` on MSVC or llvm-mingw `windres`) is available.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=installer/windows");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=RC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("installer/windows");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers: Vec<&str> = version.split('.').collect();
    let comma = format!("{},{},{},0", numbers[0], numbers[1], numbers[2]);
    let slash = |path: PathBuf| path.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {comma}
PRODUCTVERSION {comma}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Map AI"
      VALUE "FileDescription", "Map AI"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "MapAI"
      VALUE "OriginalFilename", "MapAI.exe"
      VALUE "ProductName", "Map AI"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = slash(root.join("MapAI.ico")),
        manifest = slash(root.join("MapAI.manifest")),
    );
    let rc_path = out.join("mapai.rc");
    std::fs::write(&rc_path, rc).unwrap();
    let (object, status) = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let object = out.join("mapai.res");
        let status = Command::new(env::var_os("RC").unwrap_or_else(|| "rc.exe".into()))
            .args(["/nologo", "/fo"])
            .arg(&object)
            .arg(&rc_path)
            .status();
        (object, status)
    } else {
        let object = out.join("mapai-res.o");
        let windres = env::var_os("WINDRES").unwrap_or_else(|| "x86_64-w64-mingw32-windres".into());
        let status = Command::new(windres)
            .arg("--input")
            .arg(&rc_path)
            .arg("--output")
            .arg(&object)
            .arg("--output-format=coff")
            .status();
        (object, status)
    };
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", object.display());
        }
        _ => println!(
            "cargo:warning=resource compiler unavailable: building without Windows resources"
        ),
    }
}
