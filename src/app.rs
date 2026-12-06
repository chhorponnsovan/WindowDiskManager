use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};

use crate::ai::{self, Assistant, Models};
use crate::cleanup::{self, CleanupItem, Kind};
use crate::safety::protected_reason;
use crate::scan::{self, Item, Listing, Scan, ScanData};
use crate::util::{self, opt_size, size};
use crate::win::{self, DriveInfo};

const PALETTE: [Color32; 10] = [
    Color32::from_rgb(91, 156, 255),
    Color32::from_rgb(63, 191, 127),
    Color32::from_rgb(240, 180, 60),
    Color32::from_rgb(199, 125, 255),
    Color32::from_rgb(255, 122, 162),
    Color32::from_rgb(76, 201, 214),
    Color32::from_rgb(255, 159, 90),
    Color32::from_rgb(155, 214, 90),
    Color32::from_rgb(138, 161, 255),
    Color32::from_rgb(231, 198, 107),
];
const RED: Color32 = Color32::from_rgb(239, 91, 91);
const AMBER: Color32 = Color32::from_rgb(240, 180, 60);
const GREEN: Color32 = Color32::from_rgb(63, 191, 127);
const MUTED: Color32 = Color32::from_rgb(144, 151, 166);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Explore,
    Largest,
    Types,
    Cleanup,
    Ai,
}

#[derive(Clone)]
enum Op {
    Recycle,
    Delete,
    Move,
    Clear,
    EmptyBin(char),
}

struct Confirm {
    op: Op,
    path: PathBuf,
    size: Option<u64>,
    dest: String,
}

struct OpMsg {
    ok: bool,
    text: String,
}

/// Things the user clicked during this frame, applied once drawing is done.
enum Ui {
    Go(PathBuf),
    Select(Item),
    Ask(Op, PathBuf, Option<u64>),
    AskAi(Item),
    ReviewFolder,
}

