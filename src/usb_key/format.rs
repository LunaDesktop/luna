//! Format pliku klucza USB `LUNA-USB-KEY-3`.
//!
//! ```text
//! LUNA-USB-KEY-3
//! login = ala
//! id = 0123456789abcdef
//! label = PEN DRIVE
//! nonce = <24 znaki hex>
//! data = <szyfrogram AES-256-GCM + 16-bajtowy tag, hex>
//! sig = <128 znaków hex — podpis Ed25519 instalacji>
//! ```
//!
//! - `data` to zaszyfrowany sekret (`secret=<64 hex>\n`); jawnego sekretu nie ma
//!   na nośniku.
//! - `sig` (Ed25519 kluczem instalacji) uwierzytelnia **wszystkie** pola:
//!   wersję, login, id, etykietę, nonce i szyfrogram. Dzięki temu ekran blokady
//!   może zweryfikować plik kluczem publicznym instalacji bez dostępu do
//!   prywatnego klucza instalacji.
//! - AAD AES-GCM to te same metadane (dodatkowa warstwa uwierzytelnienia).
//! - Starsze formaty (`LUNA-USB-KEY-1`, `LUNA-USB-KEY-2`) są rozpoznawane tylko
//!   diagnostycznie i **nigdy** akceptowane do uwierzytelnienia.

use super::crypto::CryptoProvider;
use super::installation::InstallationKey;
use super::secure::{self, SecureError};
use super::AeadNonce;

pub const MAGIC_V1: &str = "LUNA-USB-KEY-1";
pub const MAGIC_V2: &str = "LUNA-USB-KEY-2";
pub const MAGIC_V3: &str = "LUNA-USB-KEY-3";
/// Wersja formatu zapisywana w rejestrze użytkownika.
pub const KEY_FORMAT_V3: u8 = 3;

pub const ID_HEX_LEN: usize = 16;
pub const SECRET_HEX_LEN: usize = 64;
pub const HASH_HEX_LEN: usize = 64;
pub const MAX_LABEL: usize = 48;
pub const MAX_LOGIN: usize = 64;
pub const MAX_KEY_FILE_BYTES: usize = 8 * 1024;
pub const MAX_ENCRYPTED_BYTES: usize = 512;

/// Klucz USB (wersja 3) w pamięci — zawiera sekret tylko podczas tworzenia/
/// weryfikacji PAM. Nie wypisujemy go w logach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbKey {
    pub login: String,
    pub id: String,
    pub secret: String,
    /// SHA-256 sekretu (zapis w rejestrze użytkownika).
    pub hash: String,
    pub label: String,
}

impl UsbKey {
    pub fn format(&self) -> u8 {
        KEY_FORMAT_V3
    }
}

/// Sparsowany plik V3 (bez deszyfrowania).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyFileV3 {
    pub login: String,
    pub id: String,
    pub label: String,
    pub nonce: AeadNonce,
    pub data: Vec<u8>,
    pub signature: [u8; 64],
}

/// Błąd parsowania pliku klucza.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFileError {
    Empty,
    UnsupportedVersion,
    TooLarge,
    Syntax(String),
    MissingField(&'static str),
    DuplicateField(String),
    UnknownField(String),
    InvalidField(&'static str),
}

impl std::fmt::Display for KeyFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyFileError::Empty => write!(f, "pusty plik klucza"),
            KeyFileError::UnsupportedVersion => write!(f, "nieobsługiwana wersja klucza"),
            KeyFileError::TooLarge => write!(f, "plik klucza jest za duży"),
            KeyFileError::Syntax(line) => write!(f, "błąd składni pliku klucza: {line}"),
            KeyFileError::MissingField(field) => write!(f, "brak pola {field}"),
            KeyFileError::DuplicateField(field) => write!(f, "powtórzone pole {field}"),
            KeyFileError::UnknownField(field) => write!(f, "nieznane pole {field}"),
            KeyFileError::InvalidField(field) => write!(f, "nieprawidłowe pole {field}"),
        }
    }
}

