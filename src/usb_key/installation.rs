//! Klucz instalacji (`/var/lib/luna/usb-installation.{key,pub}`).
//!
//! - Generowany losowo (32 bajty z `getrandom`) przy pierwszej inicjalizacji —
//!   bez udziału TPM ani żadnych funkcji sprzętowych.
//! - Prywatny klucz (ziarno Ed25519 + wyprowadzony z niego klucz AES-GCM) leży
//!   wyłącznie w pliku `0600` należącym do roota w katalogu `/var/lib/luna`.
//! - Publiczny klucz weryfikacyjny (`0644`) może czytać ekran blokady, żeby
//!   sprawdzić podpis pliku USB **bez dostępu do prywatnego klucza instalacji**.
//! - Klucz instalacji chroni przed użyciem skopiowanego pliku USB na innej
//!   instalacji. Skopiowanie całego dysku razem z `/var/lib/luna` przenosi też
//!   ten klucz — tego mechanizm programowy nie powstrzyma (patrz dokumentacja).
//!
//! Format pliku prywatnego:
//!
//! ```text
//! # Luna USB Auth — installation key (Ed25519 seed)
//! version = 1
//! seed = <64 znaki hex>
//! ```
//!
//! Format pliku publicznego: 64 znaki hex klucza publicznego + znak nowej linii.

use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroize;

use super::crypto::{CryptoError, CryptoProvider};
use super::secure::{self, SecureError, MAX_SMALL_FILE};
use super::AeadNonce;

/// Domyślny katalog klucza instalacji.
pub const INSTALLATION_DIR: &str = "/var/lib/luna";
/// Prywatny klucz instalacji.
pub const PRIVATE_FILE: &str = "usb-installation.key";
/// Publiczny klucz instalacji (do weryfikacji w luna-lock).
pub const PUBLIC_FILE: &str = "usb-installation.pub";

const INSTALLATION_VERSION: u32 = 1;
const SEED_HEX_LEN: usize = 64;
const PUBLIC_HEX_LEN: usize = 64;

/// Ścieżki klucza instalacji. Produkcyjnie zawsze [`InstallationPaths::system`];
/// testy mogą podać katalog tymczasowy (bez wpływu na system).
#[derive(Debug, Clone)]
pub struct InstallationPaths {
    dir: PathBuf,
}

impl InstallationPaths {
    pub fn system() -> Self {
        Self {
            dir: PathBuf::from(INSTALLATION_DIR),
        }
    }

    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn private_path(&self) -> PathBuf {
        self.dir.join(PRIVATE_FILE)
    }

    pub fn public_path(&self) -> PathBuf {
        self.dir.join(PUBLIC_FILE)
    }
}

/// Błąd dostępu do klucza instalacji.
#[derive(Debug)]
pub enum InstallationError {
    Missing(String),
    Permission(String),
    Corrupt(String),
    Io(String),
}

impl fmt::Display for InstallationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstallationError::Missing(what) => write!(f, "brak klucza instalacji: {what}"),
            InstallationError::Permission(what) => write!(f, "odmowa uprawnień: {what}"),
            InstallationError::Corrupt(what) => write!(f, "uszkodzony klucz instalacji: {what}"),
            InstallationError::Io(what) => write!(f, "błąd wejścia/wyjścia: {what}"),
        }
    }
}

impl std::error::Error for InstallationError {}

impl From<SecureError> for InstallationError {
    fn from(err: SecureError) -> Self {
        match err {
            SecureError::Missing(what) => InstallationError::Missing(what),
            SecureError::Permission(what) => InstallationError::Permission(what),
            SecureError::WrongType(what) => InstallationError::Permission(what),
            SecureError::TooLarge(what) => InstallationError::Corrupt(what),
            SecureError::Io(what) => InstallationError::Io(what),
        }
    }
}

/// Klucz instalacji (sekret). Nie implementuje `Debug` z danymi ani `Clone`
/// przez przypadek — ziarno jest zerowane przy zwolnieniu.
pub struct InstallationKey {
    seed: [u8; 32],
}