pub struct App {
    scans: Vec<Scan>,
    drives: Arc<Mutex<Vec<DriveInfo>>>,
    drive: usize,
    cwd: PathBuf,
    listing: Option<Listing>,
    listing_dirty: bool,
    was_scanning: bool,
    last_list: Instant,
    tab: Tab,
    selected: Option<Item>,
    confirm: Option<Confirm>,
    tx: Sender<OpMsg>,
    rx: Receiver<OpMsg>,
    busy: Option<String>,
    toast: Option<(String, bool, Instant)>,
    cleanup: Arc<Mutex<Option<Vec<CleanupItem>>>>,
    cleanup_started: bool,
    ai: Assistant,
    custom_model: String,
    ram_gb: f64,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let letters = win::fixed_drives();
        let scans: Vec<Scan> = letters.iter().map(|&d| Scan::new(d)).collect();
        for s in &scans {
            s.start();
        }
        let drives = Arc::new(Mutex::new(letters.iter().map(|&d| win::drive_info(d)).collect::<Vec<_>>()));
        {
            let drives = drives.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(3));
                    let fresh: Vec<_> = letters.iter().map(|&d| win::drive_info(d)).collect();
                    *drives.lock().unwrap() = fresh;
                }
            });
        }
        let (tx, rx) = channel();
        let mut cwd = PathBuf::from(format!("{}:\\", scans.first().map_or('C', |s| s.drive)));
        // Optional: --open <folder>  --tab explore|largest|types|cleanup|ai
        let args: Vec<String> = std::env::args().collect();
        let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        if let Some(p) = arg("--open").map(PathBuf::from).filter(|p| p.is_dir()) {
            cwd = p;
        }
        let tab = match arg("--tab").as_deref() {
            Some("largest") => Tab::Largest,
            Some("types") => Tab::Types,
            Some("cleanup") => Tab::Cleanup,
            Some("ai") => Tab::Ai,
            _ => Tab::Explore,
        };
        let drive = scans.iter().position(|s| cwd.to_string_lossy().to_ascii_uppercase().starts_with(s.drive)).unwrap_or(0);
        Self {
            scans,
            drives,
            drive,
            cwd,
            listing: None,
            listing_dirty: true,
            was_scanning: true,
            last_list: Instant::now(),
            tab,
            selected: None,
            confirm: None,
            tx,
            rx,
            busy: None,
            toast: None,
            cleanup: Arc::default(),
            cleanup_started: false,
            ai: Assistant::new(),
            custom_model: String::new(),
            ram_gb: win::total_ram_gb(),
        }
    }

    fn scan_for(&self, path: &Path) -> Option<&Scan> {
        let c = path.to_string_lossy().chars().next()?.to_ascii_uppercase();
        self.scans.iter().find(|s| s.drive == c)
    }

    fn cur_scan(&self) -> Option<&Scan> {
        self.scans.get(self.drive)
    }

    fn toast(&mut self, text: impl Into<String>, ok: bool) {
        self.toast = Some((text.into(), ok, Instant::now()));
    }

    fn go(&mut self, path: PathBuf) {
        if let Some(i) = self.scans.iter().position(|s| Some(s.drive) == path.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase())) {
            self.drive = i;
        }
        self.cwd = path;
        self.selected = None;
        self.listing_dirty = true;
        self.tab = Tab::Explore;
    }

    fn refresh_listing(&mut self) {
        let scanning = self.cur_scan().is_some_and(|s| s.running());
        if self.was_scanning && !scanning {
            self.listing_dirty = true;
        }
        self.was_scanning = scanning;
        if !self.listing_dirty && !(scanning && self.last_list.elapsed() > Duration::from_millis(1500)) {
            return;
        }
        let listing = match self.scan_for(&self.cwd) {
            Some(s) => {
                let d = s.data.lock().unwrap();
                scan::list_dir(&self.cwd, Some(&d))
            }
            None => scan::list_dir(&self.cwd, None),
        };
        if let Some(sel) = &self.selected {
            if let Some(fresh) = listing.items.iter().find(|i| i.path == sel.path) {
                self.selected = Some(fresh.clone());
            }
        }
        self.listing = Some(listing);
        self.listing_dirty = false;
        self.last_list = Instant::now();
    }

    fn poll_ops(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.busy = None;
            self.toast(msg.text, msg.ok);
            self.listing_dirty = true;
            if msg.ok {
                if let Some(sel) = &self.selected {
                    if !sel.path.exists() {
                        self.selected = None;
                    }
                }
                self.cleanup_started = false;
            }
        }
    }

    fn start_op(&mut self, op: Op, path: PathBuf, dest: String) {
        let data = self.scan_for(&path).map(|s| s.data.clone());
        let tx = self.tx.clone();
        self.busy = Some(match &op {
            Op::Recycle => "Sending to the Recycle Bin…".into(),
            Op::Delete => "Deleting…".into(),
            Op::Move => "Moving… Windows shows its own progress window for big moves.".into(),
            Op::Clear => "Clearing…".into(),
            Op::EmptyBin(d) => format!("Emptying the Recycle Bin on {d}:…"),
        });
        std::thread::spawn(move || {
            let cached = data.as_ref().and_then(|d| {
                let d = d.lock().unwrap();
                cleanup::from_scan(&d, &path)
            });
            let measure = || cached.unwrap_or_else(|| scan::entry_info(&path, None));
            let forget = |size: u64, files: u64| {
                if let Some(d) = &data {
                    d.lock().unwrap().forget(&path, size, files);
                }
            };
            let msg = match op {
                Op::EmptyBin(d) => {
                    let (bytes, _) = win::recycle_bin_info(d);
                    match win::empty_recycle_bin(d) {
                        Ok(()) => OpMsg { ok: true, text: format!("Recycle Bin on {d}: emptied, {} freed", size(bytes)) },
                        Err(e) => OpMsg { ok: false, text: e },
                    }
                }
                Op::Clear => {
                    let (freed, skipped) = cleanup::clear_folder(&path);
                    forget(freed, 0);
                    if let Some(d) = &data {
                        let (left, files) = scan::quick_size(&path, Duration::from_secs(10));
                        d.lock().unwrap().dirs.insert(scan::key(&path), scan::DirInfo { size: left, files, denied: false });
                    }
                    let extra = if skipped > 0 { format!(" · {skipped} items in use were skipped") } else { String::new() };
                    OpMsg { ok: true, text: format!("Freed {}{extra}", size(freed)) }
                }
                Op::Recycle | Op::Delete | Op::Move => {
                    let (bytes, files) = measure();
                    let result = match op {
                        Op::Recycle => win::recycle(&path),
                        Op::Delete => scan::force_remove(&path).map_err(|e| e.to_string()),
                        _ => std::fs::create_dir_all(&dest).map_err(|e| e.to_string()).and_then(|_| win::move_to(&path, Path::new(&dest))),
                    };
                    match result {
                        Err(e) => OpMsg { ok: false, text: e },
                        Ok(()) if path.exists() => OpMsg { ok: false, text: "Windows didn't finish; part of it is still there.".into() },
                        Ok(()) => {
                            forget(bytes, files);
                            let text = match op {
                                Op::Recycle => format!("Sent {} to the Recycle Bin. Empty the bin to actually free the space.", size(bytes)),
                                Op::Delete => format!("Deleted {} permanently", size(bytes)),
                                _ => format!("Moved {} to {dest}", size(bytes)),
                            };
                            OpMsg { ok: true, text }
                        }
                    }
                }
            };
            let _ = tx.send(msg);
        });
    }

    fn ask(&mut self, op: Op, path: PathBuf, size: Option<u64>) {
        if let Op::Recycle | Op::Delete | Op::Move = op {
            if let Some(reason) = protected_reason(&path) {
                self.toast(format!("Blocked for safety: {reason}"), false);
                return;
            }
        }
        if let Op::Clear = op {
            if !cleanup::is_clear_target(&path) {
                return;
            }
        }
        let dest = match op {
            Op::Move => {
                let src_drive = path.to_string_lossy().chars().next().unwrap_or('C').to_ascii_uppercase();
                let other = self.scans.iter().map(|s| s.drive).find(|&d| d != src_drive);
                other.map(|d| format!("{d}:\\Moved from {src_drive}")).unwrap_or_default()
            }
            _ => String::new(),
        };
        self.confirm = Some(Confirm { op, path, size, dest });
    }

    fn apply(&mut self, actions: Vec<Ui>) {
        for a in actions {
            match a {
                Ui::Go(p) => self.go(p),
                Ui::Select(i) => self.selected = Some(i),
                Ui::Ask(op, p, s) => self.ask(op, p, s),
                Ui::AskAi(item) => {
                    let children = if item.is_dir {
                        let d = self.scan_for(&item.path).map(|s| s.data.clone());
                        let l = match &d {
                            Some(d) => scan::list_dir(&item.path, Some(&d.lock().unwrap())),
                            None => scan::list_dir(&item.path, None),
                        };
                        l.items
                    } else {
                        Vec::new()
                    };
                    let facts = facts(&item, &children, false);
                    self.ai.ask(item.name.clone(), facts);
                }
                Ui::ReviewFolder => {
                    if let Some(l) = &self.listing {
                        let item = Item {
                            name: l.path.display().to_string(),
                            path: l.path.clone(),
                            is_dir: true,
                            size: l.size,
                            files: l.files,
                            modified: None,
                            link: false,
                            cloud: false,
                            denied: false,
                            protected: protected_reason(&l.path),
                        };
                        let facts = facts(&item, &l.items, true);
                        self.ai.ask(format!("review of {}", l.path.display()), facts);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ drive cards
    fn drives_ui(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Ui>) {
        let drives = self.drives.lock().unwrap().clone();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Window Disk Manager").strong());
            ui.label(RichText::new("See what fills your drives and clean it up safely").color(MUTED));
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let w = ((ui.available_width() - 12.0 * (drives.len().max(1) as f32 - 1.0)) / drives.len().max(1) as f32).clamp(280.0, 520.0);
            for (i, d) in drives.iter().enumerate() {
                let Some(scan) = self.scans.iter().find(|s| s.drive == d.letter) else { continue };
                let selected = i == self.drive;
                let frame = egui::Frame::group(ui.style())
                    .stroke(Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { PALETTE[0] } else { ui.visuals().widgets.noninteractive.bg_stroke.color }))
                    .inner_margin(10.0);
                let r = frame.show(ui, |ui| ui.vertical(|ui| {
                    ui.set_width(w);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{}: drive", d.letter)).size(17.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("free of {}", size(d.total))).color(MUTED));
                            ui.label(RichText::new(size(d.free)).strong());
                        });
                    });
                    let used = if d.total > 0 { 1.0 - d.free as f32 / d.total as f32 } else { 0.0 };
                    let color = if used > 0.92 { RED } else if used > 0.8 { AMBER } else { GREEN };
                    bar(ui, used, color, 10.0, ui.available_width());
                    ui.horizontal(|ui| {
                        let p = &scan.progress;
                        let status = if scan.running() {
                            format!(
                                "Scanning… {} files, {} so far ({}s)",
                                util::num(p.files.load(Ordering::Relaxed)),
                                size(p.bytes.load(Ordering::Relaxed)),
                                scan.elapsed().as_secs()
                            )
                        } else if scan.done() {
                            let used_bytes = d.total.saturating_sub(d.free);
                            let missing = used_bytes.saturating_sub(p.bytes.load(Ordering::Relaxed));
                            let mut s = format!("Scanned {} files in {}s", util::num(p.files.load(Ordering::Relaxed)), scan.elapsed().as_secs());
                            if missing > 1 << 30 {
                                s += &format!(" · {} in system areas it can't read", size(missing));
                            }
                            s
                        } else {
                            "Not scanned".into()
                        };
                        ui.label(RichText::new(status).small().color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add_enabled(!scan.running(), egui::Button::new("Rescan")).clicked() {
                                scan.start();
                                if selected {
                                    self.listing_dirty = true;
                                }
                            }
                            if d.recycle > 0
                                && ui
                                    .button(RichText::new(format!("Empty Recycle Bin ({})", size(d.recycle))).color(RED))
                                    .on_hover_text("Files you recycle still use space until the bin is emptied")
                                    .clicked()
                            {
                                acts.push(Ui::Ask(Op::EmptyBin(d.letter), PathBuf::from(format!("{}:\\", d.letter)), Some(d.recycle)));
                            }
                        });
                    });
                }));
                if r.response.interact(Sense::click()).clicked() && !selected {
                    acts.push(Ui::Go(PathBuf::from(format!("{}:\\", d.letter))));
                }
            }
        });
        ui.add_space(6.0);
    }

    // ------------------------------------------------------------------ explore
    fn explore_ui(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Ui>) {
        let Some(listing) = &self.listing else { return };
        // breadcrumbs
        ui.horizontal_wrapped(|ui| {
            let mut acc = PathBuf::new();
            for (i, comp) in listing.path.components().enumerate() {
                acc.push(comp);
                let label = comp.as_os_str().to_string_lossy().to_string();
                if matches!(comp, std::path::Component::RootDir) {
                    continue;
                }
                if i > 0 {
                    ui.label(RichText::new("›").color(MUTED));
                }
                let target = if i == 0 { PathBuf::from(format!("{label}\\")) } else { acc.clone() };
                if ui.link(if i == 0 { format!("{label}\\") } else { label }).clicked() {
                    acts.push(Ui::Go(target));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Open in Explorer").clicked() {
                    win::open(&listing.path.to_string_lossy());
                }
                if ui.button("Up").clicked() {
                    if let Some(p) = listing.path.parent() {
                        acts.push(Ui::Go(p.to_path_buf()));
                    }
                }
                ui.label(RichText::new(format!("{} · {} files", opt_size(listing.size), listing.files.map(util::num).unwrap_or("—".into()))).color(MUTED));
            });
        });
        if let Some(e) = &listing.error {
            ui.colored_label(RED, format!("Can't open this folder: {e}"));
            return;
        }
        if self.cur_scan().is_some_and(|s| s.running()) {
            ui.colored_label(AMBER, "Still scanning: folder sizes fill in as the scan goes. Folders showing “—” aren't measured yet.");
        }
        if let Some(reason) = protected_reason(&listing.path).filter(|_| listing.path.components().count() > 2) {
            ui.colored_label(AMBER, format!("Protected: {reason}"));
        }
        ui.add_space(4.0);
        treemap(ui, &listing.items, acts);
        ui.add_space(6.0);

        let total = listing.size.unwrap_or_else(|| listing.items.iter().filter_map(|i| i.size).sum()).max(1);
        let items = &listing.items;
        let selected = self.selected.as_ref().map(|s| s.path.clone());
        TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(220.0).clip(true))
            .column(Column::exact(80.0))
            .column(Column::exact(110.0))
            .column(Column::exact(60.0))
            .column(Column::exact(80.0))
            .column(Column::exact(86.0))
            .header(22.0, |mut h| {
                for t in ["Name", "Size", "", "% of folder", "Files", "Modified"] {
                    h.col(|ui| {
                        ui.label(RichText::new(t).small().color(MUTED));
                    });
                }
            })
            .body(|body| {
                body.rows(24.0, items.len(), |mut row| {
                    let it = &items[row.index()];
                    row.set_selected(selected.as_ref() == Some(&it.path));
                    row.col(|ui| {
                        icon(ui, it);
                        ui.label(&it.name);
                        if it.protected.is_some() {
                            ui.label(RichText::new("protected").small().color(AMBER)).on_hover_text(it.protected.unwrap_or_default());
                        }
                        if it.link {
                            ui.label(RichText::new("link").small().color(MUTED)).on_hover_text("Points to another place; counted there");
                        } else if it.denied {
                            ui.label(RichText::new("no access").small().color(AMBER)).on_hover_text("Windows needs admin rights to read this folder");
                        } else if it.cloud {
                            ui.label(RichText::new("cloud").small().color(MUTED)).on_hover_text("Only in the cloud, not on this disk");
                        }
                    });
                    row.col(|ui| {
                        ui.label(opt_size(it.size));
                    });
                    let pct = it.size.map(|s| s as f32 / total as f32).unwrap_or(0.0);
                    row.col(|ui| {
                        bar(ui, pct, PALETTE[0], 6.0, 100.0);
                    });
                    row.col(|ui| {
                        if it.size.is_some() {
                            ui.label(format!("{:.1}%", pct * 100.0));
                        }
                    });
                    row.col(|ui| {
                        if it.is_dir {
                            ui.label(it.files.map(util::num).unwrap_or_default());
                        }
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(util::date(it.modified)).color(MUTED));
                    });
                    let resp = row.response();
                    if resp.double_clicked() && it.is_dir && !it.link {
                        acts.push(Ui::Go(it.path.clone()));
                    } else if resp.clicked() {
                        acts.push(Ui::Select(it.clone()));
                    }
                    resp.context_menu(|ui| item_menu(ui, it, acts));
                });
            });
    }

    // ------------------------------------------------------------------ largest files
    fn largest_ui(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Ui>) {
        let Some(scan) = self.cur_scan() else { return };
        if scan.running() {
            ui.label(format!("The largest-files list for {}: is ready when its scan finishes.", scan.drive));
            return;
        }
        let rows: Vec<(u64, PathBuf)> = scan.data.lock().unwrap().top.iter().take(200).cloned().collect();
        let selected = self.selected.as_ref().map(|s| s.path.clone());
        TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(80.0))
            .column(Column::initial(300.0).clip(true))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for t in ["Size", "File", "Folder"] {
                    h.col(|ui| {
                        ui.label(RichText::new(t).small().color(MUTED));
                    });
                }
            })
            .body(|body| {
                body.rows(24.0, rows.len(), |mut row| {
                    let (bytes, path) = &rows[row.index()];
                    row.set_selected(selected.as_ref() == Some(path));
                    let item = file_item(path, *bytes);
                    row.col(|ui| {
                        ui.label(size(*bytes));
                    });
                    row.col(|ui| {
                        ui.label(&item.name);
                        if item.protected.is_some() {
                            ui.label(RichText::new("protected").small().color(AMBER));
                        }
                    });
                    row.col(|ui| {
                        let dir = path.parent().unwrap_or(path);
                        if ui.link(dir.display().to_string()).clicked() {
                            acts.push(Ui::Go(dir.to_path_buf()));
                        }
                    });
                    let resp = row.response();
                    if resp.clicked() {
                        acts.push(Ui::Select(item.clone()));
                    }
                    resp.context_menu(|ui| item_menu(ui, &item, acts));
                });
            });
    }

    fn types_ui(&mut self, ui: &mut egui::Ui) {
        let Some(scan) = self.cur_scan() else { return };
        if scan.running() {
            ui.label(format!("The file type breakdown for {}: is ready when its scan finishes.", scan.drive));
            return;
        }
        let ext: Vec<(String, u64)> = scan.data.lock().unwrap().ext.iter().take(30).cloned().collect();
        let max = ext.first().map_or(1, |e| e.1).max(1);
        egui::Grid::new("types").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
            for (i, (e, s)) in ext.iter().enumerate() {
                ui.label(e);
                bar(ui, *s as f32 / max as f32, PALETTE[i % PALETTE.len()], 10.0, (ui.available_width() - 120.0).max(200.0));
                ui.label(size(*s));
                ui.end_row();
            }
        });
    }

    // ------------------------------------------------------------------ cleanup
    fn cleanup_ui(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Ui>) {
        if !self.cleanup_started {
            self.cleanup_started = true;
            *self.cleanup.lock().unwrap() = None;
            let slot = self.cleanup.clone();
            let datas: Vec<Arc<Mutex<ScanData>>> = self.scans.iter().map(|s| s.data.clone()).collect();
            std::thread::spawn(move || {
                let lookup = |p: &Path| {
                    datas.iter().find_map(|d| cleanup::from_scan(&d.lock().unwrap(), p))
                };
                *slot.lock().unwrap() = Some(cleanup::measure(&lookup));
            });
        }
        ui.horizontal(|ui| {
            ui.label("Common places where space piles up. Nothing is touched until you click a button and confirm.");
            if ui.button("Measure again").clicked() {
                self.cleanup_started = false;
            }
        });
        ui.add_space(6.0);
        let items = self.cleanup.lock().unwrap().clone();
        let drives = self.drives.lock().unwrap().clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for d in drives.iter().filter(|d| d.recycle > 0) {
                card(ui, &format!("Recycle Bin ({}:)", d.letter), d.recycle, None,
                     &format!("{} deleted items still taking up space. Emptying it can't be undone.", util::num(d.recycle_items)), |ui| {
                    if ui.button(RichText::new("Empty it").color(RED)).clicked() {
                        acts.push(Ui::Ask(Op::EmptyBin(d.letter), PathBuf::from(format!("{}:\\", d.letter)), Some(d.recycle)));
                    }
                });
            }
            match items {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Measuring…");
                    });
                }
                Some(items) => {
                    for it in items {
                        card(ui, it.name, it.size, Some(&it.path), it.note, |ui| {
                            if it.kind == Kind::Clear && it.size > 0 && ui.button(RichText::new("Clear it").color(RED)).clicked() {
                                acts.push(Ui::Ask(Op::Clear, it.path.clone(), Some(it.size)));
                            }
                            if it.kind == Kind::Review && ui.button("Review it").clicked() {
                                acts.push(Ui::Go(it.path.clone()));
                            }
                            if it.kind == Kind::Settings && ui.button("Open Storage settings").clicked() {
                                win::open("ms-settings:storagesense");
                            }
                            if it.path.to_string_lossy().contains("SoftwareDistribution") && ui.button("Open Disk Cleanup").clicked() {
                                win::open_disk_cleanup();
                            }
                            if it.kind != Kind::Info && ui.button("Show").clicked() {
                                win::show_in_explorer(&it.path);
                            }
                        });
                    }
                }
            }
            card(ui, "Installed apps & games", 0, None,
                 "Programs are best removed with Windows' own uninstaller, which also cleans up their leftovers. Sort by size there to find the big ones.", |ui| {
                if ui.button("Open Installed apps").clicked() {
                    win::open("ms-settings:appsfeatures");
                }
            });
            card(ui, "Storage Sense", 0, None, "Windows can clear temp files and old Recycle Bin items automatically.", |ui| {
                if ui.button("Open Storage settings").clicked() {
                    win::open("ms-settings:storagesense");
                }
            });
        });
    }

    // ------------------------------------------------------------------ AI setup
    fn ai_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Local AI helper (optional)");
        ui.label("Ask a model running on this computer what a file or folder is and whether it's safe to remove. \
                  Nothing leaves your PC: the app only talks to Ollama on localhost. The app works fully without it.");
        ui.add_space(8.0);
        let models = self.ai.models.lock().unwrap().clone();
        match models {
            Models::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for Ollama…");
                });
            }
            Models::Offline { installed: false } => {
                ui.label("Step 1: install Ollama, the free program that runs AI models locally.");
                ui.horizontal(|ui| {
                    if ui.button("Download Ollama").clicked() {
                        win::open("https://ollama.com/download/windows");
                    }
                    if ui.button("I've installed it — check again").clicked() {
                        self.ai.refresh();
                    }
                });
            }
            Models::Offline { installed: true } => {
                ui.label("Ollama is installed but not running.");
                ui.horizontal(|ui| {
                    if ui.button("Start Ollama").clicked() {
                        self.ai.start_ollama();
                    }
                    if ui.button("Check again").clicked() {
                        self.ai.refresh();
                    }
                });
            }
            Models::Ready(list) => {
                ui.colored_label(GREEN, format!("Ollama is running with {} model(s).", list.len()));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Model to use:");
                    let before = self.ai.config.model.clone();
                    egui::ComboBox::from_id_salt("model").selected_text(&self.ai.config.model).width(260.0).show_ui(ui, |ui| {
                        for (name, bytes) in &list {
                            ui.selectable_value(&mut self.ai.config.model, name.clone(), format!("{name}  ({})", size(*bytes)));
                        }
                    });
                    if before != self.ai.config.model {
                        self.ai.config.save();
                    }
                    if ui.button("Refresh").clicked() {
                        self.ai.refresh();
                    }
                });
                let has_recommended = list.iter().any(|(n, _)| n == ai::RECOMMENDED_MODEL || n.starts_with(&format!("{}:", ai::RECOMMENDED_MODEL)));
                ui.add_space(6.0);
                if !has_recommended {
                    ui.label(format!(
                        "Recommended: {} ({} download). It runs on an ordinary laptop with 8 GB of RAM, no graphics card needed.",
                        ai::RECOMMENDED_MODEL, ai::RECOMMENDED_SIZE
                    ));
                    if ui.button(format!("Download {}", ai::RECOMMENDED_MODEL)).clicked() {
                        self.ai.download(ai::RECOMMENDED_MODEL);
                        self.ai.config.model = ai::RECOMMENDED_MODEL.into();
                        self.ai.config.save();
                    }
                } else if !self.ai.ready() {
                    if ui.button(format!("Use the recommended model ({})", ai::RECOMMENDED_MODEL)).clicked() {
                        self.ai.config.model = ai::RECOMMENDED_MODEL.into();
                        self.ai.config.save();
                    }
                }
                if self.ram_gb > 0.0 && self.ram_gb < 7.5 {
                    ui.colored_label(AMBER, format!("This PC has {:.0} GB of RAM; answers may be slow. A smaller model (for example qwen2.5:1.5b) is faster.", self.ram_gb));
                }
                ui.horizontal(|ui| {
                    ui.label("Download another model:");
                    ui.add(egui::TextEdit::singleline(&mut self.custom_model).hint_text("e.g. llama3.2:3b").desired_width(180.0));
                    if ui.add_enabled(!self.custom_model.trim().is_empty(), egui::Button::new("Download")).clicked() {
                        self.ai.download(self.custom_model.trim());
                    }
                    ui.hyperlink_to("Browse models", "https://ollama.com/library");
                });
            }
        }
        let pull = self.ai.pull.lock().unwrap().clone();
        if pull.active || pull.error.is_some() || !pull.status.is_empty() {
            ui.add_space(6.0);
            if let Some(e) = &pull.error {
                ui.colored_label(RED, format!("Download of {} failed: {e}", pull.model));
            } else if pull.active {
                let frac = if pull.total > 0 { pull.completed as f32 / pull.total as f32 } else { 0.0 };
                ui.label(format!("Downloading {}: {} ({} of {})", pull.model, pull.status, size(pull.completed), size(pull.total)));
                ui.add(egui::ProgressBar::new(frac).show_percentage());
            } else {
                ui.colored_label(GREEN, format!("{} downloaded.", pull.model));
            }
        }
        ui.add_space(12.0);
        ui.collapsing("Advanced", |ui| {
            ui.horizontal(|ui| {
                ui.label("Ollama address:");
                ui.text_edit_singleline(&mut self.ai.config.endpoint);
                if ui.button("Save & check").clicked() {
                    self.ai.config.save();
                    self.ai.refresh();
                }
            });
        });
    }

    // ------------------------------------------------------------------ details side panel
    fn details_ui(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Ui>) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(it) = self.selected.clone() {
                ui.heading(&it.name);
                ui.label(RichText::new(it.path.display().to_string()).small().color(MUTED));
                ui.add_space(4.0);
                egui::Grid::new("facts").num_columns(2).show(ui, |ui| {
                    ui.label("Size");
                    ui.strong(opt_size(it.size));
                    ui.end_row();
                    if it.is_dir {
                        ui.label("Files");
                        ui.label(it.files.map(util::num).unwrap_or("—".into()));
                        ui.end_row();
                    }
                    ui.label("Modified");
                    ui.label(util::date(it.modified));
                    ui.end_row();
                });
                if let Some(r) = it.protected {
                    ui.colored_label(AMBER, format!("Protected: {r}"));
                    if r.contains("Settings > Apps") && ui.button("Open Installed apps").clicked() {
                        win::open("ms-settings:appsfeatures");
                    }
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if it.is_dir && !it.link && ui.button("Open").clicked() {
                        acts.push(Ui::Go(it.path.clone()));
                    }
                    if ui.button("Show in Explorer").clicked() {
                        win::show_in_explorer(&it.path);
                    }
                    if it.protected.is_none() {
                        if ui.button("Move…").clicked() {
                            acts.push(Ui::Ask(Op::Move, it.path.clone(), it.size));
                        }
                        if ui.button(RichText::new("Recycle").color(RED)).clicked() {
                            acts.push(Ui::Ask(Op::Recycle, it.path.clone(), it.size));
                        }
                        if ui.button(RichText::new("Delete…").color(RED)).clicked() {
                            acts.push(Ui::Ask(Op::Delete, it.path.clone(), it.size));
                        }
                    }
                });
                ui.add_space(8.0);
                if ui.add_enabled(self.ai.ready() && !self.ai.busy.load(Ordering::Relaxed), egui::Button::new("Ask AI what this is")).clicked() {
                    acts.push(Ui::AskAi(it.clone()));
                }
            } else {
                ui.heading("Details");
                ui.label(RichText::new("Click a file or folder to see it here. Double-click a folder to open it; right-click for actions.").color(MUTED));
                ui.add_space(8.0);
                if self.tab == Tab::Explore
                    && ui.add_enabled(self.ai.ready() && !self.ai.busy.load(Ordering::Relaxed), egui::Button::new("Ask AI to review this folder")).clicked()
                {
                    acts.push(Ui::ReviewFolder);
                }
            }
            ui.separator();
            if !self.ai.ready() {
                ui.label(RichText::new("The AI helper isn't set up yet (optional).").color(MUTED));
                if ui.button("Set up AI helper").clicked() {
                    self.tab = Tab::Ai;
                }
            } else {
                let answer = self.ai.answer.lock().unwrap().clone();
                let busy = self.ai.busy.load(Ordering::Relaxed);
                if !self.ai.topic.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("AI ({}) on {}", self.ai.config.model, self.ai.topic)).small().color(MUTED));
                        if busy {
                            ui.spinner();
                            if ui.small_button("Stop").clicked() {
                                self.ai.stop();
                            }
                        }
                    });
                    if answer.is_empty() && busy {
                        ui.label(RichText::new("Thinking… the first answer can take a moment while the model loads.").color(MUTED));
                    }
                    ui.label(answer);
                    ui.add_space(4.0);
                    ui.label(RichText::new("AI can be wrong. Check before deleting anything.").small().color(MUTED));
                }
            }
        });
    }

    // ------------------------------------------------------------------ confirm dialog
    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.confirm else { return };
        let mut decision: Option<bool> = None;
        let size_text = opt_size(c.size);
        let path_text = c.path.display().to_string();
        egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(520.0);
            let (title, body, ok, danger) = match &c.op {
                Op::Recycle => ("Send to Recycle Bin?", format!("{size_text}. You can restore it from the Recycle Bin. The space is only freed once the bin is emptied."), "Recycle", false),
                Op::Delete => ("Delete permanently?", format!("{size_text} will be deleted right away and can't be restored. Make sure nothing you need is in it."), "Delete permanently", true),
                Op::Move => ("Move to another folder", format!("{size_text}. It moves into the folder below (created if needed). Apps and games may stop working if you move their folders; use their own move option instead."), "Move", false),
                Op::Clear => ("Clear this folder?", format!("Everything inside ({size_text}) is deleted permanently. These are temporary or cache files that apps recreate when needed. Files in use are skipped."), "Clear it", true),
                Op::EmptyBin(d) => ("Empty the Recycle Bin?", format!("Everything in the Recycle Bin on {d}: ({size_text}) is deleted permanently and can't be restored."), "Empty it", true),
            };
            ui.heading(title);
            ui.add_space(4.0);
            if !matches!(c.op, Op::EmptyBin(_)) {
                ui.label(RichText::new(&path_text).monospace().small());
            }
            ui.label(body);
            if let Op::Move = c.op {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut c.dest).desired_width(400.0));
                    if ui.button("Browse…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            c.dest = p.display().to_string();
                        }
                    }
                });
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let okb = egui::Button::new(RichText::new(ok).color(if danger { Color32::WHITE } else { Color32::BLACK }))
                        .fill(if danger { Color32::from_rgb(170, 50, 50) } else { PALETTE[0] });
                    if ui.add(okb).clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(false);
            }
        });
        if let Some(go) = decision {
            let c = self.confirm.take().unwrap();
            if go {
                if let Op::Move = c.op {
                    if c.dest.trim().is_empty() || protected_reason(&Path::new(c.dest.trim()).join("x")).is_some() {
                        self.toast("Choose a different destination folder.", false);
                        return;
                    }
                }
                self.start_op(c.op, c.path, c.dest.trim().to_string());
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_ops();
        self.refresh_listing();
        let mut acts = Vec::new();

        egui::Panel::top("drives").show(ui, |ui| {
            self.drives_ui(ui, &mut acts);
            ui.horizontal(|ui| {
                for (t, label) in [(Tab::Explore, "Explore folders"), (Tab::Largest, "Largest files"), (Tab::Types, "File types"), (Tab::Cleanup, "Quick cleanup"), (Tab::Ai, "AI helper")] {
                    if ui.selectable_label(self.tab == t, RichText::new(label).size(15.0)).clicked() {
                        self.tab = t;
                    }
                }
            });
            ui.add_space(4.0);
        });

        let toast_visible = self.toast.as_ref().is_some_and(|t| t.2.elapsed() < Duration::from_secs(if t.1 { 6 } else { 10 }));
        if self.busy.is_some() || toast_visible {
            egui::Panel::bottom("status").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(b) = &self.busy {
                        ui.spinner();
                        ui.label(b);
                    } else if let Some((text, ok, _)) = &self.toast {
                        ui.colored_label(if *ok { GREEN } else { RED }, text);
                    }
                });
            });
        }

        egui::Panel::right("details").default_size(360.0).min_size(280.0).show(ui, |ui| {
            self.details_ui(ui, &mut acts);
        });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Explore => self.explore_ui(ui, &mut acts),
            Tab::Largest => self.largest_ui(ui, &mut acts),
            Tab::Types => self.types_ui(ui),
            Tab::Cleanup => self.cleanup_ui(ui, &mut acts),
            Tab::Ai => {
                egui::ScrollArea::vertical().show(ui, |ui| self.ai_ui(ui));
            }
        });

        self.confirm_ui(&ctx);
        self.apply(acts);

        let active = self.scans.iter().any(|s| s.running())
            || self.busy.is_some()
            || self.ai.busy.load(Ordering::Relaxed)
            || self.ai.pull.lock().unwrap().active
            || matches!(*self.ai.models.lock().unwrap(), Models::Checking)
            || (self.tab == Tab::Cleanup && self.cleanup.lock().unwrap().is_none());
        ctx.request_repaint_after(if active { Duration::from_millis(250) } else { Duration::from_secs(3) });
    }
}