impl std::error::Error for KeyFileError {}

/// Rodzaj pliku klucza rozpoznany bez deszyfrowania (diagnostyka/migracja).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFileKind {
    LegacyV1,
    LegacyV2,
    Current,
    Invalid,
    Unknown,
}

/// Metadane do diagnostyki (bez ujawniania sekretów).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyFileInfo {
    pub kind: KeyFileKind,
    pub login: Option<String>,
    pub id: Option<String>,
    pub label: Option<String>,
}

impl KeyFileInfo {
    pub fn is_legacy(&self) -> bool {
        matches!(self.kind, KeyFileKind::LegacyV1 | KeyFileKind::LegacyV2)
    }

    pub fn is_current(&self) -> bool {
        self.kind == KeyFileKind::Current
    }
}

/// Sprawdza login (bez znaków kontrolnych i separatorów pól).
pub fn validate_login(login: &str) -> Result<(), String> {
    if login.is_empty() || login.chars().count() > MAX_LOGIN {
        return Err("Login musi mieć od 1 do 64 znaków".to_owned());
    }
    if login.chars().any(|ch| {
        ch.is_control() || ch.is_whitespace() || matches!(ch, ':' | '|' | '=' | '\\' | '/' | '"')
    }) {
        return Err("Login zawiera niedozwolone znaki".to_owned());
    }
    Ok(())
}

pub fn sanitize_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '|' | ':' | '=' | '"') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = cleaned.chars().take(MAX_LABEL).collect();
    if trimmed.is_empty() {
        "USB key".to_owned()
    } else {
        trimmed
    }
}

pub fn secret_hash(secret: &str) -> String {
    CryptoProvider::sha256_hex(secret.as_bytes())
}

/// Generuje nowy klucz V3 (identyfikator + 32-bajtowy sekret).
pub fn generate_key(login: &str, label: &str) -> Result<UsbKey, String> {
    validate_login(login)?;
    let id = secure::hex(&secure::random_bytes(ID_HEX_LEN / 2)?);
    let secret = secure::hex(&secure::random_bytes(SECRET_HEX_LEN / 2)?);
    let hash = secret_hash(&secret);
    Ok(UsbKey {
        login: login.to_owned(),
        id,
        secret,
        hash,
        label: sanitize_label(label),
    })
}

/// Metadane uwierzytelniane przez AEAD (AAD) i podpis.
pub fn canonical_metadata(login: &str, id: &str, label: &str, nonce: &AeadNonce) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(MAGIC_V3.as_bytes());
    out.push(0);
    for field in [login.as_bytes(), id.as_bytes(), label.as_bytes()] {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field);
    }
    out.extend_from_slice(nonce);
    out
}

