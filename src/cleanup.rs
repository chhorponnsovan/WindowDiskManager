//! Well-known places where disk space piles up.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::scan::{self, ScanData};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Temp/cache folder whose contents can be cleared.
    Clear,
    /// A folder to review by hand.
    Review,
    /// Removed through Windows Settings.
    Settings,
    /// Explanation only.
    Info,
}

#[derive(Clone)]
pub struct CleanupItem {
    pub name: &'static str,
    pub path: PathBuf,
    pub kind: Kind,
    pub note: &'static str,
    pub size: u64,
}

fn env(name: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_default())
}

pub fn candidates() -> Vec<(&'static str, PathBuf, Kind, &'static str)> {
    let local = env("LOCALAPPDATA");
    let profile = env("USERPROFILE");
    let windows = std::env::var("SystemRoot").map(PathBuf::from).unwrap_or_else(|_| r"C:\Windows".into());
    let sys = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())));
    vec![
        ("Your temporary files", env("TEMP"), Kind::Clear,
         "Leftovers apps were meant to delete. Safe to clear; files in use are skipped."),
        ("Windows temporary files", windows.join("Temp"), Kind::Clear,
         "Safe to clear. Some files need administrator rights and are skipped."),
        ("Windows Update downloads", windows.join(r"SoftwareDistribution\Download"), Kind::Clear,
         "Installer files for updates already applied. Needs administrator rights; Disk Cleanup can also remove them."),
        ("Crash dumps", local.join("CrashDumps"), Kind::Clear, "Memory dumps from crashed apps. Safe to clear."),
        ("Chrome cache", local.join(r"Google\Chrome\User Data\Default\Cache"), Kind::Clear,
         "Cached web pages. Close Chrome first. Sites load a little slower once."),
        ("Edge cache", local.join(r"Microsoft\Edge\User Data\Default\Cache"), Kind::Clear,
         "Cached web pages. Close Edge first."),
        ("npm cache", local.join("npm-cache"), Kind::Clear, "Downloaded JavaScript packages; npm downloads them again when needed."),
        ("pip cache", local.join(r"pip\Cache"), Kind::Clear, "Downloaded Python packages; pip downloads them again when needed."),
        ("Cargo registry cache", profile.join(r".cargo\registry\cache"), Kind::Clear,
         "Downloaded Rust crates; cargo downloads them again when needed."),
        ("Downloads folder", profile.join("Downloads"), Kind::Review,
         "Often full of old installers, ISOs and zips. Review it and recycle or move what you no longer need."),
        ("Desktop", profile.join("Desktop"), Kind::Review, "Big files on the desktop are easy to forget. Review it."),
        ("Previous Windows installation", sys.join("Windows.old"), Kind::Settings,
         "Left over from a Windows upgrade. Remove it with Settings > System > Storage > Temporary files."),
        ("Hibernation file", sys.join("hiberfil.sys"), Kind::Info,
         "Used for hibernate and fast startup. To remove it, run  powercfg /h off  in a terminal opened as administrator."),
        ("Page file", sys.join("pagefile.sys"), Kind::Info, "Windows virtual memory. Managed by Windows; leave it alone."),
    ]
}

pub fn is_clear_target(path: &Path) -> bool {
    let k = scan::key(path);
    candidates().iter().any(|(_, p, kind, _)| *kind == Kind::Clear && scan::key(p) == k)
}

pub fn measure(data: &dyn Fn(&Path) -> Option<(u64, u64)>) -> Vec<CleanupItem> {
    let mut out = Vec::new();
    for (name, path, kind, note) in candidates() {
        if path.as_os_str().is_empty() {
            continue;
        }
        let size = if path.is_dir() {
            data(&path).map(|d| d.0).unwrap_or_else(|| scan::quick_size(&path, Duration::from_secs(15)).0)
        } else {
            match scan::file_size(&path) {
                Some(s) => s,
                None => continue,
            }
        };
        out.push(CleanupItem { name, path, kind, note, size });
    }
    out.sort_by(|a, b| b.size.cmp(&a.size));
    out
}

pub fn from_scan(data: &ScanData, path: &Path) -> Option<(u64, u64)> {
    data.dirs.get(&scan::key(path)).map(|d| (d.size, d.files))
}

/// Permanently deletes what is inside a temp/cache folder, skipping what is in use.
pub fn clear_folder(path: &Path) -> (u64, u64) {
    let (mut freed, mut skipped) = (0u64, 0u64);
    let Ok(rd) = std::fs::read_dir(path) else { return (0, 1) };
    for e in rd.flatten() {
        let p = e.path();
        let (before, _) = if p.is_dir() { scan::quick_size(&p, Duration::from_secs(30)) } else { (scan::file_size(&p).unwrap_or(0), 1) };
        if scan::force_remove(&p).is_ok() {
            freed += before;
        } else {
            let after = if p.is_dir() { scan::quick_size(&p, Duration::from_secs(30)).0 } else { scan::file_size(&p).unwrap_or(0) };
            freed += before.saturating_sub(after);
            skipped += 1;
        }
    }
    (freed, skipped)
}