impl fmt::Debug for InstallationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InstallationKey(<redacted>)")
    }
}

impl Drop for InstallationKey {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl InstallationKey {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self { seed }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.seed)
            .verifying_key()
            .to_bytes()
    }

    pub fn public_key(&self) -> InstallationPublicKey {
        InstallationPublicKey::from_bytes(self.public_bytes())
    }

    pub fn aead_key(&self) -> Result<[u8; 32], CryptoError> {
        CryptoProvider::derive_aead_key(&self.seed)
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.seed).sign(message).to_bytes()
    }

    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        self.public_key().verify(message, signature)
    }

    pub fn seal(
        &self,
        nonce: &AeadNonce,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let key = self.aead_key()?;
        CryptoProvider::aead_seal(&key, nonce, aad, plaintext)
    }

    pub fn open(
        &self,
        nonce: &AeadNonce,
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let key = self.aead_key()?;
        CryptoProvider::aead_open(&key, nonce, aad, ciphertext)
    }
}

/// Publiczny klucz instalacji — może go czytać zwykły użytkownik (ekran blokady).
#[derive(Debug, Clone)]
pub struct InstallationPublicKey {
    bytes: [u8; 32],
}

impl InstallationPublicKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self { bytes }
    }

    pub fn bytes(&self) -> [u8; 32] {
        self.bytes
    }

    pub fn to_hex(&self) -> String {
        secure::hex(&self.bytes)
    }

    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        let Ok(verifying) = VerifyingKey::from_bytes(&self.bytes) else {
            return false;
        };
        let signature = Signature::from_bytes(signature);
        verifying.verify_strict(message, &signature).is_ok()
    }
}

/// Dostęp do klucza instalacji.
#[derive(Debug, Clone)]
pub struct InstallationKeyProvider {
    paths: InstallationPaths,
}

impl InstallationKeyProvider {
    pub fn new(paths: InstallationPaths) -> Self {
        Self { paths }
    }

    pub fn system() -> Self {
        Self::new(InstallationPaths::system())
    }

    pub fn paths(&self) -> &InstallationPaths {
        &self.paths
    }

    /// Ładuje istniejący prywatny klucz instalacji. Nie tworzy niczego.
    pub fn load(&self) -> Result<InstallationKey, InstallationError> {
        let path = self.paths.private_path();
        let euid = secure::current_euid();
        let mut file = secure::open_nofollow(&path, false).map_err(InstallationError::from)?;
        secure::check_private_file(&file, &path.display().to_string(), Some(euid))
            .map_err(InstallationError::from)?;
        let text = secure::read_limited(&mut file, &path.display().to_string(), MAX_SMALL_FILE)
            .map_err(InstallationError::from)?;
        let key = parse_private_key(&text)?;
        // Jeśli plik publiczny istnieje, musi zgadzać się z kluczem prywatnym.
        self.verify_public_if_present(&key)?;
        Ok(key)
    }

    /// Ładuje klucz instalacji albo tworzy nowy (pierwsza inicjalizacja).
    pub fn load_or_create(&self) -> Result<InstallationKey, InstallationError> {
        self.ensure_dir()?;
        match self.load() {
            Ok(key) => {
                if !self.paths.public_path().exists() {
                    self.write_public_file(&key)?;
                }
                Ok(key)
            }
            Err(InstallationError::Missing(_)) => self.create_key(),
            Err(err) => Err(err),
        }
    }

    /// Ładuje publiczny klucz instalacji (tylko do weryfikacji).
    pub fn load_public(&self) -> Result<InstallationPublicKey, InstallationError> {
        let path = self.paths.public_path();
        let euid = secure::current_euid();
        let text = secure::read_regular_file(&path, &[0, euid], MAX_SMALL_FILE)
            .map_err(InstallationError::from)?;
        parse_public_key(&text)
    }

