//! Bezpieczne operacje na plikach dla USB Auth.
//!
//! Pomocnik PAM i pomocnik provisioning-u działają jako root, więc każdy odczyt
//! i zapis plików sterowanych przez użytkownika (konfiguracja w `$HOME`, plik na
//! nośniku USB) musi być odporny na:
//! - dowiązania symboliczne (`O_NOFOLLOW` na każdym otwieranym elemencie),
//! - podmianę pliku między sprawdzeniem a otwarciem (otwieramy, potem `fstat`
//!   na tym samym deskryptorze),
//! - złe uprawnienia/właściciela (sprawdzamy `uid` i bity zapisu),
//! - gigantyczne pliki (twardy limit rozmiaru przed alokacją).

use std::ffi::CString;
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Błąd bezpiecznego dostępu do pliku.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecureError {
    /// Plik albo katalog nie istnieje.
    Missing(String),
    /// Odmowa dostępu albo niedozwolone uprawnienia/właściciel.
    Permission(String),
    /// Element nie jest oczekiwanego typu (np. dowiązanie symboliczne).
    WrongType(String),
    /// Plik przekracza dopuszczalny limit rozmiaru.
    TooLarge(String),
    /// Inny błąd wejścia/wyjścia.
    Io(String),
}

impl fmt::Display for SecureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecureError::Missing(what) => write!(f, "brak pliku: {what}"),
            SecureError::Permission(what) => write!(f, "odmowa uprawnień: {what}"),
            SecureError::WrongType(what) => write!(f, "nieprawidłowy typ pliku: {what}"),
            SecureError::TooLarge(what) => write!(f, "plik jest za duży: {what}"),
            SecureError::Io(what) => write!(f, "błąd wejścia/wyjścia: {what}"),
        }
    }
}

impl std::error::Error for SecureError {}

impl SecureError {
    pub fn is_missing(&self) -> bool {
        matches!(self, SecureError::Missing(_))
    }
}

/// Maksymalny rozmiar pliku konfiguracji/klucza, jaki czytamy do pamięci.
pub const MAX_SMALL_FILE: usize = 16 * 1024;

pub fn current_euid() -> u32 {
    unsafe { libc::geteuid() }
}

fn c_string(path: &Path) -> Result<CString, SecureError> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| SecureError::Io(format!("{}: NUL w ścieżce", path.display())))
}

fn map_io(path: &Path, err: std::io::Error) -> SecureError {
    match err.raw_os_error() {
        Some(libc::ENOENT) => SecureError::Missing(path.display().to_string()),
        Some(libc::ENOTDIR) => {
            SecureError::WrongType(format!("{}: nie jest katalogiem", path.display()))
        }
        Some(libc::EACCES) | Some(libc::EPERM) => {
            SecureError::Permission(format!("{}: {err}", path.display()))
        }
        Some(libc::ELOOP) => {
            SecureError::WrongType(format!("{}: dowiązanie symboliczne", path.display()))
        }
        _ => SecureError::Io(format!("{}: {err}", path.display())),
    }
}

fn map_io_name(name: &str, err: std::io::Error) -> SecureError {
    map_io(Path::new(name), err)
}