// ---------------------------------------------------------------------- helpers

fn bar(ui: &mut egui::Ui, frac: f32, color: Color32, height: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, height / 2.0, ui.visuals().extreme_bg_color);
    let mut fill = rect;
    fill.set_width(rect.width() * frac.clamp(0.0, 1.0));
    p.rect_filled(fill, height / 2.0, color);
}

/// Small painted file/folder/link marker (emoji need extra fonts).
fn icon(ui: &mut egui::Ui, it: &Item) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 12.0), Sense::hover());
    let p = ui.painter();
    if it.link {
        p.rect_stroke(rect.shrink(1.0), 2.0, Stroke::new(1.5, PALETTE[0]), egui::StrokeKind::Inside);
    } else if it.is_dir {
        let tab = Rect::from_min_size(rect.min, Vec2::new(6.0, 3.0));
        p.rect_filled(tab, 1.0, AMBER);
        p.rect_filled(Rect::from_min_max(rect.min + Vec2::new(0.0, 2.0), rect.max), 2.0, AMBER);
    } else {
        p.rect_stroke(Rect::from_center_size(rect.center(), Vec2::new(9.0, 12.0)), 1.0, Stroke::new(1.2, MUTED), egui::StrokeKind::Inside);
    }
}

fn card(ui: &mut egui::Ui, title: &str, bytes: u64, path: Option<&Path>, note: &str, buttons: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(15.0).strong());
            if bytes > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(size(bytes)).size(15.0).strong());
                });
            }
        });
        if let Some(p) = path {
            ui.label(RichText::new(p.display().to_string()).small().color(MUTED));
        }
        ui.label(note);
        ui.horizontal(buttons);
    });
    ui.add_space(6.0);
}

