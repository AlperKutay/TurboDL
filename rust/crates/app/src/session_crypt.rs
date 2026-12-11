//! The OS secret store as the Instagram session's `Crypt` (TS `systemCrypt` over Electron's `safeStorage`).
//!
//! A random 256-bit key lives in the OS keyring (Windows Credential Manager, macOS Keychain, Linux Secret Service);
//! the session file is sealed with AES-256-GCM under it, a fresh random nonce per write: `nonce (12) || ciphertext+tag`.
//! No keyring (or it can't be read) means `available() == false`: the session is then memory-only.

use std::io;
use std::sync::Mutex;

use aes_gcm::aead::{Aead, Generate, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use turbodl_core::instagram::session::Crypt;

/// Keyring service name of the Rust preview.
pub const KEYRING_SERVICE: &str = "TurboDL (Rust preview)";
/// Keyring account of the session key.
pub const SESSION_KEY_ACCOUNT: &str = "instagram-session-key";

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

fn seal(key: &[u8; KEY_LEN], plain: &[u8]) -> io::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(io::Error::other)?;
    let nonce = Nonce::try_generate().map_err(io::Error::other)?;
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(&nonce, plain)
            .map_err(|_| io::Error::other("encryption failed"))?,
    );
    Ok(out)
}

fn open(key: &[u8; KEY_LEN], sealed: &[u8]) -> io::Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sealed data too short",
        ));
    }
    let (nonce, body) = sealed.split_at(NONCE_LEN);
    let nonce = Nonce::try_from(nonce)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad nonce"))?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(io::Error::other)?;
    cipher
        .decrypt(&nonce, body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "wrong key or damaged data"))
}

/// AES-256-GCM under a key kept in the OS keyring. The key is created on first use and cached afterwards.
pub struct KeyringCrypt {
    service: String,
    account: String,
    key: Mutex<Option<[u8; KEY_LEN]>>,
}

impl KeyringCrypt {
    pub fn new() -> Self {
        Self::with_entry(KEYRING_SERVICE, SESSION_KEY_ACCOUNT)
    }

    pub fn with_entry(service: &str, account: &str) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
            key: Mutex::new(None),
        }
    }

    /// The key, read from the keyring or created there; `None` when the keyring can't be used.
    fn key(&self) -> Option<[u8; KEY_LEN]> {
        let mut cached = self.key.lock().unwrap_or_else(|e| e.into_inner());
        if cached.is_none() {
            *cached = self.read_or_create();
        }
        *cached
    }

    fn read_or_create(&self) -> Option<[u8; KEY_LEN]> {
        let entry = keyring::Entry::new(&self.service, &self.account).ok()?;
        match entry.get_secret() {
            Ok(secret) => {
                if let Ok(key) = <[u8; KEY_LEN]>::try_from(secret.as_slice()) {
                    return Some(key);
                }
                // an entry that is not a key (damaged): replace it, the session sealed under it is unreadable anyway
            }
            Err(keyring::Error::NoEntry) => {}
            // locked, denied or no service: don't touch it, there is no key to use
            Err(_) => return None,
        }
        let mut key = [0u8; KEY_LEN];
        getrandom::fill(&mut key).ok()?;
        entry.set_secret(&key).ok()?;
        Some(key)
    }

    /// Removes the key from the keyring and from memory; a missing entry is fine. Sign-out does this (through
    /// `Crypt::forget`) so a session file that could not be deleted can never be read again; the next sign-in makes a
    /// new key.
    pub fn forget_key(&self) {
        *self.key.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Ok(entry) = keyring::Entry::new(&self.service, &self.account) {
            let _ = entry.delete_credential();
        }
    }
}

impl Default for KeyringCrypt {
    fn default() -> Self {
        Self::new()
    }
}

impl Crypt for KeyringCrypt {
    fn available(&self) -> bool {
        self.key().is_some()
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        let key = self
            .key()
            .ok_or_else(|| io::Error::other("the system keyring is not available"))?;
        seal(&key, plain)
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let key = self
            .key()
            .ok_or_else(|| io::Error::other("the system keyring is not available"))?;
        open(&key, sealed)
    }