/// Wiadomość podpisywana przez klucz instalacji: metadane + długość i bajty
/// szyfrogramu (kolejność i granice jednoznaczne).
pub fn signature_message(metadata: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(metadata.len() + 4 + data.len());
    out.extend_from_slice(metadata);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Szyfruje i podpisuje klucz do formatu V3.
pub fn render_v3(key: &UsbKey, installation: &InstallationKey) -> Result<String, String> {
    validate_login(&key.login)?;
    if !secure::valid_hex(&key.id, ID_HEX_LEN / 2)
        || !secure::valid_hex(&key.secret, SECRET_HEX_LEN / 2)
    {
        return Err("Nieprawidłowy klucz (id/sekret)".to_owned());
    }
    let nonce = CryptoProvider::random_nonce().map_err(|err| err.to_string())?;
    let metadata = canonical_metadata(&key.login, &key.id, &key.label, &nonce);
    let payload = format!("secret={}\n", key.secret);
    let data = installation
        .seal(&nonce, &metadata, payload.as_bytes())
        .map_err(|err| err.to_string())?;
    if data.len() > MAX_ENCRYPTED_BYTES {
        return Err("Zaszyfrowany klucz jest za duży".to_owned());
    }
    let message = signature_message(&metadata, &data);
    let signature = installation.sign(&message);
    Ok(format!(
        "{MAGIC_V3}\nlogin = {}\nid = {}\nlabel = {}\nnonce = {}\ndata = {}\nsig = {}\n",
        key.login,
        key.id,
        key.label,
        secure::hex(&nonce),
        secure::hex(&data),
        secure::hex(&signature)
    ))
}

/// Parsuje plik V3 (bez weryfikacji kryptograficznej).
pub fn parse_v3(text: &str) -> Result<KeyFileV3, KeyFileError> {
    if text.len() > MAX_KEY_FILE_BYTES {
        return Err(KeyFileError::TooLarge);
    }
    let mut lines = text.lines();
    let header = lines.next().ok_or(KeyFileError::Empty)?.trim();
    if header != MAGIC_V3 {
        return Err(KeyFileError::UnsupportedVersion);
    }
    let mut login = None;
    let mut id = None;
    let mut label = None;
    let mut nonce = None;
    let mut data = None;
    let mut sig = None;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(KeyFileError::Syntax(
                line.chars().take(32).collect::<String>(),
            ));
        };
        let key = key.trim();
        let value = value.trim();
        let slot: &mut Option<String> = match key {
            "login" => &mut login,
            "id" => &mut id,
            "label" => &mut label,
            "nonce" => &mut nonce,
            "data" => &mut data,
            "sig" => &mut sig,
            other => return Err(KeyFileError::UnknownField(other.chars().take(24).collect())),
        };
        if slot.is_some() {
            return Err(KeyFileError::DuplicateField(key.to_owned()));
        }
        *slot = Some(value.to_owned());
    }
    let login = login.ok_or(KeyFileError::MissingField("login"))?;
    validate_login(&login).map_err(|_| KeyFileError::InvalidField("login"))?;
    let id = id.ok_or(KeyFileError::MissingField("id"))?;
    if !secure::valid_hex(&id, ID_HEX_LEN / 2) {
        return Err(KeyFileError::InvalidField("id"));
    }
    let label = label.ok_or(KeyFileError::MissingField("label"))?;
    if label.is_empty() || label.chars().count() > MAX_LABEL * 2 || sanitize_label(&label) != label
    {
        return Err(KeyFileError::InvalidField("label"));
    }
    let nonce_text = nonce.ok_or(KeyFileError::MissingField("nonce"))?;
    let nonce_bytes =
        secure::hex_bytes(&nonce_text, 12).ok_or(KeyFileError::InvalidField("nonce"))?;
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nonce_bytes);
    let data_text = data.ok_or(KeyFileError::MissingField("data"))?;
    if data_text.len() > MAX_ENCRYPTED_BYTES * 2 || data_text.len() < 32 {
        return Err(KeyFileError::InvalidField("data"));
    }
    let data = secure::hex_bytes(&data_text, data_text.len() / 2)
        .ok_or(KeyFileError::InvalidField("data"))?;
    if data.len() > MAX_ENCRYPTED_BYTES {
        return Err(KeyFileError::InvalidField("data"));
    }
    let sig_text = sig.ok_or(KeyFileError::MissingField("sig"))?;
    let sig_bytes = secure::hex_bytes(&sig_text, 64).ok_or(KeyFileError::InvalidField("sig"))?;
    let mut signature = [0u8; 64];
    signature.copy_from_slice(&sig_bytes);
    Ok(KeyFileV3 {
        login,
        id: id.to_ascii_lowercase(),
        label,
        nonce,
        data,
        signature,
    })
}

/// Weryfikuje podpis pliku V3 kluczem instalacji (bez deszyfrowania).
pub fn verify_file_signature(file: &KeyFileV3, installation: &InstallationKey) -> bool {
    let metadata = canonical_metadata(&file.login, &file.id, &file.label, &file.nonce);
    let message = signature_message(&metadata, &file.data);
    installation.verify(&message, &file.signature)
}

