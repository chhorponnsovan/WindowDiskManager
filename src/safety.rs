//! Places the app refuses to delete or move, because doing so would break Windows or apps.

use std::path::Path;

fn norm(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| norm(Path::new(&v)))
}

pub fn protected_reason(path: &Path) -> Option<&'static str> {
    let n = norm(path);
    let parts: Vec<&str> = n.split('\\').collect();
    if parts.len() <= 1 {
        return Some("This is a whole drive.");
    }
    if parts.iter().any(|p| *p == "$recycle.bin" || *p == "system volume information") {
        return Some("Windows system area.");
    }
    match parts[1] {
        "program files" | "program files (x86)" => {
            return Some("Installed program: uninstall it from Settings > Apps instead of deleting files.");
        }
        "programdata" => return Some("App data shared by installed programs; uninstall the app instead."),
        "windows" | "recovery" | "boot" | "config.msi" | "msocache" | "perflogs" | "$winreagent"
        | "$windows.~bt" | "$windows.~ws" | "$sysreset" | "$getcurrent" | "esd" | "windowsapps"
        | "wpsystem" => return Some("Windows system folder."),
        _ => {}
    }
    if parts.len() == 2
        && matches!(parts[1], "pagefile.sys" | "hiberfil.sys" | "swapfile.sys" | "dumpstack.log.tmp" | "users")
    {
        return Some("Windows system file.");
    }
    if let Some(profile) = env("USERPROFILE") {
        let mut keep = vec![profile.clone()];
        keep.extend(env("APPDATA"));
        keep.extend(env("LOCALAPPDATA"));
        for sub in [
            "desktop", "documents", "downloads", "pictures", "music", "videos", "onedrive", "appdata",
            "appdata\\locallow", "favorites", "contacts", "saved games", "links", "searches",
        ] {
            keep.push(format!("{profile}\\{sub}"));
        }
        if keep.contains(&n) {
            return Some("Windows profile folder. You can clean up what is inside it, but not the folder itself.");
        }
    }
    if parts.len() == 3 && parts[1] == "users" {
        return Some("A user's whole profile folder.");
    }
    if let Ok(exe) = std::env::current_exe() {
        if norm(&exe) == n {
            return Some("This is Window Disk Manager itself.");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::protected_reason;
    use std::path::Path;

    #[test]
    fn system_places_are_protected() {
        for p in [
            r"C:\", r"D:\", r"C:\Windows", r"C:\Windows\System32\drivers", r"C:\Program Files\App",
            r"C:\Program Files (x86)", r"C:\ProgramData\Vendor", r"C:\Users", r"C:\pagefile.sys",
            r"C:\hiberfil.sys", r"D:\$RECYCLE.BIN\S-1-5", r"C:\System Volume Information", r"C:\$WinREAgent",
        ] {
            assert!(protected_reason(Path::new(p)).is_some(), "{p} should be protected");
        }
    }

    #[test]
    fn profile_roots_are_protected_but_their_contents_are_not() {
        let profile = std::env::var("USERPROFILE").unwrap();
        assert!(protected_reason(Path::new(&profile)).is_some());
        assert!(protected_reason(&Path::new(&profile).join("Downloads")).is_some());
        assert!(protected_reason(&Path::new(&profile).join("Downloads").join("setup.exe")).is_none());
        assert!(protected_reason(&Path::new(&profile).join(r"AppData\Local\pip\Cache")).is_none());
    }

    #[test]
    fn ordinary_folders_are_not_protected() {
        for p in [r"D:\Games\Old", r"C:\ST", r"D:\ollama\models"] {
            assert!(protected_reason(Path::new(p)).is_none(), "{p} should not be protected");
        }
    }
}