/// Otwiera katalog (albo plik, gdy `directory == false`) z `O_NOFOLLOW` i `O_CLOEXEC`.
pub fn open_nofollow(path: &Path, directory: bool) -> Result<File, SecureError> {
    let c = c_string(path)?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    let fd = unsafe { libc::open(c.as_ptr(), flags) };
    if fd < 0 {
        return Err(map_io(path, std::io::Error::last_os_error()));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Otwiera element względem katalogu (`openat` + `O_NOFOLLOW`).
pub fn openat_nofollow(parent: RawFd, name: &str, flags: i32) -> Result<File, SecureError> {
    let c = CString::new(name).map_err(|_| SecureError::Io("NUL w nazwie".to_owned()))?;
    let fd = unsafe {
        libc::openat(
            parent,
            c.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(map_io_name(name, std::io::Error::last_os_error()));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Sprawdza, że deskryptor wskazuje katalog należący do `expected_uid` i
/// niezapisywalny przez grupę/innych.
pub fn check_dir(file: &File, what: &str, expected_uid: Option<u32>) -> Result<(), SecureError> {
    let meta = file.metadata().map_err(|err| map_io_name(what, err))?;
    if !meta.is_dir() {
        return Err(SecureError::WrongType(what.to_owned()));
    }
    if let Some(uid) = expected_uid {
        if meta.uid() != uid {
            return Err(SecureError::Permission(format!(
                "{what}: właściciel {} zamiast {uid}",
                meta.uid()
            )));
        }
    }
    if meta.mode() & 0o022 != 0 {
        return Err(SecureError::Permission(format!(
            "{what}: katalog zapisywalny dla grupy/innych"
        )));
    }
    Ok(())
}

/// Sprawdza, że deskryptor wskazuje zwykły plik prywatny (`0600`-podobny,
/// bez praw dla grupy/innych i bez bitu wykonywania).
pub fn check_private_file(
    file: &File,
    what: &str,
    expected_uid: Option<u32>,
) -> Result<(), SecureError> {
    let meta = file.metadata().map_err(|err| map_io_name(what, err))?;
    if !meta.is_file() {
        return Err(SecureError::WrongType(what.to_owned()));
    }
    if let Some(uid) = expected_uid {
        if meta.uid() != uid {
            return Err(SecureError::Permission(format!(
                "{what}: właściciel {} zamiast {uid}",
                meta.uid()
            )));
        }
    }
    if meta.mode() & 0o177 != 0 {
        return Err(SecureError::Permission(format!(
            "{what}: uprawnienia {:o} (oczekiwano 0600)",
            meta.mode() & 0o777
        )));
    }
    Ok(())
}

/// Sprawdza, że deskryptor wskazuje zwykły plik należący do jednego z
/// dozwolonych użytkowników i niezapisywalny przez grupę/innych.
pub fn check_public_file(file: &File, what: &str, allowed_uids: &[u32]) -> Result<(), SecureError> {
    let meta = file.metadata().map_err(|err| map_io_name(what, err))?;
    if !meta.is_file() {
        return Err(SecureError::WrongType(what.to_owned()));
    }
    if !allowed_uids.is_empty() && !allowed_uids.contains(&meta.uid()) {
        return Err(SecureError::Permission(format!(
            "{what}: właściciel {} nie jest dozwolony",
            meta.uid()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(SecureError::Permission(format!(
            "{what}: plik zapisywalny dla grupy/innych"
        )));
    }
    Ok(())
}

/// Czyta plik tekstowy z twardym limitem rozmiaru (liczonym z `fstat` i
/// dodatkowo z liczby przeczytanych bajtów).
pub fn read_limited(file: &mut File, what: &str, max_len: usize) -> Result<String, SecureError> {
    let len = file.metadata().map_err(|err| map_io_name(what, err))?.len();
    if len > max_len as u64 {
        return Err(SecureError::TooLarge(format!(
            "{what}: {len} > {max_len} bajtów"
        )));
    }
    let mut buf = String::new();
    file.take(max_len as u64 + 1)
        .read_to_string(&mut buf)
        .map_err(|err| map_io_name(what, err))?;
    if buf.len() > max_len {
        return Err(SecureError::TooLarge(format!(
            "{what}: ponad {max_len} bajtów"
        )));
    }
    Ok(buf)
}

/// Czyta zwykły plik (np. klucz publiczny) bez podążania za dowiązaniami.
pub fn read_regular_file(
    path: &Path,
    allowed_uids: &[u32],
    max_len: usize,
) -> Result<String, SecureError> {
    let mut file = open_nofollow(path, false)?;
    let what = path.display().to_string();
    check_public_file(&file, &what, allowed_uids)?;
    read_limited(&mut file, &what, max_len)
}

/// Bezpiecznie czyta prywatny plik użytkownika w podanej ścieżce względem
/// katalogu domowego (każdy katalog sprawdzany: właściciel i brak zapisu dla
/// grupy/innych; plik: właściciel i tryb `0600`).
pub fn read_private_file_in_home(
    home: &Path,
    components: &[&str],
    expected_uid: Option<u32>,
    max_len: usize,
) -> Result<String, SecureError> {
    if components.is_empty() {
        return Err(SecureError::Io("pusta ścieżka względna".to_owned()));
    }
    let mut dir = open_nofollow(home, true)?;
    check_dir(&dir, &home.display().to_string(), expected_uid)?;
    for component in &components[..components.len() - 1] {
        let next = openat_nofollow(
            dir.as_raw_fd(),
            component,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )?;
        check_dir(&next, component, expected_uid)?;
        dir = next;
    }
    let last = components[components.len() - 1];
    let mut file = openat_nofollow(dir.as_raw_fd(), last, libc::O_RDONLY | libc::O_CLOEXEC)?;
    check_private_file(&file, last, expected_uid)?;
    read_limited(&mut file, last, max_len)
}

/// Tworzy nowy plik w istniejącym katalogu (deskryptor `dir_fd`) z `O_EXCL` i
/// `O_NOFOLLOW`, zapisuje treść i wywołuje `fsync`.
pub fn write_new_file_at(
    dir_fd: RawFd,
    name: &str,
    text: &str,
    mode: u32,
) -> Result<(), SecureError> {
    let c = CString::new(name).map_err(|_| SecureError::Io("NUL w nazwie".to_owned()))?;
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(libc::EEXIST) => SecureError::Permission(format!("{name}: plik już istnieje")),
            _ => map_io_name(name, err),
        });
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(text.as_bytes())
        .map_err(|err| map_io_name(name, err))?;
    file.sync_all().map_err(|err| map_io_name(name, err))?;
    Ok(())
}

/// Tworzy nowy plik w katalogu `path` bezpiecznie (po otwarciu katalogu z
/// `O_NOFOLLOW`).
pub fn write_new_file_in_dir(
    dir: &Path,
    name: &str,
    text: &str,
    mode: u32,
) -> Result<(), SecureError> {
    let dir_file = open_nofollow(dir, true)?;
    check_dir(&dir_file, &dir.display().to_string(), None)?;
    write_new_file_at(dir_file.as_raw_fd(), name, text, mode)
}

/// Bezpiecznie usuwa plik z katalogu (bez podążania za dowiązaniami końcowymi;
/// `unlinkat` nie otwiera pliku, więc usuwa samą nazwę).
pub fn remove_file_in_dir(dir: &Path, name: &str) -> Result<(), SecureError> {
    let dir_file = open_nofollow(dir, true)?;
    let c = CString::new(name).map_err(|_| SecureError::Io("NUL w nazwie".to_owned()))?;
    let rc = unsafe { libc::unlinkat(dir_file.as_raw_fd(), c.as_ptr(), 0) };
    if rc < 0 {
        return Err(map_io_name(name, std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Losowe bajty z `getrandom(2)` (bez odczytu z użytkownika i bez zależności).
pub fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr() as *mut libc::c_void,
                buf.len() - filled,
                0,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("getrandom: {err}"));
        }
        if n == 0 {
            return Err("getrandom: 0 bajtów".to_owned());
        }
        filled += n as usize;
    }
    Ok(())
}

pub fn random_bytes(count: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; count];
    fill_random(&mut buf)?;
    Ok(buf)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len * 2 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn hex_bytes(value: &str, len: usize) -> Option<Vec<u8>> {
    if !valid_hex(value, len) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(len);
    for pair in bytes.chunks_exact(2) {
        let text = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(text, 16).ok()?);
    }
    Some(out)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "luna-secure-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn random_hex_and_hex_bytes_round_trip() {
        let bytes = random_bytes(16).unwrap();
        assert_eq!(bytes.len(), 16);
        let text = hex(&bytes);
        assert!(valid_hex(&text, 16));
        assert_eq!(hex_bytes(&text, 16).unwrap(), bytes);
        assert!(hex_bytes("zz", 1).is_none());
        assert!(hex_bytes("00", 2).is_none());
        assert!(constant_time_eq(&bytes, &bytes));
        assert!(!constant_time_eq(&bytes, &bytes[..15]));
    }

    #[test]
    fn private_file_in_home_checks_directories_and_file_permissions() {
        let home = temp_dir("home");
        let config_dir = home.join(".config").join("luna");
        fs::create_dir_all(&config_dir).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(home.join(".config"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let path = config_dir.join("test.conf");
        fs::write(&path, "seed = ok\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let uid = fs::metadata(&path).unwrap().uid();

        let text = read_private_file_in_home(
            &home,
            &[".config", "luna", "test.conf"],
            Some(uid),
            MAX_SMALL_FILE,
        )
        .expect("poprawny plik");
        assert_eq!(text, "seed = ok\n");

        // Zbyt szerokie uprawnienia pliku są odrzucane.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let err = read_private_file_in_home(
            &home,
            &[".config", "luna", "test.conf"],
            Some(uid),
            MAX_SMALL_FILE,
        )
        .unwrap_err();
        assert!(matches!(err, SecureError::Permission(_)), "{err:?}");

        // Katalog nadrzędny zapisywalny dla grupy jest odrzucany.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(home.join(".config"), fs::Permissions::from_mode(0o775)).unwrap();
        let err = read_private_file_in_home(
            &home,
            &[".config", "luna", "test.conf"],
            Some(uid),
            MAX_SMALL_FILE,
        )
        .unwrap_err();
        assert!(matches!(err, SecureError::Permission(_)), "{err:?}");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn symlinked_config_and_too_large_file_are_rejected() {
        let home = temp_dir("symlink");
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(home.join(".config"), fs::Permissions::from_mode(0o755)).unwrap();
        let target = home.join("target");
        fs::write(&target, "dane").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let uid = fs::metadata(&target).unwrap().uid();
        symlink(&target, home.join(".config").join("luna")).unwrap();
        let err = read_private_file_in_home(
            &home,
            &[".config", "luna", "test.conf"],
            Some(uid),
            MAX_SMALL_FILE,
        )
        .unwrap_err();
        assert!(matches!(err, SecureError::WrongType(_)), "{err:?}");

        // Zbyt duży plik jest odrzucany jeszcze przed odczytem.
        let dir = temp_dir("large");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let big = dir.join("big");
        fs::write(&big, vec![b'x'; 128]).unwrap();
        fs::set_permissions(&big, fs::Permissions::from_mode(0o600)).unwrap();
        let mut file = open_nofollow(&big, false).unwrap();
        let err = read_limited(&mut file, "big", 64).unwrap_err();
        assert!(matches!(err, SecureError::TooLarge(_)), "{err:?}");
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_new_file_refuses_overwrite_and_symlink() {
        let dir = temp_dir("write");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        write_new_file_in_dir(&dir, "key.key", "treść", 0o600).unwrap();
        assert!(write_new_file_in_dir(&dir, "key.key", "inna", 0o600).is_err());
        let other = dir.join("other");
        fs::write(&other, "x").unwrap();
        symlink(&other, dir.join("link.key")).unwrap();
        assert!(write_new_file_in_dir(&dir, "link.key", "treść", 0o600).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