    fn forget(&self) {
        self.forget_key();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_with_a_fresh_nonce_each_time() {
        let key = [7u8; KEY_LEN];
        let a = seal(&key, b"cookies").unwrap();
        let b = seal(&key, b"cookies").unwrap();
        assert_ne!(a, b);
        assert!(!a.windows(7).any(|w| w == b"cookies"));
        assert_eq!(open(&key, &a).unwrap(), b"cookies");
        assert_eq!(open(&key, &b).unwrap(), b"cookies");
    }

    #[test]
    fn refuses_a_wrong_key_damaged_or_short_data() {
        let key = [7u8; KEY_LEN];
        let sealed = seal(&key, b"cookies").unwrap();
        assert!(open(&[8u8; KEY_LEN], &sealed).is_err());
        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(open(&key, &damaged).is_err());
        assert!(open(&key, &sealed[..5]).is_err());
        assert!(open(&key, b"").is_err());
        assert!(open(&key, b"not ours, but long enough to have a nonce").is_err());
    }

    #[cfg(windows)]
    mod real_keyring {
        use super::*;
        use std::sync::Arc;
        use turbodl_core::instagram::session::InstagramSession;
        use turbodl_core::model::BrowserCookie;

        /// Deletes the throwaway entry even when the test fails.
        struct Cleanup(KeyringCrypt);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.forget_key();
            }
        }

        fn test_crypt() -> Cleanup {
            let account = format!("{SESSION_KEY_ACCOUNT}-test-{}", uuid::Uuid::new_v4());
            assert_ne!(account, SESSION_KEY_ACCOUNT);
            Cleanup(KeyringCrypt::with_entry(KEYRING_SERVICE, &account))
        }

        #[test]
        fn a_real_credential_manager_entry_keeps_a_session_across_instances() {
            let first = test_crypt();
            assert!(
                first.0.available(),
                "Windows Credential Manager should be usable"
            );
            let sealed = first.0.encrypt(b"cookies").unwrap();
            // a second instance on the same entry reads the same key from the store
            let second = Cleanup(KeyringCrypt::with_entry(KEYRING_SERVICE, &first.0.account));
            assert_eq!(second.0.decrypt(&sealed).unwrap(), b"cookies");
            // second's drop deletes the entry; first's drop then finds nothing, which is fine
        }

        #[test]
        fn a_lost_key_reads_the_stored_session_as_signed_out() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("instagram-session.bin");
            let crypt = test_crypt();
            let account = crypt.0.account.clone();
            let cookie = BrowserCookie {
                domain: ".instagram.com".into(),
                host_only: false,
                path: "/".into(),
                secure: true,
                expires: 0.0,
                name: "sessionid".into(),
                value: "v".into(),
                http_only: None,
                same_site: None,
            };
            let mut s = InstagramSession::new(
                file.clone(),
                Arc::new(KeyringCrypt::with_entry(KEYRING_SERVICE, &account)),
            );
            assert!(s.take(&[cookie]).unwrap());
            assert!(file.exists());
            // control: with the key in place a new instance reads the session
            let mut control = InstagramSession::new(
                file.clone(),
                Arc::new(KeyringCrypt::with_entry(KEYRING_SERVICE, &account)),
            );
            control.load();
            assert!(control.signed_in());
            // the key goes missing: a new one is made, the old file no longer opens
            crypt.0.forget_key();
            let mut again = InstagramSession::new(
                file,
                Arc::new(KeyringCrypt::with_entry(KEYRING_SERVICE, &account)),
            );
            again.load();
            assert!(!again.signed_in());
            // `crypt`'s guard removes the entry `again` recreated
        }

        #[test]
        fn sign_out_removes_the_key_from_the_credential_manager() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("instagram-session.bin");
            let crypt = test_crypt();
            let account = crypt.0.account.clone();
            let mut s = InstagramSession::new(
                file,
                Arc::new(KeyringCrypt::with_entry(KEYRING_SERVICE, &account)),
            );
            s.take(&[BrowserCookie {
                domain: ".instagram.com".into(),
                host_only: false,
                path: "/".into(),
                secure: true,
                expires: 0.0,
                name: "sessionid".into(),
                value: "v".into(),
                http_only: None,
                same_site: None,
            }])
            .unwrap();
            s.clear().unwrap();
            let entry = keyring::Entry::new(KEYRING_SERVICE, &account).unwrap();
            assert!(matches!(entry.get_secret(), Err(keyring::Error::NoEntry)));
        }
    }
}