    fn ensure_dir(&self) -> Result<(), InstallationError> {
        let dir = self.paths.dir();
        if !dir.exists() {
            fs::create_dir_all(dir)
                .map_err(|err| InstallationError::Io(format!("{}: {err}", dir.display())))?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
                .map_err(|err| InstallationError::Io(format!("{}: {err}", dir.display())))?;
        }
        let dir_file = secure::open_nofollow(dir, true)?;
        secure::check_dir(
            &dir_file,
            &dir.display().to_string(),
            Some(secure::current_euid()),
        )?;
        Ok(())
    }

    fn create_key(&self) -> Result<InstallationKey, InstallationError> {
        let mut seed = [0u8; 32];
        secure::fill_random(&mut seed).map_err(InstallationError::Io)?;
        let key = InstallationKey::from_seed(seed);
        let private_text = format!(
            "# Luna USB Auth — installation key (Ed25519 seed)\nversion = {INSTALLATION_VERSION}\nseed = {}\n",
            secure::hex(&key.seed)
        );
        secure::write_new_file_in_dir(self.paths.dir(), PRIVATE_FILE, &private_text, 0o600)?;
        if let Err(err) = self.write_public_file(&key) {
            // Nie zostawiamy połowicznej inicjalizacji (prywatny bez publicznego).
            let _ = secure::remove_file_in_dir(self.paths.dir(), PRIVATE_FILE);
            return Err(err);
        }
        Ok(key)
    }

    fn write_public_file(&self, key: &InstallationKey) -> Result<(), InstallationError> {
        let text = format!("{}\n", secure::hex(&key.public_bytes()));
        match secure::write_new_file_in_dir(self.paths.dir(), PUBLIC_FILE, &text, 0o644) {
            Ok(()) => Ok(()),
            Err(SecureError::Permission(message)) if message.contains("istnieje") => {
                // Wyścig z innym procesem — plik publiczny już jest; sprawdzamy zgodność.
                self.verify_public_if_present(key)
            }
            Err(err) => Err(err.into()),
        }
    }

    fn verify_public_if_present(&self, key: &InstallationKey) -> Result<(), InstallationError> {
        let path = self.paths.public_path();
        if !path.exists() {
            return Ok(());
        }
        let euid = secure::current_euid();
        let text = secure::read_regular_file(&path, &[0, euid], MAX_SMALL_FILE)?;
        let public = parse_public_key(&text)?;
        if !secure::constant_time_eq(&public.bytes(), &key.public_bytes()) {
            return Err(InstallationError::Corrupt(
                "klucz publiczny nie pasuje do prywatnego".to_owned(),
            ));
        }
        Ok(())
    }
}

fn parse_private_key(text: &str) -> Result<InstallationKey, InstallationError> {
    let mut version = None;
    let mut seed = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(InstallationError::Corrupt(format!(
                "nieprawidłowa linia: {}",
                line.chars().take(24).collect::<String>()
            )));
        };
        match key.trim() {
            "version" => version = value.trim().parse::<u32>().ok(),
            "seed" => seed = Some(value.trim().to_owned()),
            _ => {
                return Err(InstallationError::Corrupt(format!(
                    "nieznane pole: {}",
                    key.trim()
                )));
            }
        }
    }
    if version != Some(INSTALLATION_VERSION) {
        return Err(InstallationError::Corrupt(
            "nieobsługiwana wersja klucza instalacji".to_owned(),
        ));
    }
    let seed = seed.ok_or_else(|| InstallationError::Corrupt("brak pola seed".to_owned()))?;
    let bytes = secure::hex_bytes(&seed, SEED_HEX_LEN / 2)
        .ok_or_else(|| InstallationError::Corrupt("nieprawidłowe ziarno".to_owned()))?;
    let mut array = [0u8; 32];
    array.copy_from_slice(&bytes);
    Ok(InstallationKey::from_seed(array))
}

