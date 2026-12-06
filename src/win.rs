//! Thin wrappers over the Windows APIs the app needs.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::UI::Shell::{
    SHEmptyRecycleBinW, SHFileOperationW, SHQueryRecycleBinW, SHFILEOPSTRUCTW, SHQUERYRBINFO,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DRIVE_FIXED: u32 = 3;
const FO_MOVE: u32 = 1;
const FO_DELETE: u32 = 3;
const FOF_SILENT: u16 = 0x4;
const FOF_NOCONFIRMATION: u16 = 0x10;
const FOF_ALLOWUNDO: u16 = 0x40;
const FOF_NOCONFIRMMKDIR: u16 = 0x200;
const FOF_WANTNUKEWARNING: u16 = 0x4000;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

/// Shell APIs take lists of paths ending in a double NUL.
fn wide_list(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0, 0]).collect()
}

#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub letter: char,
    pub total: u64,
    pub free: u64,
    pub recycle: u64,
    pub recycle_items: u64,
}

pub fn fixed_drives() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|c| unsafe { GetDriveTypeW(wide(&format!("{c}:\\")).as_ptr()) } == DRIVE_FIXED)
        .collect()
}

pub fn drive_info(letter: char) -> DriveInfo {
    let root = wide(&format!("{letter}:\\"));
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) };
    let (recycle, recycle_items) = recycle_bin_info(letter);
    DriveInfo { letter, total, free, recycle, recycle_items }
}

pub fn recycle_bin_info(letter: char) -> (u64, u64) {
    let root = wide(&format!("{letter}:\\"));
    let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
    if unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) } != 0 {
        return (0, 0);
    }
    (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64)
}

/// Permanently removes everything in the drive's Recycle Bin.
pub fn empty_recycle_bin(letter: char) -> Result<(), String> {
    let root = wide(&format!("{letter}:\\"));
    // no confirmation, no progress UI, no sound
    let hr = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), root.as_ptr(), 0x7) };
    if hr == 0 || hr == 0x8000_FFFFu32 as i32 { Ok(()) } else { Err(format!("Windows error {hr:#x}")) }
}

fn shell_op(func: u32, from: &Path, to: Option<&Path>, flags: u16) -> Result<(), String> {
    let from_w = wide_list(&from.to_string_lossy());
    let to_w = to.map(|t| wide_list(&t.to_string_lossy()));
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = func;
    op.pFrom = from_w.as_ptr();
    op.pTo = to_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    op.fFlags = flags;
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!("Windows returned error code {rc:#x}"));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err("The operation was cancelled".into());
    }
    Ok(())
}

/// Sends to the Recycle Bin. Windows asks first if something is too big to fit in the bin.
pub fn recycle(path: &Path) -> Result<(), String> {
    shell_op(FO_DELETE, path, None, FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT)
}

/// Moves into `dest_dir`, with Windows' own progress window for big moves.
pub fn move_to(path: &Path, dest_dir: &Path) -> Result<(), String> {
    shell_op(FO_MOVE, path, Some(dest_dir), FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR)
}

pub fn show_in_explorer(path: &Path) {
    let _ = Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

/// Opens a folder, a URL or an ms-settings: page with the default handler.
pub fn open(target: &str) {
    let _ = Command::new("explorer").arg(target).spawn();
}

pub fn open_disk_cleanup() {
    let _ = Command::new("cleanmgr").spawn();
}

pub fn total_ram_gb() -> f64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return 0.0;
    }
    m.ullTotalPhys as f64 / (1u64 << 30) as f64
}