/// Weryfikuje podpis pliku V3 publicznym kluczem instalacji.
pub fn verify_file_signature_with(
    file: &KeyFileV3,
    public: &super::installation::InstallationPublicKey,
) -> bool {
    let metadata = canonical_metadata(&file.login, &file.id, &file.label, &file.nonce);
    let message = signature_message(&metadata, &file.data);
    public.verify(&message, &file.signature)
}

fn parse_secret_payload(plaintext: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(plaintext).ok()?;
    let mut secret = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        if key.trim() != "secret" || secret.is_some() {
            return None;
        }
        let value = value.trim();
        if !secure::valid_hex(value, SECRET_HEX_LEN / 2) {
            return None;
        }
        secret = Some(value.to_ascii_lowercase());
    }
    secret
}

/// Weryfikuje podpis i odszyfrowuje sekret pliku V3 (ścieżka PAM/roota).
pub fn open_v3(file: &KeyFileV3, installation: &InstallationKey) -> Result<UsbKey, String> {
    if !verify_file_signature(file, installation) {
        return Err("nieprawidłowy podpis klucza (klucz instalacji)".to_owned());
    }
    let metadata = canonical_metadata(&file.login, &file.id, &file.label, &file.nonce);
    let plaintext = installation
        .open(&file.nonce, &metadata, &file.data)
        .map_err(|_| "nie można odszyfrować klucza (błędny tag/nonce)".to_owned())?;
    let secret = parse_secret_payload(&plaintext)
        .ok_or_else(|| "nieprawidłowa zawartość zaszyfrowanego klucza".to_owned())?;
    let hash = secret_hash(&secret);
    Ok(UsbKey {
        login: file.login.clone(),
        id: file.id.clone(),
        secret,
        hash,
        label: file.label.clone(),
    })
}

/// Rozpoznaje format i wyciąga bezpieczne metadane (bez sekretu).
pub fn inspect_key_file(text: &str) -> KeyFileInfo {
    let info =
        |kind, login: Option<String>, id: Option<String>, label: Option<String>| KeyFileInfo {
            kind,
            login,
            id,
            label,
        };
    if text.len() > MAX_KEY_FILE_BYTES {
        return info(KeyFileKind::Invalid, None, None, None);
    }
    let header = text.lines().next().unwrap_or("").trim();
    match header {
        MAGIC_V1 | MAGIC_V2 => {
            let kind = if header == MAGIC_V1 {
                KeyFileKind::LegacyV1
            } else {
                KeyFileKind::LegacyV2
            };
            let mut login = None;
            let mut id = None;
            let mut label = None;
            for raw in text.lines().skip(1) {
                let line = raw.trim();
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                match key.trim() {
                    "login" => login = Some(value.trim().to_owned()),
                    "id" if secure::valid_hex(value.trim(), ID_HEX_LEN / 2) => {
                        id = Some(value.trim().to_ascii_lowercase())
                    }
                    "label" => label = Some(sanitize_label(value)),
                    _ => {}
                }
            }
            info(kind, login, id, label)
        }
        MAGIC_V3 => match parse_v3(text) {
            Ok(file) => info(
                KeyFileKind::Current,
                Some(file.login),
                Some(file.id),
                Some(file.label),
            ),
            Err(_) => info(KeyFileKind::Invalid, None, None, None),
        },
        _ => info(KeyFileKind::Unknown, None, None, None),
    }
}

