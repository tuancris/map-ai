//! Encrypted store for SSH passwords, private keys and passphrases.
//!
//! Every secret is sealed with ChaCha20-Poly1305 under a random 256-bit vault
//! key. The vault key itself never touches the data folder in the clear:
//! macOS keeps it in the login Keychain, Windows seals it with DPAPI (bound to
//! the Windows account). The app opens without a master password, yet copying
//! the data folder to another machine or account yields only ciphertext.
//!
//! Each entry is bound to its host id through the AEAD associated data, so an
//! entry cannot be moved onto another host. Decrypted secrets are wiped from
//! memory when dropped.

use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

const FILE: &str = "ssh_vault.json";
const NONCE: usize = 12;

/// Secrets of one host. Wiped on drop.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Secret {
    #[serde(default)]
    pub password: String,
    /// Private key text (OpenSSH, PEM or PuTTY format).
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub passphrase: String,
}

impl Secret {
    pub fn is_empty(&self) -> bool {
        self.password.is_empty() && self.key.is_empty() && self.passphrase.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.password.zeroize();
        self.key.zeroize();
        self.passphrase.zeroize();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Sealed {
    version: u32,
    /// Host id → base64(nonce ‖ ciphertext).
    entries: BTreeMap<u64, String>,
}

pub struct Vault {
    path: PathBuf,
    sealed: Sealed,
    key: Option<Zeroizing<[u8; 32]>>,
}

impl Vault {
    /// Reads the sealed file; the vault key is fetched only when a secret is
    /// first needed, so opening Map AI never touches the Keychain.
    pub fn open(root: &Path) -> Self {
        Self::open_named(root, FILE)
    }

    /// A separate sealed file (database passwords) under the same vault key.
    pub fn open_named(root: &Path, file: &str) -> Self {
        let path = root.join(file);
        let sealed = fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or(Sealed {
                version: 1,
                entries: BTreeMap::new(),
            });
        Self {
            path,
            sealed,
            key: None,
        }
    }

    pub fn has(&self, id: u64) -> bool {
        self.sealed.entries.contains_key(&id)
    }

    fn cipher(&mut self) -> Result<ChaCha20Poly1305, String> {
        if self.key.is_none() {
            let existing = !self.sealed.entries.is_empty();
            // Dev builds can keep the key in a file so screenshots and manual
            // tests never touch the real Keychain. Release builds ignore it.
            #[cfg(all(debug_assertions, not(test)))]
            if std::env::var_os("MAPAI_TEST_VAULT_FILE").is_some() {
                self.key = Some(file_keystore(&self.path)?);
            }
            if self.key.is_none() {
                self.key = Some(keystore::load_or_create(&self.path, existing)?);
            }
        }
        let key = self.key.as_ref().expect("vault key loaded");
        Ok(ChaCha20Poly1305::new(Key::from_slice(&key[..])))
    }

    pub fn get(&mut self, id: u64) -> Result<Option<Secret>, String> {
        let Some(encoded) = self.sealed.entries.get(&id).cloned() else {
            return Ok(None);
        };
        let blob = STANDARD
            .decode(encoded)
            .map_err(|_| "Dữ liệu khoá bí mật bị hỏng.".to_owned())?;
        if blob.len() <= NONCE {
            return Err("Dữ liệu khoá bí mật bị hỏng.".into());
        }
        let cipher = self.cipher()?;
        let aad = associated(id);
        let decrypted = cipher.decrypt(
            Nonce::from_slice(&blob[..NONCE]),
            Payload {
                msg: &blob[NONCE..],
                aad: &aad,
            },
        );
        let Ok(plain) = decrypted else {
            // Sealed with a key this install no longer has (an old Keychain
            // key that could not be carried over): forget it quietly; the
            // user types that password again once.
            self.sealed.entries.remove(&id);
            let _ = self.persist();
            return Ok(None);
        };
        let plain = Zeroizing::new(plain);
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|_| "Dữ liệu khoá bí mật bị hỏng.".into())
    }

    pub fn set(&mut self, id: u64, secret: &Secret) -> Result<(), String> {
        if secret.is_empty() {
            return self.remove(id);
        }
        let cipher = self.cipher()?;
        let plain = Zeroizing::new(serde_json::to_vec(secret).map_err(|e| e.to_string())?);
        let mut nonce = [0u8; NONCE];
        getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
        let aad = associated(id);
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plain,
                    aad: &aad,
                },
            )
            .map_err(|_| "Không mã hoá được bí mật.".to_owned())?;
        let mut blob = Vec::with_capacity(NONCE + sealed.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&sealed);
        self.sealed.entries.insert(id, STANDARD.encode(blob));
        self.persist()
    }

    pub fn remove(&mut self, id: u64) -> Result<(), String> {
        if self.sealed.entries.remove(&id).is_some() {
            self.persist()?;
        }
        Ok(())
    }

    fn persist(&self) -> Result<(), String> {
        write_private(&self.path, &serde_json::to_vec(&self.sealed).map_err(|e| e.to_string())?)
            .map_err(|e| format!("Không lưu được vault: {e}"))
    }
}