fn file_item(path: &Path, bytes: u64) -> Item {
    Item {
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        path: path.to_path_buf(),
        is_dir: false,
        size: Some(bytes),
        files: Some(1),
        modified: std::fs::symlink_metadata(path).ok().and_then(|m| m.modified().ok()),
        link: false,
        cloud: false,
        denied: false,
        protected: protected_reason(path),
    }
}

fn item_menu(ui: &mut egui::Ui, it: &Item, acts: &mut Vec<Ui>) {
    if it.is_dir && !it.link && ui.button("Open").clicked() {
        acts.push(Ui::Go(it.path.clone()));
        ui.close();
    }
    if ui.button("Show in Explorer").clicked() {
        win::show_in_explorer(&it.path);
        ui.close();
    }
    if it.protected.is_none() {
        ui.separator();
        if ui.button("Move…").clicked() {
            acts.push(Ui::Ask(Op::Move, it.path.clone(), it.size));
            ui.close();
        }
        if ui.button("Recycle").clicked() {
            acts.push(Ui::Ask(Op::Recycle, it.path.clone(), it.size));
            ui.close();
        }
        if ui.button("Delete permanently…").clicked() {
            acts.push(Ui::Ask(Op::Delete, it.path.clone(), it.size));
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Ask AI what this is").clicked() {
        acts.push(Ui::Select(it.clone()));
        acts.push(Ui::AskAi(it.clone()));
        ui.close();
    }
}

fn treemap(ui: &mut egui::Ui, items: &[Item], acts: &mut Vec<Ui>) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 230.0), Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
    let known: Vec<&Item> = items.iter().filter(|i| i.size.unwrap_or(0) > 0).collect();
    if known.is_empty() {
        painter.text(rect.center(), Align2::CENTER_CENTER, "Nothing measured here yet", FontId::proportional(14.0), MUTED);
        return;
    }
    let shown = known.len().min(60);
    let mut values: Vec<f32> = known[..shown].iter().map(|i| i.size.unwrap_or(0) as f32).collect();
    let rest: u64 = known[shown..].iter().map(|i| i.size.unwrap_or(0)).sum();
    if rest > 0 {
        values.push(rest as f32);
    }
    let tiles = squarify(&values, rect);
    let hover = resp.hover_pos();
    let mut hovered: Option<usize> = None;
    for (i, r) in tiles.iter().enumerate() {
        let r = r.shrink(1.0);
        let color = if i < shown { PALETTE[i % PALETTE.len()] } else { Color32::from_rgb(74, 80, 96) };
        let is_hover = hover.is_some_and(|p| r.contains(p));
        if is_hover {
            hovered = Some(i);
        }
        painter.rect_filled(r, 3.0, if is_hover { color.gamma_multiply(1.25) } else { color });
        if r.width() > 60.0 && r.height() > 32.0 {
            let name = if i < shown { known[i].name.clone() } else { format!("{} smaller items", known.len() - shown) };
            let max_chars = ((r.width() - 10.0) / 7.0) as usize;
            let name: String = if name.chars().count() > max_chars { name.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "…" } else { name };
            let dark = Color32::from_rgb(12, 14, 18);
            painter.text(r.min + Vec2::new(6.0, 4.0), Align2::LEFT_TOP, name, FontId::proportional(13.0), dark);
            painter.text(r.min + Vec2::new(6.0, 19.0), Align2::LEFT_TOP, size(values[i] as u64), FontId::proportional(11.5), dark);
        }
    }
    if let Some(i) = hovered {
        let label = if i < shown { format!("{} — {}", known[i].name, opt_size(known[i].size)) } else { format!("{} smaller items — {}", known.len() - shown, size(rest)) };
        let clicked = resp.clicked();
        resp.on_hover_text(label);
        if clicked && i < shown {
            let it = known[i];
            if it.is_dir && !it.link {
                acts.push(Ui::Go(it.path.clone()));
            } else {
                acts.push(Ui::Select(it.clone()));
            }
        }
    }
}

