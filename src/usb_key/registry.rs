//! Rejestr kluczy USB użytkownika (`~/.config/luna/usb-keys.conf`).
//!
//! Zawiera wyłącznie identyfikator, etykietę, skrót SHA-256 sekretu i wersję
//! formatu — nigdy sekret ani klucz instalacji. Plik jest prywatny (`0600`) i
//! czytany bezpiecznie (sprawdzanie katalogów nadrzędnych, `O_NOFOLLOW`,
//! właściciel, brak praw zapisu dla grupy/innych).
//!
//! Format linii:
//!
//! ```text
//! key = login|id|sha256-hex|label|format
//! ```
//!
//! Starsze wpisy bez pola `format` (i ze starym polem `device = ...`) są
//! interpretowane jako `format = 0` (legacy) i **nie są aktywne** — wymagają
//! jawnego usunięcia i utworzenia nowego klucza V3.

use super::format::{validate_login, HASH_HEX_LEN, ID_HEX_LEN, KEY_FORMAT_V3};
use super::secure::{self, SecureError, MAX_SMALL_FILE};
use super::{sanitize_label, UsbKey};

/// Plik rejestru w `~/.config/luna`.
pub const CONFIG_FILE: &str = "usb-keys.conf";

/// Zarejestrowany klucz (bez sekretu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredKey {
    pub login: String,
    pub id: String,
    /// SHA-256 sekretu (hex).
    pub hash: String,
    pub label: String,
    /// Wersja formatu pliku klucza: `3` = V3, `0`/`1`/`2` = legacy.
    pub format: u8,
}

impl RegisteredKey {
    pub fn is_active(&self) -> bool {
        self.format >= KEY_FORMAT_V3
    }

    pub fn is_legacy(&self) -> bool {
        !self.is_active()
    }

    /// Jedna linia rejestru (`key = ...`) — używana też jako wynik pomocnika.
    pub fn render_line(&self) -> String {
        format!(
            "key = {}|{}|{}|{}|{}",
            self.login, self.id, self.hash, self.label, self.format
        )
    }
}

/// Rejestr kluczy użytkownika.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    pub keys: Vec<RegisteredKey>,
}

impl Registry {
    pub fn parse(text: &str) -> Self {
        let mut keys = Vec::new();
        for (key, value) in libluna_core::config::parse_pairs(text) {
            if key != "key" {
                // Stare pole `device = ...` (klucz urządzenia z V2) jest ignorowane
                // i nie jest już używane — klucz instalacji mieszka w /var/lib/luna.
                continue;
            }
            let parts: Vec<&str> = value.splitn(5, '|').collect();
            if parts.len() < 3 {
                continue;
            }
            let login = parts[0].trim();
            let id = parts[1].trim();
            let hash = parts[2].trim();
            let label = parts
                .get(3)
                .map(|label| sanitize_label(label))
                .unwrap_or_else(|| "USB key".to_owned());
            let format = parts
                .get(4)
                .and_then(|value| value.trim().parse::<u8>().ok())
                .unwrap_or(0);
            if validate_login(login).is_err()
                || !secure::valid_hex(id, ID_HEX_LEN / 2)
                || !secure::valid_hex(hash, HASH_HEX_LEN / 2)
            {
                continue;
            }
            keys.push(RegisteredKey {
                login: login.to_owned(),
                id: id.to_ascii_lowercase(),
                hash: hash.to_ascii_lowercase(),
                label,
                format,
            });
        }
        Self { keys }
    }

    pub fn render(&self) -> String {
        let mut out = String::from(
            "# Luna — klucze USB odblokowujące ekran blokady i logowanie\n\
             # Przechowywane są tylko skróty SHA-256 (bez samych kluczy).\n\
             # Klucz instalacji znajduje się w /var/lib/luna.\n",
        );
        for key in &self.keys {
            out.push_str(&key.render_line());
            out.push('\n');
        }
        out
    }

    pub fn keys_for(&self, login: &str) -> Vec<RegisteredKey> {
        self.keys
            .iter()
            .filter(|key| key.login == login)
            .cloned()
            .collect()
    }

    /// Tylko aktywne (V3) klucze konta — używane przez PAM i ekran blokady.
    pub fn active_keys_for(&self, login: &str) -> Vec<RegisteredKey> {
        self.keys
            .iter()
            .filter(|key| key.login == login && key.is_active())
            .cloned()
            .collect()
    }

    pub fn active_key(&self, login: &str, id: &str) -> Option<&RegisteredKey> {
        self.keys
            .iter()
            .find(|key| key.login == login && key.id == id && key.is_active())
    }

    pub fn register(&mut self, key: &UsbKey) {
        self.register_record(&RegisteredKey {
            login: key.login.clone(),
            id: key.id.clone(),
            hash: key.hash.clone(),
            label: key.label.clone(),
            format: KEY_FORMAT_V3,
        });
    }

    pub fn register_record(&mut self, record: &RegisteredKey) {
        if let Some(existing) = self
            .keys
            .iter_mut()
            .find(|entry| entry.login == record.login && entry.id == record.id)
        {
            *existing = record.clone();
        } else {
            self.keys.push(record.clone());
        }
    }