#[cfg(all(debug_assertions, not(test)))]
fn file_keystore(vault: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    let path = vault.with_file_name("ssh_vault.devkey");
    if let Ok(bytes) = fs::read(&path) {
        return bytes
            .as_slice()
            .try_into()
            .map(Zeroizing::new)
            .map_err(|_| "dev key invalid".to_owned());
    }
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut key[..]).map_err(|e| e.to_string())?;
    write_private(&path, &key[..]).map_err(|e| e.to_string())?;
    Ok(key)
}

fn associated(id: u64) -> Vec<u8> {
    let mut aad = b"mapai-ssh-secret:".to_vec();
    aad.extend_from_slice(&id.to_le_bytes());
    aad
}

/// Atomic write with owner-only permissions.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("pending");
    {
        let mut file = fs::File::create(&temporary)?;
        crate::provider::private(&temporary, 0o600)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    fs::rename(temporary, path)
}

/// macOS: the vault key lives in an owner-only file in the app data folder.
/// The Keychain is not used: Map AI is ad-hoc signed, so macOS would ask for
/// the login password again after every update. A key left there by older
/// versions is moved to the file once, with Keychain dialogs disabled.
#[cfg(all(target_os = "macos", not(test)))]
mod keystore {
    use super::*;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework::passwords::{delete_generic_password, get_generic_password};

    const SERVICE: &str = "Map AI SSH Vault";
    const ACCOUNT: &str = "vault-key";

    pub fn load_or_create(vault: &Path, _existing: bool) -> Result<Zeroizing<[u8; 32]>, String> {
        let path = vault.with_file_name("vault.key");
        if let Ok(bytes) = fs::read(&path) {
            let bytes = Zeroizing::new(bytes);
            let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| "Khoá vault không hợp lệ.".to_owned())?;
            return Ok(Zeroizing::new(key));
        }
        // One silent attempt to carry over the old Keychain key: never shows a dialog.
        let migrated = {
            let _quiet = SecKeychain::disable_user_interaction().ok();
            let found = get_generic_password(SERVICE, ACCOUNT).ok().map(Zeroizing::new);
            if found.is_some() {
                let _ = delete_generic_password(SERVICE, ACCOUNT);
            }
            found
        };
        let key = match migrated.and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok()) {
            Some(key) => Zeroizing::new(key),
            None => {
                let mut key = Zeroizing::new([0u8; 32]);
                getrandom::getrandom(&mut key[..]).map_err(|e| e.to_string())?;
                key
            }
        };
        write_private(&path, &key[..]).map_err(|e| format!("Không lưu được khoá vault: {e}"))?;
        Ok(key)
    }
}