/// Squarified treemap layout: `values` must be sorted largest first.
fn squarify(values: &[f32], rect: Rect) -> Vec<Rect> {
    let total: f32 = values.iter().sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let scale = rect.area() / total;
    let areas: Vec<f32> = values.iter().map(|v| (v * scale).max(0.0001)).collect();
    let (mut x, mut y, mut w, mut h) = (rect.min.x, rect.min.y, rect.width(), rect.height());
    let mut out = Vec::with_capacity(areas.len());
    let mut i = 0;
    while i < areas.len() {
        let short = w.min(h).max(1.0);
        let worst = |row: &[f32]| {
            let s: f32 = row.iter().sum();
            let mx = row.iter().cloned().fold(0.0, f32::max);
            let mn = row.iter().cloned().fold(f32::MAX, f32::min);
            (short * short * mx / (s * s)).max(s * s / (short * short * mn))
        };
        let mut j = i + 1;
        while j < areas.len() && worst(&areas[i..=j]) <= worst(&areas[i..j]) {
            j += 1;
        }
        let row = &areas[i..j];
        let s: f32 = row.iter().sum();
        if w >= h {
            let cw = if h > 0.0 { s / h } else { 0.0 };
            let mut cy = y;
            for a in row {
                let rh = if cw > 0.0 { a / cw } else { 0.0 };
                out.push(Rect::from_min_size(Pos2::new(x, cy), Vec2::new(cw, rh)));
                cy += rh;
            }
            x += cw;
            w -= cw;
        } else {
            let ch = if w > 0.0 { s / w } else { 0.0 };
            let mut cx = x;
            for a in row {
                let rw = if ch > 0.0 { a / ch } else { 0.0 };
                out.push(Rect::from_min_size(Pos2::new(cx, y), Vec2::new(rw, ch)));
                cx += rw;
            }
            y += ch;
            h -= ch;
        }
        i = j;
    }
    out
}

/// What the AI gets to see: names, sizes and dates only, never file contents.
fn facts(item: &Item, children: &[Item], review: bool) -> String {
    let mut s = String::new();
    if review {
        s += "The user wants a quick review of this whole folder: say which items inside look like good candidates to clean up or move, and which to keep.\n";
    }
    s += &format!("Path: {}\nType: {}\nSize: {}\n", item.path.display(), if item.is_dir { "folder" } else { "file" }, opt_size(item.size));
    if item.is_dir {
        if let Some(f) = item.files {
            s += &format!("Files inside: {}\n", util::num(f));
        }
    }
    if item.modified.is_some() {
        s += &format!("Last modified: {}\n", util::date(item.modified));
    }
    if let Some(r) = item.protected {
        s += &format!("Note: the app marks this as protected ({r})\n");
    }
    if !children.is_empty() {
        s += "Largest items inside:\n";
        for c in children.iter().take(if review { 25 } else { 15 }) {
            s += &format!("- {}{} ({})\n", c.name, if c.is_dir { "\\" } else { "" }, opt_size(c.size));
        }
    }
    s
}