fn parse_public_key(text: &str) -> Result<InstallationPublicKey, InstallationError> {
    let trimmed = text.trim();
    let bytes = secure::hex_bytes(trimmed, PUBLIC_HEX_LEN / 2)
        .ok_or_else(|| InstallationError::Corrupt("nieprawidłowy klucz publiczny".to_owned()))?;
    let mut array = [0u8; 32];
    array.copy_from_slice(&bytes);
    // Sprawdzamy, że punkty Edwardsa są poprawne (odrzuca losowe bajty).
    VerifyingKey::from_bytes(&array)
        .map_err(|_| InstallationError::Corrupt("nieprawidłowy punkt Ed25519".to_owned()))?;
    Ok(InstallationPublicKey::from_bytes(array))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "luna-inst-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    #[test]
    fn creates_and_reloads_installation_key_with_proper_permissions() {
        let dir = temp_dir("create");
        let paths = InstallationPaths::with_dir(&dir);
        let provider = InstallationKeyProvider::new(paths.clone());
        let key = provider.load_or_create().unwrap();
        let private = paths.private_path();
        let public = paths.public_path();
        assert_eq!(fs::metadata(&private).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&public).unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            fs::metadata(&private).unwrap().uid(),
            secure::current_euid()
        );

        let loaded = provider.load().unwrap();
        assert_eq!(loaded.public_bytes(), key.public_bytes());
        let pub_loaded = provider.load_public().unwrap();
        assert_eq!(pub_loaded.bytes(), key.public_bytes());

        let message = b"test message";
        let signature = key.sign(message);
        assert!(pub_loaded.verify(message, &signature));
        assert!(key.verify(message, &signature));
        assert!(!pub_loaded.verify(b"inna", &signature));

        // Ponowne ładowanie nie tworzy nowego klucza.
        let again = provider.load_or_create().unwrap();
        assert_eq!(again.public_bytes(), key.public_bytes());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_public_or_private_is_reported_and_not_auto_created_by_load() {
        let dir = temp_dir("missing");
        let paths = InstallationPaths::with_dir(&dir);
        let provider = InstallationKeyProvider::new(paths.clone());
        assert!(matches!(
            provider.load(),
            Err(InstallationError::Missing(_))
        ));
        assert!(matches!(
            provider.load_public(),
            Err(InstallationError::Missing(_))
        ));

        provider.load_or_create().unwrap();
        fs::remove_file(paths.public_path()).unwrap();
        // load toleruje brak pliku publicznego (klucz prywatny wystarcza PAM-owi)...
        assert!(provider.load().is_ok());
        // ...ale load_public zgłasza brak.
        assert!(matches!(
            provider.load_public(),
            Err(InstallationError::Missing(_))
        ));
        // load_or_create odtworzy publiczny z prywatnego.
        provider.load_or_create().unwrap();
        assert!(provider.load_public().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_permissions_symlinks_and_corrupt_public_file() {
        let dir = temp_dir("perms");
        let paths = InstallationPaths::with_dir(&dir);
        let provider = InstallationKeyProvider::new(paths.clone());
        let key = provider.load_or_create().unwrap();

        fs::set_permissions(paths.private_path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            provider.load(),
            Err(InstallationError::Permission(_))
        ));
        fs::set_permissions(paths.private_path(), fs::Permissions::from_mode(0o600)).unwrap();

        let public_backup = fs::read(paths.public_path()).unwrap();
        fs::write(paths.public_path(), format!("{}\n", "00".repeat(32))).unwrap();
        assert!(matches!(
            provider.load(),
            Err(InstallationError::Corrupt(_))
        ));
        fs::write(paths.public_path(), &public_backup).unwrap();

        // Publiczny jako dowiązanie symboliczne jest odrzucany.
        let real = dir.join("real.pub");
        fs::rename(paths.public_path(), &real).unwrap();
        symlink(&real, paths.public_path()).unwrap();
        assert!(matches!(
            provider.load_public(),
            Err(InstallationError::Permission(_))
        ));

        assert_eq!(key.public_bytes().len(), 32);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_private_key_is_rejected() {
        let dir = temp_dir("corrupt");
        let paths = InstallationPaths::with_dir(&dir);
        let provider = InstallationKeyProvider::new(paths.clone());
        provider.load_or_create().unwrap();
        fs::write(paths.private_path(), "version = 1\nseed = zzz\n").unwrap();
        fs::set_permissions(paths.private_path(), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            provider.load(),
            Err(InstallationError::Corrupt(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
