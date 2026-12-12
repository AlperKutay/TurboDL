//! The Instagram session TurboDL reads pages with (TS `main/instagram/session.ts`): the browser's cookies (from the
//! extension's cookie jars) or those of a sign-in in TurboDL. On disk only encrypted by the system; in memory only
//! when it can't encrypt.
//!
//! The file (`instagram-session.bin`) holds the Rust app's own format, whatever `Crypt` writes: it is **not** the
//! Electron app's Chromium os_crypt blob, and neither app can read the other's file.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use crate::model::BrowserCookie;

/// The system's secret store as the session needs it (Electron's `safeStorage` in the TS).
pub trait Crypt: Send + Sync {
    /// Whether there is a store at all. `false` means a memory-only session; a store that exists but fails (locked,
    /// unreadable) is `true` and shows up as errors from `encrypt`/`decrypt`, which the session reports.
    fn available(&self) -> bool;
    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>>;
    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>>;
    /// Destroys the key, so anything sealed before can never be read again (sign-out's backstop when a file
    /// can't be deleted). A later `encrypt` starts with a new key. Nothing to do for a store without a key; an error
    /// means the key may still exist.
    fn forget(&self) -> io::Result<()> {
        Ok(())
    }
}

fn is_instagram(domain: &str) -> bool {
    let host = domain.trim_start_matches('.').to_lowercase();
    host == "instagram.com" || host.ends_with(".instagram.com")
}

pub struct InstagramSession {
    file: PathBuf,
    crypt: Arc<dyn Crypt>,
    jar: Vec<BrowserCookie>,
}

impl InstagramSession {
    pub fn new(file: PathBuf, crypt: Arc<dyn Crypt>) -> Self {
        Self {
            file,
            crypt,
            jar: Vec::new(),
        }
    }

    /// Reads what was kept; no file (or no system store) is no session. A file that can't be read, decrypted or
    /// parsed is no session either, and the error says why: a key lost for good and a keyring that failed for a
    /// moment both end signed out, which the caller may log or show.
    pub fn load(&mut self) -> io::Result<()> {
        self.jar = Vec::new();
        if !self.file.exists() || !self.crypt.available() {
            return Ok(());
        }
        let sealed = fs::read(&self.file)?;
        let plain = self.crypt.decrypt(&sealed)?;
        let serde_json::Value::Array(rows) = serde_json::from_slice::<serde_json::Value>(&plain)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the kept session is not a list of cookies",
            ));
        };
        // like the TS: rows that are not cookies (no string name and domain) are dropped, not fatal
        self.jar = rows
            .into_iter()
            .filter_map(|row| serde_json::from_value(row).ok())
            .collect();
        Ok(())
    }

    pub fn cookies(&self) -> Vec<BrowserCookie> {
        self.jar.clone()
    }

    /// A `sessionid` that hasn't expired, at the real time.
    pub fn signed_in(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        self.signed_in_at(now)
    }

    /// A `sessionid` that hasn't expired at `now_unix_secs`.
    pub fn signed_in_at(&self, now_unix_secs: f64) -> bool {
        self.jar.iter().any(|c| {
            c.name == "sessionid"
                && !c.value.is_empty()
                && (c.expires == 0.0 || c.expires > now_unix_secs)
        })
    }

    /// Takes a jar's Instagram cookies when they hold a session; a jar without one leaves the kept session alone.
    /// The session is kept in memory even when writing it to disk fails (that error is returned).
    pub fn take(&mut self, jar: &[BrowserCookie]) -> io::Result<bool> {
        let Some(mine) = Self::session_in(jar) else {
            return Ok(false);
        };
        self.jar = mine;
        self.writer().save(&self.jar)?;
        Ok(true)
    }

    /// What [`take`](Self::take) keeps of a jar: its Instagram cookies, when they hold a session.
    pub fn session_in(jar: &[BrowserCookie]) -> Option<Vec<BrowserCookie>> {
        let mine: Vec<BrowserCookie> = jar
            .iter()
            .filter(|c| is_instagram(&c.domain))
            .cloned()
            .collect();
        mine.iter()
            .any(|c| c.name == "sessionid" && !c.value.is_empty())
            .then_some(mine)
    }

    /// What writes the session's file, usable without holding the session (the system's store may be slow): a
    /// caller that takes a jar in steps saves with it, then [`set_cookies`](Self::set_cookies).
    pub fn writer(&self) -> SessionWriter {
        SessionWriter {
            file: self.file.clone(),
            crypt: self.crypt.clone(),
        }
    }

    /// Replaces the cookies kept in memory (the file is [`SessionWriter`]'s).
    pub fn set_cookies(&mut self, jar: Vec<BrowserCookie>) {
        self.jar = jar;
    }

    /// Forgets the session: memory, the file (and a half-written one), and the key, so a file that could not be
    /// deleted is unreadable anyway. Only a file that is already gone is fine; any other failure is returned.
    pub fn clear(&mut self) -> io::Result<()> {
        self.start_clear().forget_key()
    }

    /// [`clear`](Self::clear) in two steps, so the key (in the system's store, maybe slow) is forgotten without
    /// holding the session: memory and the files now, the key with [`ClearKey::forget_key`], in the same order.
    pub fn start_clear(&mut self) -> ClearKey {
        self.jar = Vec::new();
        let file = remove_if_there(&self.file);
        let tmp = remove_if_there(&self.tmp_file());
        ClearKey {
            // the file's error comes first
            files: file.and(tmp),
            crypt: self.crypt.clone(),
        }
    }

    fn tmp_file(&self) -> PathBuf {
        tmp_of(&self.file)
    }
}

