//! Walks a drive once and remembers the size of every folder.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::safety::protected_reason;

pub const REPARSE: u32 = 0x400;
/// Offline / recall-on-open / recall-on-data-access: cloud files that aren't really on this disk.
pub const CLOUD_ONLY: u32 = 0x1000 | 0x40000 | 0x40_0000;
const TOP_FILES: usize = 500;

pub fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

#[derive(Clone, Copy, Default)]
pub struct DirInfo {
    pub size: u64,
    pub files: u64,
    pub denied: bool,
}

#[derive(Default)]
pub struct ScanData {
    pub dirs: HashMap<String, DirInfo>,
    pub top: Vec<(u64, PathBuf)>,
    pub ext: Vec<(String, u64)>,
}

impl ScanData {
    /// Keeps sizes right after something was removed or moved away.
    pub fn forget(&mut self, path: &Path, size: u64, files: u64) {
        let k = key(path);
        let prefix = format!("{k}\\");
        self.dirs.retain(|d, _| *d != k && !d.starts_with(&prefix));
        self.top.retain(|(_, p)| {
            let pk = key(p);
            pk != k && !pk.starts_with(&prefix)
        });
        let mut cur = path.parent();
        while let Some(par) = cur {
            if let Some(d) = self.dirs.get_mut(&key(par)) {
                d.size = d.size.saturating_sub(size);
                d.files = d.files.saturating_sub(files);
            }
            cur = par.parent();
        }
    }
}

#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
    pub running: AtomicBool,
    pub done: AtomicBool,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
    pub started: Mutex<Option<Instant>>,
    pub elapsed: Mutex<Duration>,
}

pub struct Scan {
    pub drive: char,
    pub progress: Arc<Progress>,
    pub data: Arc<Mutex<ScanData>>,
}

impl Scan {
    pub fn new(drive: char) -> Self {
        Self { drive, progress: Arc::default(), data: Arc::default() }
    }

    pub fn running(&self) -> bool {
        self.progress.running.load(Ordering::Relaxed)
    }

    pub fn done(&self) -> bool {
        self.progress.done.load(Ordering::Relaxed)
    }

    pub fn start(&self) {
        if self.running() {
            return;
        }
        let p = self.progress.clone();
        p.files.store(0, Ordering::Relaxed);
        p.bytes.store(0, Ordering::Relaxed);
        p.errors.store(0, Ordering::Relaxed);
        p.done.store(false, Ordering::Relaxed);
        p.cancel.store(false, Ordering::Relaxed);
        p.running.store(true, Ordering::Relaxed);
        *p.started.lock().unwrap() = Some(Instant::now());
        *self.data.lock().unwrap() = ScanData::default();
        let data = self.data.clone();
        let root = PathBuf::from(format!("{}:\\", self.drive));
        std::thread::Builder::new()
            .name(format!("scan {}", self.drive))
            .stack_size(512 << 20) // folder trees can be very deep
            .spawn(move || {
                let mut w = Walker { p: p.clone(), data: data.clone(), heap: BinaryHeap::new(), ext: HashMap::new() };
                w.walk(&root);
                let mut top: Vec<_> = w.heap.into_iter().map(|Reverse(t)| t).collect();
                top.sort_by(|a, b| b.0.cmp(&a.0));
                let mut ext: Vec<_> = w.ext.into_iter().collect();
                ext.sort_by(|a, b| b.1.cmp(&a.1));
                {
                    let mut d = data.lock().unwrap();
                    d.top = top;
                    d.ext = ext;
                }
                let started = p.started.lock().unwrap().unwrap_or_else(Instant::now);
                *p.elapsed.lock().unwrap() = started.elapsed();
                p.done.store(!p.cancel.load(Ordering::Relaxed), Ordering::Relaxed);
                p.running.store(false, Ordering::Relaxed);
            })
            .expect("could not start scan thread");
    }

    pub fn elapsed(&self) -> Duration {
        if self.running() {
            self.progress.started.lock().unwrap().map(|s| s.elapsed()).unwrap_or_default()
        } else {
            *self.progress.elapsed.lock().unwrap()
        }
    }
}

struct Walker {
    p: Arc<Progress>,
    data: Arc<Mutex<ScanData>>,
    heap: BinaryHeap<Reverse<(u64, PathBuf)>>,
    ext: HashMap<String, u64>,
}

