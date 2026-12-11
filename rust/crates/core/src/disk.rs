//! Free space on a drive (TS `statfs` in `backups.ts`).

use std::path::Path;

/// Bytes free for this user on the drive of `dir`, or of its nearest folder that exists (a relative path ends at
/// the working folder, as Node's `path.dirname` does); `None` when the system can't say.
pub fn free_space(dir: &Path) -> Option<u64> {
    let mut at = dir;
    while !at.exists() {
        match at.parent() {
            Some(parent) if parent.as_os_str().is_empty() => at = Path::new("."),
            Some(parent) => at = parent,
            None => break,
        }
    }
    available(at)
}

#[cfg(windows)]
fn available(at: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = at.as_os_str().encode_wide().chain([0]).collect();
    let mut free: u64 = 0;
    // SAFETY: `wide` is a NUL-terminated path; the other out-pointers may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(unix)]
fn available(at: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(at.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `stats` is a valid out-pointer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
fn available(_at: &Path) -> Option<u64> {
    None
}