fn tmp_of(file: &std::path::Path) -> PathBuf {
    let mut name = file.to_path_buf().into_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Writes the session's file (see [`InstagramSession::writer`]).
pub struct SessionWriter {
    file: PathBuf,
    crypt: Arc<dyn Crypt>,
}

impl SessionWriter {
    /// Seals `jar` into the file; nothing without a system store (a memory-only session). When it can't be saved,
    /// the file kept before (an older session, another account's maybe) and a half-written one are removed: the
    /// next start must not read back a session other than the one in memory.
    pub fn save(&self, jar: &[BrowserCookie]) -> io::Result<()> {
        if !self.crypt.available() {
            return Ok(());
        }
        let tmp = tmp_of(&self.file);
        let Err(err) = self.seal(jar, &tmp) else {
            return Ok(());
        };
        let tmp_removed = remove_if_there(&tmp);
        match remove_if_there(&self.file).and(tmp_removed) {
            Ok(()) => Err(err),
            // said too: the older session stays on disk, to be read at the next start
            Err(stuck) => Err(io::Error::new(
                err.kind(),
                format!("{err}; the older session's file couldn't be removed: {stuck}"),
            )),
        }
    }

    fn seal(&self, jar: &[BrowserCookie], tmp: &std::path::Path) -> io::Result<()> {
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec(jar).map_err(io::Error::other)?;
        let sealed = self.crypt.encrypt(&json)?;
        fs::write(tmp, sealed).and_then(|()| fs::rename(tmp, &self.file))
    }
}

/// The rest of a sign-out's clear: the key.
#[must_use = "the key is forgotten only by `forget_key`"]
pub struct ClearKey {
    files: io::Result<()>,
    crypt: Arc<dyn Crypt>,
}

impl ClearKey {
    /// Destroys the key; the files' error, else the key's.
    pub fn forget_key(self) -> io::Result<()> {
        let key = self.crypt.forget();
        self.files.and(key)
    }
}

fn remove_if_there(path: &std::path::Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reversible and unreadable enough to show the file never holds the cookies as written.
    struct Xor(bool);
    impl Crypt for Xor {
        fn available(&self) -> bool {
            self.0
        }
        fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
            Ok(plain.iter().map(|b| b ^ 0x5a).collect())
        }
        fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
            self.encrypt(sealed)
        }
    }

    fn cookie(name: &str, value: &str, domain: &str, expires: f64) -> BrowserCookie {
        BrowserCookie {
            domain: domain.into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            expires,
            name: name.into(),
            value: value.into(),
            http_only: None,
            same_site: None,
        }
    }
    fn ig(name: &str, value: &str) -> BrowserCookie {
        cookie(name, value, ".instagram.com", 0.0)
    }
    fn session_cookie() -> BrowserCookie {
        ig("sessionid", "secret-session-value")
    }

    fn fixture(available: bool) -> (tempfile::TempDir, PathBuf, InstagramSession) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("instagram-session.bin");
        let session = InstagramSession::new(file.clone(), Arc::new(Xor(available)));
        (dir, file, session)
    }

    #[test]
    fn keeps_only_instagrams_cookies_from_a_jar() {
        let (_d, _f, mut s) = fixture(true);
        let jar = [
            session_cookie(),
            cookie("csrftoken", "c", "www.instagram.com", 0.0),
            cookie("SID", "g", ".google.com", 0.0),
            cookie("x", "y", "notinstagram.com", 0.0),
        ];
        assert!(s.take(&jar).unwrap());
        let names: Vec<String> = s.cookies().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["sessionid", "csrftoken"]);
        assert!(s.signed_in());
    }

    #[test]
    fn keeps_a_working_session_when_a_jar_comes_without_sessionid() {
        let (_d, _f, mut s) = fixture(true);
        s.take(&[session_cookie(), ig("csrftoken", "c")]).unwrap();
        assert!(!s.take(&[ig("csrftoken", "other"), ig("mid", "m")]).unwrap());
        assert!(!s.take(&[ig("sessionid", "")]).unwrap());
        let kept = s
            .cookies()
            .into_iter()
            .find(|c| c.name == "csrftoken")
            .unwrap();
        assert_eq!(kept.value, "c");
        assert!(s.signed_in());
    }

    #[test]
    fn keeps_the_cookies_encrypted_on_disk_and_reads_them_back() {
        let (_d, file, mut s) = fixture(true);
        s.take(&[session_cookie()]).unwrap();
        let on_disk = fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&on_disk).contains("secret-session-value"));
        let mut again = InstagramSession::new(file, Arc::new(Xor(true)));
        again.load().unwrap();
        assert!(again.signed_in());
        assert_eq!(again.cookies()[0].value, "secret-session-value");
    }

    #[test]
    fn keeps_them_in_memory_only_when_the_system_cant_encrypt() {
        let (_d, file, mut s) = fixture(false);
        assert!(s.take(&[session_cookie()]).unwrap());
        assert!(s.signed_in());
        assert!(!file.exists());
    }

    /// A keyring that refuses the new session: kept in memory, and the older sealed session (another account's,
    /// maybe) is gone from disk, so the next start doesn't read it back.
    #[test]
    fn a_save_that_fails_leaves_no_older_session_on_disk() {
        struct RefusesToSeal;
        impl Crypt for RefusesToSeal {
            fn available(&self) -> bool {
                true
            }
            fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
                Err(io::Error::other("the keyring is locked"))
            }
            fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
                Xor(true).decrypt(sealed)
            }
        }
        let (_d, file, mut s) = fixture(true);
        s.take(&[session_cookie()]).unwrap();
        let mut tmp = file.clone().into_os_string();
        tmp.push(".tmp");
        fs::write(&tmp, b"half").unwrap();
        let mut refused = InstagramSession::new(file.clone(), Arc::new(RefusesToSeal));
        refused.load().unwrap();
        let err = refused.take(&[ig("sessionid", "new")]).unwrap_err();
        assert_eq!(err.to_string(), "the keyring is locked");
        assert_eq!(refused.cookies()[0].value, "new");
        assert!(!file.exists());
        assert!(!PathBuf::from(tmp).exists());
    }

    /// A refused save whose older file can't be removed either says both: the app tells the user.
    #[test]
    fn a_refused_save_says_when_the_older_session_couldnt_be_removed_either() {
        struct RefusesToSeal;
        impl Crypt for RefusesToSeal {
            fn available(&self) -> bool {
                true
            }
            fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
                Err(io::Error::other("the keyring is locked"))
            }
            fn decrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
                Err(io::Error::other("unused"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        // a "file" no remove_file can take away
        let file = dir.path().join("instagram-session.bin");
        fs::create_dir_all(file.join("stuck")).unwrap();
        let mut s = InstagramSession::new(file.clone(), Arc::new(RefusesToSeal));
        let err = s.take(&[session_cookie()]).unwrap_err().to_string();
        assert!(
            err.starts_with(
                "the keyring is locked; the older session's file couldn't be removed: "
            ),
            "{err}"
        );
        assert!(s.signed_in());
    }

    /// The parts of `take` a caller can run apart: what a jar holds, the file written without the session, the
    /// memory replaced.
    #[test]
    fn takes_a_jar_in_steps_the_file_written_without_the_session() {
        let (_d, file, mut s) = fixture(true);
        assert_eq!(InstagramSession::session_in(&[ig("csrftoken", "c")]), None);
        let jar = InstagramSession::session_in(&[
            session_cookie(),
            cookie("SID", "g", ".google.com", 0.0),
        ])
        .unwrap();
        assert_eq!(jar, [session_cookie()]);
        let writer = s.writer();
        writer.save(&jar).unwrap();
        assert!(!s.signed_in());
        s.set_cookies(jar);
        assert!(s.signed_in());
        let mut again = InstagramSession::new(file, Arc::new(Xor(true)));
        again.load().unwrap();
        assert!(again.signed_in());
    }

    #[test]
    fn counts_an_expired_session_as_signed_out() {
        let (_d, _f, mut s) = fixture(true);
        s.take(&[cookie("sessionid", "v", ".instagram.com", 1_000_000.0)])
            .unwrap();
        assert!(!s.signed_in_at(2_000_000_000.0));
        assert!(s.signed_in_at(500_000.0));
    }

    #[test]
    fn reads_a_broken_file_as_signed_out() {
        let (_d, file, mut s) = fixture(true);
        fs::write(&file, b"not ours").unwrap();
        assert_eq!(s.load().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!s.signed_in());
        assert!(s.cookies().is_empty());
    }

    #[test]
    fn reads_a_file_that_does_not_decrypt_as_signed_out() {
        struct Refuses;
        impl Crypt for Refuses {
            fn available(&self) -> bool {
                true
            }
            fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
                Ok(plain.to_vec())
            }
            fn decrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
                Err(io::Error::other("the key is gone"))
            }
        }
        let (_d, file, mut s) = fixture(true);
        s.take(&[session_cookie()]).unwrap();
        let mut lost = InstagramSession::new(file, Arc::new(Refuses));
        // signed out, and why: a key that is gone for good and a keyring that failed for a moment read alike
        assert_eq!(lost.load().unwrap_err().to_string(), "the key is gone");
        assert!(!lost.signed_in());
    }

    #[test]
    fn drops_rows_that_are_not_cookies_when_loading() {
        let (_d, file, mut s) = fixture(true);
        let rows = serde_json::json!([
            {"name": 5, "domain": ".instagram.com"},
            {"domain": ".instagram.com"},
            "junk",
            serde_json::to_value(session_cookie()).unwrap()
        ]);
        fs::write(
            &file,
            Xor(true).encrypt(rows.to_string().as_bytes()).unwrap(),
        )
        .unwrap();
        s.load().unwrap();
        assert_eq!(s.cookies().len(), 1);
        assert!(s.signed_in());
    }

    #[test]
    fn load_without_encryption_reads_nothing() {
        let (_d, file, mut s) = fixture(true);
        s.take(&[session_cookie()]).unwrap();
        let mut off = InstagramSession::new(file, Arc::new(Xor(false)));
        off.load().unwrap();
        assert!(!off.signed_in());
    }

    #[test]
    fn forgets_everything_on_clear() {
        let (_d, file, mut s) = fixture(true);
        s.take(&[session_cookie()]).unwrap();
        assert!(file.exists());
        s.clear().unwrap();
        assert!(!s.signed_in());
        assert!(!file.exists());
    }

    fn tmp_of(file: &std::path::Path) -> PathBuf {
        PathBuf::from(format!("{}.tmp", file.display()))
    }

    /// Counts `forget` calls.
    struct Counting(std::sync::atomic::AtomicUsize);
    impl Counting {
        fn forgotten(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl Crypt for Counting {
        fn available(&self) -> bool {
            true
        }
        fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
            Ok(plain.to_vec())
        }
        fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
            Ok(sealed.to_vec())
        }
        fn forget(&self) -> io::Result<()> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn clear_without_a_file_is_fine_and_removes_a_leftover_tmp_file() {
        let (_d, file, mut s) = fixture(true);
        fs::write(tmp_of(&file), b"sealed leftovers").unwrap();
        s.clear().unwrap();
        assert!(!tmp_of(&file).exists());
        s.clear().unwrap();
    }

    #[test]
    fn clear_forgets_the_key() {
        let (_d, file, _s) = fixture(true);
        let crypt = Arc::new(Counting(0.into()));
        let mut s = InstagramSession::new(file, crypt.clone());
        s.take(&[session_cookie()]).unwrap();
        s.clear().unwrap();
        assert_eq!(crypt.forgotten(), 1);
    }

    #[test]
    fn clear_reports_a_file_it_cannot_delete_but_still_forgets_the_key() {
        let dir = tempfile::tempdir().unwrap();
        // a non-empty directory where the file should be: removing it as a file fails
        let stuck = dir.path().join("instagram-session.bin");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("x"), b"x").unwrap();
        let crypt = Arc::new(Counting(0.into()));
        let mut s = InstagramSession::new(stuck, crypt.clone());
        s.jar = vec![session_cookie()];
        assert!(s.clear().is_err());
        assert!(!s.signed_in());
        assert_eq!(crypt.forgotten(), 1);
    }

    #[test]
    fn a_failed_write_keeps_the_session_in_memory_and_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        // the "file" is a non-empty directory: the rename fails
        let blocked = dir.path().join("blocked.bin");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("x"), b"x").unwrap();
        let mut s = InstagramSession::new(blocked.clone(), Arc::new(Xor(true)));
        assert!(s.take(&[session_cookie()]).is_err());
        assert!(s.signed_in());
        // the sealed temp file is not left behind
        assert!(!tmp_of(&blocked).exists());
    }

    #[test]
    fn sign_out_after_a_failed_write_leaves_neither_file() {
        let dir = tempfile::tempdir().unwrap();
        // a non-empty directory where the file goes: the rename fails
        let file = dir.path().join("instagram-session.bin");
        fs::create_dir(&file).unwrap();
        fs::write(file.join("x"), b"x").unwrap();
        let mut s = InstagramSession::new(file.clone(), Arc::new(Xor(true)));
        assert!(s.take(&[session_cookie()]).is_err());
        assert!(!tmp_of(&file).exists());
        // a crash between write and rename would have left a sealed temp file; sign-out must take it too
        fs::write(tmp_of(&file), b"sealed").unwrap();
        fs::remove_dir_all(&file).unwrap();
        s.clear().unwrap();
        assert!(!file.exists());
        assert!(!tmp_of(&file).exists());
    }

    #[test]
    fn clear_reports_a_key_that_could_not_be_destroyed() {
        let (_d, file, _s) = fixture(true);
        let mut s = InstagramSession::new(file.clone(), Arc::new(StuckKey));
        s.take(&[session_cookie()]).unwrap();
        let err = s.clear().unwrap_err();
        assert_eq!(err.to_string(), "key delete failed");
        // the file is gone anyway
        assert!(!file.exists());
        assert!(!s.signed_in());
    }

    #[test]
    fn clear_reports_the_file_error_before_the_key_error() {
        let dir = tempfile::tempdir().unwrap();
        // both deletes fail: the file cannot be removed, and neither can the key
        let stuck = dir.path().join("instagram-session.bin");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("x"), b"x").unwrap();
        let mut s = InstagramSession::new(stuck, Arc::new(StuckKey));
        let err = s.clear().unwrap_err();
        assert_ne!(err.to_string(), "key delete failed");
    }

    /// A store that is there but fails: it can't encrypt and can't destroy its key.
    struct StuckKey;
    impl Crypt for StuckKey {
        fn available(&self) -> bool {
            true
        }
        fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
            Ok(plain.to_vec())
        }
        fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
            Ok(sealed.to_vec())
        }
        fn forget(&self) -> io::Result<()> {
            Err(io::Error::other("key delete failed"))
        }
    }

    #[test]
    fn a_store_that_is_there_but_fails_to_encrypt_is_reported_not_skipped() {
        struct Failing;
        impl Crypt for Failing {
            fn available(&self) -> bool {
                true
            }
            fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
                Err(io::Error::other("keyring read failed"))
            }
            fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
                Ok(sealed.to_vec())
            }
        }
        let (_d, file, _s) = fixture(true);
        let mut s = InstagramSession::new(file.clone(), Arc::new(Failing));
        let err = s.take(&[session_cookie()]).unwrap_err();
        assert_eq!(err.to_string(), "keyring read failed");
        assert!(s.signed_in());
        assert!(!file.exists());
    }

    #[test]
    fn debug_output_hides_cookie_values() {
        let shown = format!("{:?}", session_cookie());
        assert!(!shown.contains("secret-session-value"));
        assert!(shown.contains("sessionid"));
    }
}