impl Walker {
    fn walk(&mut self, path: &Path) -> (u64, u64) {
        *self.p.current.lock().unwrap() = path.display().to_string();
        let rd = match std::fs::read_dir(path) {
            Ok(r) => r,
            Err(_) => {
                self.p.errors.fetch_add(1, Ordering::Relaxed);
                self.data.lock().unwrap().dirs.insert(key(path), DirInfo { denied: true, ..Default::default() });
                return (0, 0);
            }
        };
        let (mut total, mut files) = (0u64, 0u64);
        for e in rd.flatten() {
            if self.p.cancel.load(Ordering::Relaxed) {
                break;
            }
            // On Windows this comes from the directory listing itself and doesn't follow links.
            let Ok(md) = e.metadata() else {
                self.p.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            let attrs = md.file_attributes();
            if attrs & REPARSE != 0 {
                continue; // junctions/symlinks: the target is counted where it really lives
            }
            if md.is_dir() {
                let (s, f) = self.walk(&e.path());
                total += s;
                files += f;
            } else {
                let size = if attrs & CLOUD_ONLY != 0 { 0 } else { md.len() };
                total += size;
                files += 1;
                self.p.files.fetch_add(1, Ordering::Relaxed);
                self.p.bytes.fetch_add(size, Ordering::Relaxed);
                let path = e.path();
                let ext = path
                    .extension()
                    .map(|x| format!(".{}", x.to_string_lossy().to_lowercase()))
                    .unwrap_or_else(|| "(no extension)".into());
                *self.ext.entry(ext).or_default() += size;
                if self.heap.len() < TOP_FILES {
                    self.heap.push(Reverse((size, path)));
                } else if self.heap.peek().is_some_and(|Reverse((s, _))| size > *s) {
                    self.heap.pop();
                    self.heap.push(Reverse((size, path)));
                }
            }
        }
        self.data.lock().unwrap().dirs.insert(key(path), DirInfo { size: total, files, denied: false });
        (total, files)
    }
}

/// Measures a folder without a full scan, giving up after `limit`.
pub fn quick_size(path: &Path, limit: Duration) -> (u64, u64) {
    let deadline = Instant::now() + limit;
    let (mut total, mut files) = (0, 0);
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        if Instant::now() > deadline {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&p) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let attrs = md.file_attributes();
            if attrs & REPARSE != 0 {
                continue;
            }
            if md.is_dir() {
                stack.push(e.path());
            } else if attrs & CLOUD_ONLY == 0 {
                total += md.len();
                files += 1;
            }
        }
    }
    (total, files)
}

/// Size and file count, from the scan when it has it.
pub fn entry_info(path: &Path, data: Option<&ScanData>) -> (u64, u64) {
    if path.is_dir() {
        if let Some(d) = data.and_then(|d| d.dirs.get(&key(path))) {
            return (d.size, d.files);
        }
        return quick_size(path, Duration::from_secs(20));
    }
    (file_size(path).unwrap_or(0), 1)
}

/// Works even for files like hiberfil.sys that can't be opened.
pub fn file_size(path: &Path) -> Option<u64> {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        return Some(md.len());
    }
    let parent = path.parent()?;
    let k = key(path);
    std::fs::read_dir(parent).ok()?.flatten().find(|e| key(&e.path()) == k)?.metadata().ok().map(|m| m.len())
}

#[derive(Clone)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub files: Option<u64>,
    pub modified: Option<SystemTime>,
    pub link: bool,
    pub cloud: bool,
    pub denied: bool,
    pub protected: Option<&'static str>,
}

pub struct Listing {
    pub path: PathBuf,
    pub size: Option<u64>,
    pub files: Option<u64>,
    pub items: Vec<Item>,
    pub error: Option<String>,
}

pub fn list_dir(path: &Path, data: Option<&ScanData>) -> Listing {
    let mut items = Vec::new();
    let mut error = None;
    match std::fs::read_dir(path) {
        Err(e) => error = Some(e.to_string()),
        Ok(rd) => {
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                let attrs = md.file_attributes();
                let p = e.path();
                let link = attrs & REPARSE != 0;
                let cloud = attrs & CLOUD_ONLY != 0;
                let is_dir = md.is_dir();
                let (size, files, denied) = if is_dir {
                    match data.and_then(|d| d.dirs.get(&key(&p))).filter(|_| !link) {
                        Some(d) => (Some(d.size), Some(d.files), d.denied),
                        None if link => (Some(0), None, false),
                        None => (None, None, false),
                    }
                } else {
                    (Some(if cloud { 0 } else { md.len() }), Some(1), false)
                };
                items.push(Item {
                    name: e.file_name().to_string_lossy().into_owned(),
                    protected: protected_reason(&p),
                    path: p,
                    is_dir,
                    size,
                    files,
                    modified: md.modified().ok(),
                    link,
                    cloud,
                    denied,
                });
            }
        }
    }
    items.sort_by(|a, b| (a.size.is_none(), std::cmp::Reverse(a.size)).cmp(&(b.size.is_none(), std::cmp::Reverse(b.size))));
    let d = data.and_then(|d| d.dirs.get(&key(path)));
    Listing { path: path.to_path_buf(), size: d.map(|d| d.size), files: d.map(|d| d.files), items, error }
}

/// Permanently deletes a file or folder, clearing read-only flags that block it.
pub fn force_remove(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if md.is_dir() && md.file_attributes() & REPARSE == 0 {
        if std::fs::remove_dir_all(path).is_ok() {
            return Ok(());
        }
        clear_readonly(path);
        std::fs::remove_dir_all(path)
    } else if md.is_dir() {
        std::fs::remove_dir(path) // a junction: remove the link, never what it points to
    } else {
        if std::fs::remove_file(path).is_ok() {
            return Ok(());
        }
        clear_readonly(path);
        std::fs::remove_file(path)
    }
}

fn clear_readonly(path: &Path) {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        let mut perm = md.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(path, perm);
        if md.is_dir() && md.file_attributes() & REPARSE == 0 {
            if let Ok(rd) = std::fs::read_dir(path) {
                for e in rd.flatten() {
                    clear_readonly(&e.path());
                }
            }
        }
    }
}