    pub fn remove(&mut self, login: &str, id: &str) -> bool {
        let before = self.keys.len();
        self.keys
            .retain(|key| !(key.login == login && key.id == id));
        self.keys.len() != before
    }

    /// Czy `secret` pasuje do zarejestrowanego (aktywnego) klucza `(login, id)`.
    pub fn verifies(&self, login: &str, id: &str, secret: &str) -> bool {
        let hash = super::format::secret_hash(secret);
        self.keys.iter().any(|key| {
            key.login == login
                && key.id == id
                && key.is_active()
                && secure::constant_time_eq(key.hash.as_bytes(), hash.as_bytes())
        })
    }
}

/// Ścieżka rejestru w katalogu domowym użytkownika.
pub fn config_path_in_home(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".config").join("luna").join(CONFIG_FILE)
}

/// Bezpiecznie ładuje rejestr z katalogu domowego.
///
/// Brak pliku = pusty rejestr (konto po prostu nie ma kluczy USB). Błąd
/// uprawnień/dowiązania symbolicznego jest zwracany jawnie, żeby PAM mógł
/// odmówić (fail closed), a nie uznać konfiguracji za pustą.
pub fn load_registry_in_home(
    home: &std::path::Path,
    expected_uid: Option<u32>,
) -> Result<Registry, SecureError> {
    match secure::read_private_file_in_home(
        home,
        &[".config", "luna", CONFIG_FILE],
        expected_uid,
        MAX_SMALL_FILE,
    ) {
        Ok(text) => Ok(Registry::parse(&text)),
        Err(SecureError::Missing(_)) => Ok(Registry::default()),
        Err(err) => Err(err),
    }
}

/// Zapisuje rejestr w katalogu domowym użytkownika (atomowo, `0600`).
pub fn save_registry_in_home(home: &std::path::Path, registry: &Registry) -> Result<(), String> {
    let path = config_path_in_home(home);
    libluna_core::config::save_atomic_private(&path, &registry.render())
        .map_err(|err| format!("Nie można zapisać kluczy USB: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn temp_home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "luna-registry-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        home
    }

    #[test]
    fn round_trips_entries_and_marks_legacy_records() {
        let key = crate::usb_key::format::generate_key("ala", "PEN|DRIVE").unwrap();
        let mut registry = Registry::default();
        registry.register(&key);
        let parsed = Registry::parse(&registry.render());
        assert_eq!(parsed, registry);
        assert_eq!(parsed.keys[0].format, 3);
        assert_eq!(parsed.keys[0].label, "PEN DRIVE");
        assert!(parsed.verifies("ala", &key.id, &key.secret));
        assert!(!parsed.verifies("ala", &key.id, "0000"));
        assert_eq!(parsed.active_keys_for("ala").len(), 1);

        // Stary rejestr V2: `device` + wpis bez formatu → legacy, nieaktywny.
        let old = format!(
            "device = aaaa\nkey = ala|0123456789abcdef|{}|PEN\n",
            "5f".repeat(32)
        );
        let parsed = Registry::parse(&old);
        assert_eq!(parsed.keys.len(), 1);
        assert_eq!(parsed.keys[0].format, 0);
        assert!(parsed.keys[0].is_legacy());
        assert!(parsed.active_keys_for("ala").is_empty());
        assert!(!parsed.render().contains("device"));
        assert!(parsed.render().contains("|0\n"));

        // Śmieci i nieprawidłowe linie są ignorowane.
        assert!(Registry::parse("key = zły|dane\nkey = | | |\n")
            .keys
            .is_empty());
    }

    #[test]
    fn registry_in_home_is_private_and_rejects_symlinks() {
        let home = temp_home("home");
        let uid = fs::metadata(&home).unwrap().uid();
        let key = crate::usb_key::format::generate_key("ala", "PEN").unwrap();
        let mut registry = Registry::default();
        registry.register(&key);
        save_registry_in_home(&home, &registry).unwrap();

        let loaded = load_registry_in_home(&home, Some(uid)).unwrap();
        assert_eq!(loaded, registry);
        assert!(load_registry_in_home(&home, Some(uid + 1)).is_err());

        // Zbyt szerokie prawa pliku są błędem (a nie „pustym rejestrem”).
        let path = config_path_in_home(&home);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_registry_in_home(&home, Some(uid)).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        // Dowiązanie symboliczne w katalogu `.config/luna` jest odrzucane.
        let real = home.join("real.conf");
        fs::rename(&path, &real).unwrap();
        let link = home.join(".config").join("luna");
        fs::remove_dir_all(&link).unwrap();
        symlink(real.parent().unwrap(), &link).unwrap();
        assert!(load_registry_in_home(&home, Some(uid)).is_err());

        // Brak pliku = pusty rejestr (chyba że ścieżka jest dowiązaniem).
        let home2 = temp_home("empty");
        let uid2 = fs::metadata(&home2).unwrap().uid();
        assert_eq!(
            load_registry_in_home(&home2, Some(uid2)).unwrap(),
            Registry::default()
        );
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&home2);
    }
}
