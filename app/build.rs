use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    slint_build::compile("ui/main.slint").expect("failed to compile Slint UI");
    static_stdcxx();
    windows_resource();
}

/// Windows GNU: `openh264-sys2` asks for a dynamic `-lstdc++`, which links `libstdc++-6.dll`.
/// A folder that holds only `libstdc++.a` makes the linker pick the static library instead.
fn static_stdcxx() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return;
    }
    let Ok(out) = Command::new("gcc").arg("-print-file-name=libstdc++.a").output() else { return };
    let found = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    if !found.is_absolute() || !found.exists() {
        return;
    }
    let dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_default()).join("static-stdcxx");
    if fs::create_dir_all(&dir).is_err() || fs::copy(&found, dir.join("libstdc++.a")).is_err() {
        return;
    }
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rerun-if-changed=build.rs");
}

/// Windows GNU: icon and version info for `lancer.exe`. Writes a small `.rc` (icon `resources/icons/app.ico`,
/// version `2026.N.0.0` read from `VERSION` in `src/view_data.rs`), compiles it with `windres` (MSYS2
/// binutils; override with the `WINDRES` variable) and links the object into the bin only. Without `windres`
/// the build goes on with a warning and the exe has no icon.
fn windows_resource() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/view_data.rs");
    println!("cargo:rerun-if-changed=../resources/icons/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return;
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("..");
    let icon = root.join("resources/icons/app.ico");
    let Some((major, build)) = fs::read_to_string("src/view_data.rs").ok().as_deref().and_then(version) else {
        println!("cargo:warning=no VERSION found in src/view_data.rs: no version info in the exe");
        return;
    };
    let out = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    let slash = |p: &PathBuf| p.display().to_string().replace('\\', "/");
    let rc = format!(
        "1 ICON \"{icon}\"\n1 VERSIONINFO\nFILEVERSION {major},{build},0,0\nPRODUCTVERSION {major},{build},0,0\n{{\n BLOCK \"StringFileInfo\" {{\n  BLOCK \"040904B0\" {{\n   VALUE \"CompanyName\", \"Lancer\"\n   VALUE \"FileDescription\", \"Lancer\"\n   VALUE \"FileVersion\", \"{major}.{build}.0.0\"\n   VALUE \"OriginalFilename\", \"lancer.exe\"\n   VALUE \"ProductName\", \"Lancer\"\n   VALUE \"ProductVersion\", \"{major}.{build}.0.0\"\n  }}\n }}\n BLOCK \"VarFileInfo\" {{ VALUE \"Translation\", 0x409, 1200 }}\n}}\n",
        icon = slash(&icon),
    );
    let (rc_path, obj) = (out.join("lancer.rc"), out.join("lancer_rc.o"));
    if fs::write(&rc_path, rc).is_err() {
        return;
    }
    let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".into());
    match Command::new(&windres).arg("--input").arg(&rc_path).arg("--output").arg(&obj).args(["--output-format", "coff"]).output() {
        Ok(o) if o.status.success() => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        Ok(o) => println!("cargo:warning=windres failed, no icon in the exe: {}", String::from_utf8_lossy(&o.stderr).trim().replace('\n', " ")),
        Err(e) => println!("cargo:warning=cannot run {windres} (MSYS2 binutils), no icon in the exe: {e}"),
    }
}

/// `("2026", "610")` from the line `pub const VERSION: &str = "2026.610";`
fn version(source: &str) -> Option<(u16, u16)> {
    let rest = source.split("VERSION: &str = \"").nth(1)?;
    let mut parts = rest.split('"').next()?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}