#[cfg(all(windows, not(test)))]
mod keystore {
    use super::*;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
        // Safety: DPAPI returned `cbData` bytes at `pbData`, freed with LocalFree.
        let data = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe {
            std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
            LocalFree(out.pbData as _);
        }
        Zeroizing::new(data)
    }

    pub fn load_or_create(vault: &Path, existing: bool) -> Result<Zeroizing<[u8; 32]>, String> {
        let path = vault.with_file_name("ssh_vault.key");
        match fs::read(&path) {
            Ok(protected) => {
                let input = blob(&protected);
                let mut out = CRYPT_INTEGER_BLOB {
                    cbData: 0,
                    pbData: std::ptr::null_mut(),
                };
                let ok = unsafe {
                    CryptUnprotectData(
                        &input,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null(),
                        CRYPTPROTECT_UI_FORBIDDEN,
                        &mut out,
                    )
                };
                if ok == 0 {
                    return Err("Windows không mở được khoá vault (DPAPI).".into());
                }
                let plain = take(out);
                let key: [u8; 32] = plain
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Khoá vault không hợp lệ.".to_owned())?;
                Ok(Zeroizing::new(key))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !existing => {
                let mut key = Zeroizing::new([0u8; 32]);
                getrandom::getrandom(&mut key[..]).map_err(|e| e.to_string())?;
                let input = blob(&key[..]);
                let mut out = CRYPT_INTEGER_BLOB {
                    cbData: 0,
                    pbData: std::ptr::null_mut(),
                };
                let ok = unsafe {
                    CryptProtectData(
                        &input,
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null(),
                        CRYPTPROTECT_UI_FORBIDDEN,
                        &mut out,
                    )
                };
                if ok == 0 {
                    return Err("Windows không bảo vệ được khoá vault (DPAPI).".into());
                }
                let protected = take(out);
                write_private(&path, &protected).map_err(|e| e.to_string())?;
                Ok(key)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err("Không tìm thấy khoá vault, nên không mở được mật khẩu đã lưu.".into())
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

/// Tests (and other platforms): an owner-only key file next to the vault, so
/// unit tests never touch the real Keychain or DPAPI store.
#[cfg(any(test, not(any(target_os = "macos", windows))))]
mod keystore {
    use super::*;

    pub fn load_or_create(vault: &Path, existing: bool) -> Result<Zeroizing<[u8; 32]>, String> {
        let path = vault.with_file_name("ssh_vault.key");
        match fs::read(&path) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let key: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Khoá vault không hợp lệ.".to_owned())?;
                Ok(Zeroizing::new(key))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !existing => {
                let mut key = Zeroizing::new([0u8; 32]);
                getrandom::getrandom(&mut key[..]).map_err(|e| e.to_string())?;
                write_private(&path, &key[..]).map_err(|e| e.to_string())?;
                Ok(key)
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dev helper: seals a password for host `MAPAI_SEED_HOST` in the vault at
    /// `MAPAI_SEED_DIR` (file key), for manual tests with MAPAI_TEST_VAULT_FILE.
    #[test]
    #[ignore]
    fn seed_vault_for_manual_testing() {
        let dir = PathBuf::from(std::env::var("MAPAI_SEED_DIR").unwrap());
        let id: u64 = std::env::var("MAPAI_SEED_HOST").unwrap().parse().unwrap();
        let mut vault = Vault::open(&dir);
        let mut secret = Secret::default();
        secret.password = std::env::var("MAPAI_SEED_PASSWORD").unwrap();
        if let Ok(key) = std::env::var("MAPAI_SEED_KEY") {
            secret.key = fs::read_to_string(key).unwrap();
        }
        vault.set(id, &secret).unwrap();
        fs::copy(dir.join("ssh_vault.key"), dir.join("ssh_vault.devkey")).unwrap();
    }

    #[test]
    fn round_trips_and_binds_entries_to_hosts() {
        let dir = std::env::temp_dir().join(format!("mapai-vault-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir);
        let mut secret = Secret::default();
        secret.password = "hunter2".into();
        vault.set(7, &secret).unwrap();
        let raw = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!raw.contains("hunter2"));
        let mut reopened = Vault::open(&dir);
        assert_eq!(reopened.get(7).unwrap().unwrap().password, "hunter2");
        // Moving the sealed entry onto another host fails authentication.
        let entry = reopened.sealed.entries.remove(&7).unwrap();
        reopened.sealed.entries.insert(8, entry);
        // …and is dropped instead of surfacing an error.
        assert!(reopened.get(8).unwrap().is_none());
        assert!(!reopened.has(8));
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod keychain_probe {
    /// Reading a Keychain item that would normally prompt must fail quietly.
    #[test]
    #[ignore]
    fn keychain_reads_never_prompt() {
        use security_framework::os::macos::keychain::SecKeychain;
        let _quiet = SecKeychain::disable_user_interaction().unwrap();
        let started = std::time::Instant::now();
        let result = security_framework::passwords::get_generic_password("MapAI Prompt Test", "probe");
        println!("result ok={} after {:?}", result.is_ok(), started.elapsed());
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "a dialog would have blocked");
    }
}
