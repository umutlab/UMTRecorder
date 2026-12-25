//! Where recordings go: folder, file name and free space.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{HSTRING, PCWSTR};

/// Recording stops below this so that the file can still be finished.
pub const MIN_FREE_BYTES: u64 = 300 * 1024 * 1024;

/// `Videos\UMTRecorder`.
pub fn default_folder() -> PathBuf {
    // SAFETY: the returned string is copied and then freed exactly once.
    let videos = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok().and_then(|p| {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.as_ptr() as _));
            s
        })
    };
    videos.map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("UMTRecorder")
}

/// `UMT_2026-12-25_15-40-12`
pub fn file_stem() -> String {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    format!(
        "UMT_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Creates a new empty `.mp4` in `folder`; an existing file is never touched.
pub fn reserve(folder: &Path, stem: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    for n in 1..1000 {
        let name = if n == 1 { format!("{stem}.mp4") } else { format!("{stem} ({n}).mp4") };
        let path = folder.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The largest file this drive can hold, with room left to finish the video.
/// `None` means no practical limit; FAT32 drives stop at 4 GB.
pub fn size_limit(folder: &Path) -> Option<u64> {
    let mut root = [0u16; 512];
    let mut system = [0u16; 32];
    let folder = HSTRING::from(folder.as_os_str());
    // SAFETY: the buffers outlive the calls; `root` is null-terminated on success.
    unsafe {
        GetVolumePathNameW(&folder, &mut root).ok()?;
        let root = PCWSTR(root.as_ptr());
        GetVolumeInformationW(root, None, None, None, None, Some(&mut system)).ok()?;
    }
    let name = String::from_utf16_lossy(&system);
    name.starts_with("FAT").then_some((4 << 30) - (100 << 20))
}

/// Free bytes for this user, or `None` when Windows cannot tell.
pub fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0u64;
    let folder = HSTRING::from(folder.as_os_str());
    // SAFETY: `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&folder, Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("umt-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn never_overwrites() {
        let dir = temp("reserve");
        let a = reserve(&dir, "x").unwrap();
        std::fs::write(&a, b"old recording").unwrap();
        let b = reserve(&dir, "x").unwrap();
        assert_ne!(a, b);
        assert_eq!(b.file_name().unwrap(), "x (2).mp4");
        assert_eq!(std::fs::read(&a).unwrap(), b"old recording");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unusable_folder_is_an_error() {
        let dir = temp("file");
        std::fs::write(&dir, b"").unwrap();
        assert!(reserve(&dir, "x").is_err());
        std::fs::remove_file(dir).unwrap();
    }

    #[test]
    fn free_space_and_names() {
        assert!(free_space(&std::env::temp_dir()).unwrap() > 0);
        assert_eq!(free_space(Path::new(r"Q:\does\not\exist")), None);
        assert_eq!(file_stem().len(), "UMT_2026-12-25_15-40-12".len());
        let _ = size_limit(&std::env::temp_dir());
        assert!(default_folder().is_absolute());
    }
}