/// Bezpieczne odczytanie pliku klucza z nośnika (bez symlinków, z limitem).
pub fn read_key_file(path: &std::path::Path) -> Result<String, SecureError> {
    let mut file = secure::open_nofollow(path, false)?;
    let what = path.display().to_string();
    let meta = file
        .metadata()
        .map_err(|err| SecureError::Io(format!("{what}: {err}")))?;
    if !meta.is_file() {
        return Err(SecureError::WrongType(what));
    }
    secure::read_limited(&mut file, &what, MAX_KEY_FILE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_key::installation::{InstallationKeyProvider, InstallationPaths};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn temp_installation(
        name: &str,
    ) -> (std::path::PathBuf, InstallationKey, InstallationKeyProvider) {
        let dir = std::env::temp_dir().join(format!(
            "luna-format-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let provider = InstallationKeyProvider::new(InstallationPaths::with_dir(&dir));
        let key = provider.load_or_create().unwrap();
        (dir, key, provider)
    }

    fn replace_field(text: &str, field: &str, value: &str) -> String {
        text.lines()
            .map(|line| {
                if line.trim_start().starts_with(&format!("{field} ")) {
                    format!("{field} = {value}")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    #[test]
    fn v3_round_trip_hides_secret_and_verifies() {
        let (dir, installation, provider) = temp_installation("roundtrip");
        let key = generate_key("ala", "PEN DRIVE").unwrap();
        let text = render_v3(&key, &installation).unwrap();
        assert!(text.starts_with(MAGIC_V3));
        assert!(!text.contains(&key.secret), "sekret nie może być jawny");
        assert!(!text.contains("secret"), "nie ma jawnego pola secret");
        let parsed = parse_v3(&text).unwrap();
        assert_eq!(parsed.login, "ala");
        assert_eq!(parsed.id, key.id);
        assert_eq!(parsed.label, "PEN DRIVE");
        assert!(verify_file_signature_with(
            &parsed,
            &provider.load_public().unwrap()
        ));
        let opened = open_v3(&parsed, &installation).unwrap();
        assert_eq!(opened, key);

        // Inny klucz instalacji zarówno nie zweryfikuje podpisu, jak i nie odszyfruje.
        let (other_dir, other_installation, other_provider) = temp_installation("other");
        assert!(!verify_file_signature(&parsed, &other_installation));
        assert!(open_v3(&parsed, &other_installation).is_err());
        assert!(!verify_file_signature_with(
            &parsed,
            &other_provider.load_public().unwrap()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other_dir);
    }

    #[test]
    fn tampering_any_field_breaks_authentication() {
        let (dir, installation, _) = temp_installation("tamper");
        let key = generate_key("ala", "PEN").unwrap();
        let text = render_v3(&key, &installation).unwrap();
        let parsed = parse_v3(&text).unwrap();

        // Zmienione metadane (login/id/label/nonce) psują podpis i AAD.
        for (field, value) in [
            ("login", "bob".to_owned()),
            ("id", "ffffffffffffffff".to_owned()),
            ("label", "INNY".to_owned()),
            ("nonce", "00".repeat(12)),
        ] {
            let tampered_text = replace_field(&text, field, &value);
            match parse_v3(&tampered_text) {
                Ok(tampered) => {
                    assert!(open_v3(&tampered, &installation).is_err(), "{field}");
                }
                Err(_) => { /* np. zmieniony id może zostać odrzucony już w parserze */ }
            }
        }

        // Zmieniony szyfrogram.
        let mut data = parsed.data.clone();
        data[0] ^= 1;
        let mut tampered = parsed.clone();
        tampered.data = data;
        assert!(open_v3(&tampered, &installation).is_err());

        // Zmieniony tag/końcówka szyfrogramu.
        let mut tampered = parsed.clone();
        let last = tampered.data.len() - 1;
        tampered.data[last] ^= 0x80;
        assert!(open_v3(&tampered, &installation).is_err());

        // Zmieniony podpis.
        let mut tampered = parsed.clone();
        tampered.signature[0] ^= 1;
        assert!(open_v3(&tampered, &installation).is_err());

        // Błędny nonce przy poprawnym podpisie (podpisujemy spreparowany plik).
        let mut nonce = parsed.nonce;
        nonce[0] ^= 1;
        let metadata = canonical_metadata(&parsed.login, &parsed.id, &parsed.label, &nonce);
        let message = signature_message(&metadata, &parsed.data);
        let tampered = KeyFileV3 {
            nonce,
            signature: installation.sign(&message),
            ..parsed.clone()
        };
        assert!(open_v3(&tampered, &installation).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parser_rejects_invalid_shapes_and_survives_fuzz() {
        assert_eq!(parse_v3(""), Err(KeyFileError::Empty));
        assert_eq!(
            parse_v3("LUNA-USB-KEY-2\n"),
            Err(KeyFileError::UnsupportedVersion)
        );
        assert_eq!(parse_v3(MAGIC_V3), Err(KeyFileError::MissingField("login")));
        let (dir, installation, _) = temp_installation("fuzz");
        let key = generate_key("ala", "PEN").unwrap();
        let valid = render_v3(&key, &installation).unwrap();

        assert_eq!(
            parse_v3(&valid.replace("login = ala", "login = zły login")).unwrap_err(),
            KeyFileError::InvalidField("login")
        );
        assert_eq!(
            parse_v3(&valid.replace("id = ", "id = 0")).unwrap_err(),
            KeyFileError::InvalidField("id")
        );
        assert_eq!(
            parse_v3(&format!("{valid}login = bob\n")).unwrap_err(),
            KeyFileError::DuplicateField("login".to_owned())
        );
        assert_eq!(
            parse_v3(&format!("{valid}extra = 1\n")).unwrap_err(),
            KeyFileError::UnknownField("extra".to_owned())
        );
        let huge = format!("{MAGIC_V3}\n{}", "a".repeat(MAX_KEY_FILE_BYTES + 1));
        assert_eq!(parse_v3(&huge), Err(KeyFileError::TooLarge));

        // Deterministyczny „fuzz”: losowe/ucięte warianty nie mogą panikować.
        let bytes = valid.as_bytes();
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..400 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let len = (state as usize) % (bytes.len() + 20);
            let mut sample: Vec<u8> = Vec::with_capacity(len);
            for index in 0..len {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                sample.push(if index < bytes.len() {
                    bytes[index]
                } else {
                    (state >> 32) as u8
                });
            }
            if let Ok(text) = String::from_utf8(sample) {
                let _ = parse_v3(&text);
                let _ = inspect_key_file(&text);
            }
        }
        // Losowe śmieci.
        for length in 0..64 {
            let text: String = (0..length)
                .map(|i| (b'a' + (i % 26) as u8) as char)
                .collect();
            assert!(!inspect_key_file(&text).is_current());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_identifies_legacy_formats_without_accepting_them() {
        let v1 = "LUNA-USB-KEY-1\nlogin = ala\nid = 0123456789abcdef\nsecret = aaaa\nlabel = PEN\n";
        let info = inspect_key_file(v1);
        assert_eq!(info.kind, KeyFileKind::LegacyV1);
        assert!(info.is_legacy());
        assert_eq!(info.login.as_deref(), Some("ala"));
        assert_eq!(info.label.as_deref(), Some("PEN"));
        assert!(parse_v3(v1).is_err());

        let v2 =
            "LUNA-USB-KEY-2\nlogin = ala\nid = 0123456789abcdef\nnonce = 00\ndata = 00\nmac = 00\n";
        let info = inspect_key_file(v2);
        assert_eq!(info.kind, KeyFileKind::LegacyV2);
        assert!(info.is_legacy());
        assert!(parse_v3(v2).is_err());

        let key = generate_key("ala", "PEN").unwrap();
        assert!(validate_login(&key.login).is_ok());
        assert!(validate_login("").is_err());
        assert!(validate_login("ala\nroot").is_err());
        assert!(validate_login("a".repeat(MAX_LOGIN + 1).as_str()).is_err());
        assert_eq!(sanitize_label("  PEN | DRIVE  "), "PEN DRIVE");
        assert_eq!(sanitize_label(""), "USB key");
    }
}
