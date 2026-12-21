//! Luna USB Authentication — klucze USB do logowania i ekranu blokady.
//!
//! # Architektura
//!
//! - [`installation`] — [`InstallationKeyProvider`]: klucz instalacji w
//!   `/var/lib/luna` (Ed25519 + AES-256-GCM); niezależny od TPM/sprzętu.
//! - [`crypto`] — [`CryptoProvider`]: AES-256-GCM (`ring`), Ed25519
//!   (`ed25519-dalek`), HKDF-SHA256, SHA-256, losowość z `getrandom(2)`.
//! - [`format`] — format `LUNA-USB-KEY-3` (+ diagnostyka V1/V2 jako legacy).
//! - [`registry`] — [`Registry`] użytkownika (`~/.config/luna/usb-keys.conf`,
//!   `0600`, tylko skróty sekretów).
//! - [`device`] — [`DeviceScanner`]: nośniki wymienne przez `/proc/mounts` +
//!   `/sys/class/block` (bez zakładania, że `/media` = USB).
//! - [`manager`] — [`KeyManager`]: tworzenie/rejestracja/usuwanie; NSS
//!   (`getpwnam_r`) zamiast ręcznego parsowania `/etc/passwd`.
//! - [`verifier`] — [`KeyVerifier`]: publiczna weryfikacja (ekran blokady) i
//!   pełna weryfikacja PAM (podpis + AES-GCM + skrót sekretu).
//! - [`secure`] — bezpieczne operacje na plikach (`O_NOFOLLOW`, `fstat`,
//!   `openat`, limity rozmiaru, kontrola właściciela/uprawnień).
//!
//! Wszystkie komponenty (`luna-lock`, `luna-usb-pam`, `luna-usb-key`, Luna
//! Settings) korzystają wyłącznie z tej implementacji — nie duplikują logiki
//! kryptograficznej ani parserów.
//!
//! # Model zagrożeń (skrót)
//!
//! - Plik USB jest zaszyfrowany i podpisany kluczem instalacji: skopiowany na
//!   inną instalację nie przejdzie weryfikacji podpisu ani odszyfrowania.
//! - Kopia **całego dysku** razem z `/var/lib/luna` przenosi klucz instalacji —
//!   programowy mechanizm tego nie powstrzyma (potrzebny byłby hardware, np.
//!   TPM/FIDO2; są one opcjonalne i nie są wymagane).
//! - Skopiowanie pliku klucza na inny pendrive **na tej samej instalacji**
//!   daje działający duplikat — bez sprzętowego identyfikatora nośnika nie da
//!   się tego odróżnić programowo. Pełny opis: `docs/usb-auth.md`.
//! - Hasło zawsze pozostaje dostępną metodą odzyskania dostępu; brak USB,
//!   klucza instalacji lub błąd weryfikacji nigdy nie blokuje logowania hasłem.

pub mod crypto;
pub mod device;
pub mod format;
pub mod installation;
pub mod manager;
pub mod registry;
pub mod secure;
pub mod verifier;

/// Nazwa pliku klucza w katalogu głównym nośnika USB.
pub const KEY_FILE: &str = "luna-usb-key.key";
/// Rozmiar nonce AES-GCM (96 bitów).
pub type AeadNonce = [u8; 12];

pub use crypto::{CryptoError, CryptoProvider};
pub use device::{removable_mounts, DeviceScanner};
pub use format::{
    generate_key, inspect_key_file, open_v3, parse_v3, read_key_file, render_v3, sanitize_label,
    secret_hash, validate_login, verify_file_signature, verify_file_signature_with, KeyFileError,
    KeyFileInfo, KeyFileKind, KeyFileV3, UsbKey, HASH_HEX_LEN, ID_HEX_LEN, KEY_FORMAT_V3, MAGIC_V1,
    MAGIC_V2, MAGIC_V3, MAX_KEY_FILE_BYTES, SECRET_HEX_LEN,
};
pub use installation::{
    InstallationError, InstallationKey, InstallationKeyProvider, InstallationPaths,
    InstallationPublicKey,
};
pub use manager::{lookup_user, lookup_user_by_uid, KeyManager, UserInfo};
pub use registry::{
    config_path_in_home, load_registry_in_home, save_registry_in_home, RegisteredKey, Registry,
    CONFIG_FILE,
};
pub use verifier::{KeyVerifier, UsbKeyMatch};

// ── Wygodne funkcje dla aplikacji (jedna wspólna implementacja) ──────────────

/// Wszystkie wpisy rejestru użytkownika (także legacy — do wyświetlenia).
pub fn keys_for(login: &str) -> Vec<RegisteredKey> {
    KeyManager::keys_for(login)
}

/// Czy konto ma aktywne (V3) klucze USB.
pub fn has_keys_for(login: &str) -> bool {
    KeyManager::has_keys_for(login)
}

/// Rejestruje klucz utworzony przez `luna-usb-key`.
pub fn register_key_for(login: &str, record: &RegisteredKey) -> Result<(), String> {
    KeyManager::register_key_for(login, record)
}

/// Usuwa wpis i plik klucza z podłączonego nośnika.
pub fn remove_key(login: &str, id: &str) -> Result<bool, String> {
    KeyManager::remove_key(login, id)
}

/// Ekran blokady: szuka pasującego klucza V3 (weryfikacja publiczna).
pub fn find_matching_key(login: &str) -> Option<UsbKeyMatch> {
    KeyVerifier::find_matching_key(login)
}

/// PAM: pełna weryfikacja klucza V3 (root).
pub fn pam_authorize(
    login: &str,
    home_override: Option<&std::path::Path>,
    installation_dir_override: Option<&std::path::Path>,
    mounts_override: Option<&[std::path::PathBuf]>,
) -> Option<UsbKeyMatch> {
    KeyVerifier::pam_authorize(
        login,
        home_override,
        installation_dir_override,
        mounts_override,
    )
}
