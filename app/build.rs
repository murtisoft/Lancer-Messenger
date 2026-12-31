use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    let languages = languages();
    let mut config = slint_build::CompilerConfiguration::new();
    if let Some(dir) = languages {
        config = config.with_bundled_translations(dir);
    }
    slint_build::compile_with_config("ui/main.slint", config).expect("failed to compile Slint UI");
    sounds();
    credits();
    windows_resource();
}

/// Windows GNU: icon and version info for `lancer.exe`. Writes a small `.rc` (icon `resources/icons/app.ico`,
/// version `2026.N.0.0` from the package version `2026.N.0`), compiles it with `windres` (MSYS2
/// binutils; override with the `WINDRES` variable) and links the object into the bin only. Without `windres`
/// the build goes on with a warning and the exe has no icon.
fn windows_resource() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../resources/icons/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return;
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("..");
    let icon = root.join("resources/icons/app.ico");
    let Some((major, build)) = env::var("CARGO_PKG_VERSION").ok().as_deref().and_then(version) else {
        println!("cargo:warning=package version is not year.counter.x: no version info in the exe");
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

/// `(2026, 610)` from the package version `2026.610.0`.
fn version(v: &str) -> Option<(u16, u16)> {
    let mut parts = v.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Translations: one `resources/languages/<code>.po` per language (`en.po`, `de.po`, `pt-BR.po`). Slint wants the layout
/// `<code>/LC_MESSAGES/lancer.po`, so the files are copied into `OUT_DIR` in that shape and bundled from there into the
/// `.slint` strings. Also writes `languages.rs` (code and `.po` text of each, for the strings Rust builds, see `i18n`).
/// No `.po` files = English only.
fn languages() -> Option<PathBuf> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("../resources/languages");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let po = e.path();
            if !po.is_file() || po.extension()? != "po" {
                return None;
            }
            Some((po.file_stem()?.to_string_lossy().into_owned(), po))
        })
        .collect();
    found.sort();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    let entries: String = found.iter().map(|(code, po)| format!("({code:?}, include_str!({:?})), ", po.display().to_string())).collect();
    if let Err(e) = fs::write(out_dir.join("languages.rs"), format!("pub const BUNDLED: &[(&str, &str)] = &[{entries}];\n")) {
        println!("cargo:warning=cannot write languages.rs: {e}");
    }
    let bundle = out_dir.join("languages");
    let _ = fs::remove_dir_all(&bundle);
    for (code, po) in &found {
        let dir = bundle.join(code).join("LC_MESSAGES");
        if let Err(e) = fs::create_dir_all(&dir).and_then(|_| fs::copy(po, dir.join("lancer.po"))) {
            println!("cargo:warning=cannot bundle {}: {e}", po.display());
        }
    }
    (!found.is_empty()).then_some(bundle)
}

/// Writes `sounds.rs`: the file name and contents of every file in `resources/sounds/`, so that the program needs
/// no files beside it (see `sound`).
fn sounds() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("../resources/sounds");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())).filter(|(_, path)| path.is_file()))
        .collect();
    found.sort();
    if found.is_empty() {
        println!("cargo:warning=no files in resources/sounds: the program will be silent");
    }
    let entries: String = found.iter().map(|(name, path)| format!("({name:?}, include_bytes!({:?})), ", path.display().to_string())).collect();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = fs::write(out_dir.join("sounds.rs"), format!("const BUNDLED: &[(&str, &[u8])] = &[{entries}];\n")) {
        println!("cargo:warning=cannot write sounds.rs: {e}");
    }
}

/// Writes `credits_files.rs`: the text of every license file in `resources/credits/` (`*.txt`, `LicenseRef-*`).
fn credits() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("../resources/credits");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("resources/credits is missing")
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name.ends_with(".txt") || name.starts_with("LicenseRef-")
        })
        .collect();
    files.sort();
    let items: String = files.iter().map(|p| format!("    include_str!({:?}),\n", p.display().to_string())).collect();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap_or_default()).join("credits_files.rs");
    fs::write(out, format!("const FILES: &[&str] = &[\n{items}];\n")).expect("cannot write credits_files.rs");
}
