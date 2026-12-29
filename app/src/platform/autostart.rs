//! Start with the system (20.7): one entry the OS reads at login, The entry starts
//! `lancer --minimized`, so the window stays in the tray. The OS is the source of truth (nothing is saved in
//! `settings.json`): the switch on the settings page shows whether the entry starts this very program
//! (an entry left behind by a moved program, or disabled by the OS tools, reads as off; switching it on repairs it).
//!   Windows: `HKCU\...\Run`, value `Lancer` 
//!   Linux:   `$XDG_CONFIG_HOME/autostart/lancer.desktop`
//!   macOS:   `~/Library/LaunchAgents/app.lancer.Lancer.plist`
//! Android and other systems: not supported (the settings page hides the switch on Android).

use std::io;

/// The argument the autostart entry adds: the window stays hidden in the tray.
#[cfg_attr(target_os = "android", allow(dead_code))] // desktop only
pub const MINIMIZED_ARG: &str = "--minimized";

/// Is there an autostart entry that starts this executable?
pub fn autostart_enabled() -> bool {
    std::env::current_exe().ok().and_then(|exe| exe.to_str().map(os::enabled)).unwrap_or(false)
}

/// Add (`on`) or remove the autostart entry of this executable.
pub fn set_autostart(on: bool) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().ok_or_else(|| io::Error::other("the path of the program is not valid text"))?;
    os::set(on, exe)
}

#[cfg(windows)]
mod os {
    use std::io;

    use winreg::{enums::{HKEY_CURRENT_USER, KEY_SET_VALUE}, RegKey};

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Lancer";
    /// Where Task Manager and Settings note that a `Run` entry is switched off (the entry itself stays).
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    /// The first byte of that note is odd for "disabled"; no note means enabled.
    fn disabled_by_user() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(APPROVED)
            .and_then(|key| key.get_raw_value(NAME))
            .is_ok_and(|v| v.bytes.first().is_some_and(|b| b & 1 == 1))
    }

    fn delete(path: &str) -> io::Result<()> {
        match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_SET_VALUE).and_then(|key| key.delete_value(NAME)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn command(exe: &str) -> String {
        format!("\"{exe}\" {}", super::MINIMIZED_ARG)
    }

    pub fn enabled(exe: &str) -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(KEY)
            .and_then(|key| key.get_value::<String, _>(NAME))
            // Windows paths ignore case
            .is_ok_and(|value| value.to_lowercase() == command(exe).to_lowercase())
            && !disabled_by_user()
    }

    pub fn set(on: bool, exe: &str) -> io::Result<()> {
        delete(APPROVED)?; // forget an earlier "disabled"
        if on {
            RegKey::predef(HKEY_CURRENT_USER).create_subkey(KEY)?.0.set_value(NAME, &command(exe))
        } else {
            delete(KEY)
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::{fs, io, path::PathBuf};

    fn file() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(config.join("autostart").join("lancer.desktop"))
    }

    fn exec_line(exe: &str) -> String {
        format!("Exec=\"{exe}\" {}", super::MINIMIZED_ARG)
    }

    pub fn enabled(exe: &str) -> bool {
        let line = exec_line(exe);
        file().and_then(|f| fs::read_to_string(f).ok()).is_some_and(|text| {
            // desktop tools switch an entry off with one of these keys instead of removing it
            let off = text.lines().any(|l| l == "Hidden=true" || l == "X-GNOME-Autostart-enabled=false");
            !off && text.lines().any(|l| l == line)
        })
    }

    pub fn set(on: bool, exe: &str) -> io::Result<()> {
        let file = file().ok_or_else(|| io::Error::other("no config folder"))?;
        if !on {
            return match fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        // quoting rules of the Exec key: these characters would need escapes, which are not worth it here
        if exe.contains(['"', '`', '$', '\\', '%']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path of the program has characters an autostart entry cannot hold"));
        }
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&file, format!("[Desktop Entry]\nType=Application\nName=Lancer\n{}\nTerminal=false\n", exec_line(exe)))
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::{fs, io, path::PathBuf};

    fn file() -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/LaunchAgents/app.lancer.Lancer.plist"))
    }

    pub fn enabled(exe: &str) -> bool {
        let program = format!("<string>{exe}</string>");
        file().and_then(|f| fs::read_to_string(f).ok()).is_some_and(|text| text.contains(&program))
    }

    pub fn set(on: bool, exe: &str) -> io::Result<()> {
        let file = file().ok_or_else(|| io::Error::other("no home folder"))?;
        if !on {
            return match fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if exe.contains(['<', '>', '&']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path of the program has characters an autostart entry cannot hold"));
        }
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n<key>Label</key><string>app.lancer.Lancer</string>\n<key>ProgramArguments</key>\n<array><string>{exe}</string><string>{}</string></array>\n<key>RunAtLoad</key><true/>\n</dict>\n</plist>\n",
            super::MINIMIZED_ARG
        );
        fs::write(&file, plist)
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod os {
    use std::io;

    pub fn enabled(_exe: &str) -> bool {
        false
    }

    pub fn set(_on: bool, _exe: &str) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}
