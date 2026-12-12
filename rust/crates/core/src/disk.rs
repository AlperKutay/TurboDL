//! Free space on a drive (TS `statfs` in `backups.ts`).

use std::path::Path;

/// Bytes free for this user on the drive of `dir`, or of its nearest folder that exists (a relative path ends at
/// the working folder, as Node's `path.dirname` does); `None` when the system can't say.
pub fn free_space(dir: &Path) -> Option<u64> {
    available(nearest(dir, Path::exists))
}

/// `dir`, or its nearest folder that `exists` says is there; a relative path ends at the working folder, which is
/// asked about even when it is gone (its drive removed, the folder deleted): the system then can't say.
fn nearest(dir: &Path, exists: impl Fn(&Path) -> bool) -> &Path {
    let mut at = dir;
    while !exists(at) {
        // `.`'s parent is `""`, which is `.` again: the end of a relative path's walk
        if at == Path::new(".") {
            break;
        }
        match at.parent() {
            Some(parent) if parent.as_os_str().is_empty() => at = Path::new("."),
            Some(parent) => at = parent,
            None => break,
        }
    }
    at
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_folder_is_found_without_a_working_folder_too() {
        let there = |p: &Path| p == Path::new("a") || p == Path::new("/x");
        assert_eq!(nearest(Path::new("a/b/c"), there), Path::new("a"));
        assert_eq!(nearest(Path::new("/x/y"), there), Path::new("/x"));
        assert_eq!(nearest(Path::new("b/c"), there), Path::new("."));
        // the working folder itself gone: the walk ends there rather than going round
        assert_eq!(nearest(Path::new("b/c"), |_| false), Path::new("."));
        assert_eq!(nearest(Path::new("."), |_| false), Path::new("."));
    }
}
