//! `KeyManager` — generowanie, rejestracja, usuwanie i tworzenie kluczy na
//! nośniku, oraz identyfikacja użytkownika przez NSS (`getpwnam_r`).

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

use super::device::DeviceScanner;
use super::format::{
    generate_key, inspect_key_file, read_key_file, render_v3, validate_login, KeyFileKind, UsbKey,
    KEY_FORMAT_V3,
};
use super::installation::{InstallationKeyProvider, InstallationPaths};
use super::registry::{load_registry_in_home, save_registry_in_home, RegisteredKey};
use super::secure;

/// Konto rozpoznane przez NSS (`getpwnam_r`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub login: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

/// Rozwiązuje login przez NSS (`getpwnam_r`) — nie czyta bezpośrednio
/// `/etc/passwd`, więc działa też z LDAP/SSSD/systemd-homed.
pub fn lookup_user(login: &str) -> Option<UserInfo> {
    if login.is_empty() || login.contains(['\0', '\n', '\r']) {
        return None;
    }
    let c_login = CString::new(login).ok()?;
    let hint = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buf_len = if hint > 0 && hint <= 64 * 1024 {
        hint as usize
    } else {
        16 * 1024
    };
    loop {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as libc::c_char; buf_len];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwnam_r(
                c_login.as_ptr(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf_len < 128 * 1024 {
            buf_len *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let home = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_str().ok()?;
        let name = unsafe { CStr::from_ptr(pwd.pw_name) }.to_str().ok()?;
        if name != login || !home.starts_with('/') || home == "/" {
            return None;
        }
        return Some(UserInfo {
            login: name.to_owned(),
            uid: pwd.pw_uid,
            gid: pwd.pw_gid,
            home: PathBuf::from(home),
        });
    }
}

/// Rozwiązuje konto po UID przez NSS (`getpwuid_r`).
pub fn lookup_user_by_uid(uid: u32) -> Option<UserInfo> {
    let hint = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buf_len = if hint > 0 && hint <= 64 * 1024 {
        hint as usize
    } else {
        16 * 1024
    };
    loop {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as libc::c_char; buf_len];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::ERANGE && buf_len < 128 * 1024 {
            buf_len *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let home = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_str().ok()?;
        let name = unsafe { CStr::from_ptr(pwd.pw_name) }.to_str().ok()?;
        if name.is_empty() || !home.starts_with('/') || home == "/" {
            return None;
        }
        return Some(UserInfo {
            login: name.to_owned(),
            uid: pwd.pw_uid,
            gid: pwd.pw_gid,
            home: PathBuf::from(home),
        });
    }
}

/// Zarządzanie kluczami USB.
pub struct KeyManager;

impl KeyManager {
    pub fn generate_key(login: &str, label: &str) -> Result<UsbKey, String> {
        generate_key(login, label)
    }

    /// Tworzy nowy klucz V3 na podanym nośniku.
    ///
    /// Wywołujący (pomocnik roota) musi wcześniej zweryfikować, że `mount` jest
    /// wykrytym nośnikiem wymiennym — służy do tego [`Self::create_key_verified`].
    /// Funkcja sama w sobie tylko bezpiecznie zapisuje plik (bez nadpisywania i
    /// bez podążania za dowiązaniami).
    pub fn create_key_for_mount(
        login: &str,
        label: &str,
        mount: &Path,
        installation_paths: &InstallationPaths,
    ) -> Result<RegisteredKey, String> {
        validate_login(login)?;
        let key = generate_key(login, label)?;
        let provider = InstallationKeyProvider::new(installation_paths.clone());
        let installation = provider.load_or_create().map_err(|err| err.to_string())?;
        let text = render_v3(&key, &installation)?;
        DeviceScanner::write_new_key_file(mount, &text).map_err(|err| err.to_string())?;
        Ok(RegisteredKey {
            login: key.login,
            id: key.id,
            hash: key.hash,
            label: key.label,
            format: KEY_FORMAT_V3,
        })
    }

    /// Wariant dla pomocnika roota: wymaga, żeby `mount` był wykrytym,
    /// zamontowanym nośnikiem wymiennym.
    pub fn create_key_verified(
        login: &str,
        label: &str,
        mount: &Path,
        installation_paths: &InstallationPaths,
    ) -> Result<RegisteredKey, String> {
        if !DeviceScanner::is_removable_mount(mount) {
            return Err(format!(
                "{} nie jest zamontowanym nośnikiem wymiennym",
                mount.display()
            ));
        }
        Self::create_key_for_mount(login, label, mount, installation_paths)
    }

    /// Wszystkie wpisy rejestru konta (łącznie z legacy do wyświetlenia w UI).
    pub fn keys_for(login: &str) -> Vec<RegisteredKey> {
        Self::keys_for_checked(login).unwrap_or_default()
    }

    pub fn keys_for_checked(login: &str) -> Result<Vec<RegisteredKey>, String> {
        let user = lookup_user(login).ok_or_else(|| "Nie znaleziono konta w NSS".to_owned())?;
        let registry =
            load_registry_in_home(&user.home, Some(user.uid)).map_err(|err| err.to_string())?;
        Ok(registry.keys_for(login))
    }

    /// Czy konto ma aktywne (V3) klucze USB.
    pub fn has_keys_for(login: &str) -> bool {
        let Some(user) = lookup_user(login) else {
            return false;
        };
        load_registry_in_home(&user.home, Some(user.uid))
            .map(|registry| !registry.active_keys_for(login).is_empty())
            .unwrap_or(false)
    }

    /// Rejestruje klucz utworzony przez pomocnik roota w rejestrze użytkownika.
    pub fn register_key_for(login: &str, record: &RegisteredKey) -> Result<(), String> {
        if record.login != login {
            return Err("Klucz należy do innego konta".to_owned());
        }
        validate_login(login)?;
        let user = lookup_user(login).ok_or_else(|| "Nie znaleziono konta w NSS".to_owned())?;
        let mut registry =
            load_registry_in_home(&user.home, Some(user.uid)).map_err(|err| err.to_string())?;
        registry.register_record(record);
        save_registry_in_home(&user.home, &registry)
    }

    /// Usuwa wpis z rejestru oraz (jeśli podłączony) pasujący plik klucza z
    /// nośników. Nie wymaga roota — działa w sesji użytkownika.
    pub fn remove_key(login: &str, id: &str) -> Result<bool, String> {
        validate_login(login)?;
        let user = lookup_user(login).ok_or_else(|| "Nie znaleziono konta w NSS".to_owned())?;
        let mut registry =
            load_registry_in_home(&user.home, Some(user.uid)).map_err(|err| err.to_string())?;
        if !registry.remove(login, id) {
            return Ok(false);
        }
        save_registry_in_home(&user.home, &registry)?;
        for mount in DeviceScanner::removable_mounts() {
            let path = mount.join(super::KEY_FILE);
            let Ok(text) = read_key_file(&path) else {
                continue;
            };
            let info = inspect_key_file(&text);
            let matches = info.login.as_deref() == Some(login)
                && info.id.as_deref() == Some(id)
                && matches!(
                    info.kind,
                    KeyFileKind::Current | KeyFileKind::LegacyV1 | KeyFileKind::LegacyV2
                );
            if matches {
                if let Err(err) = secure::remove_file_in_dir(&mount, super::KEY_FILE) {
                    // Nie przerywamy usuwania rejestru z powodu odłączonego nośnika,
                    // ale błąd I/O inny niż brak pliku zgłaszamy.
                    if !err.is_missing() {
                        return Err(err.to_string());
                    }
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "luna-manager-{name}-{}-{}",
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
    fn lookup_user_uses_nss_and_rejects_invalid_names() {
        assert!(lookup_user("").is_none());
        assert!(lookup_user("nie-ma-takiego-konta-xyz").is_none());
        assert!(lookup_user("ala\nroot").is_none());
        if let Some(root) = lookup_user("root") {
            assert_eq!(root.uid, 0);
            assert!(root.home.starts_with("/"));
        }
    }

    #[test]
    fn creates_v3_key_file_and_refuses_overwrite() {
        let install_dir = temp_dir("install");
        let mount = temp_dir("mount");
        let paths = InstallationPaths::with_dir(&install_dir);
        let record = KeyManager::create_key_for_mount("ala", "PEN", &mount, &paths).unwrap();
        assert_eq!(record.login, "ala");
        assert_eq!(record.format, KEY_FORMAT_V3);
        assert!(mount.join(super::super::KEY_FILE).is_file());
        let text = fs::read_to_string(mount.join(super::super::KEY_FILE)).unwrap();
        assert!(text.starts_with("LUNA-USB-KEY-3"));

        // Drugie utworzenie na tym samym nośniku nie nadpisuje pliku.
        assert!(KeyManager::create_key_for_mount("ala", "PEN2", &mount, &paths).is_err());

        // Nieprawidłowy login jest odrzucany przed dotknięciem nośnika.
        assert!(KeyManager::create_key_for_mount("ala\nroot", "PEN", &mount, &paths).is_err());
        let _ = fs::remove_dir_all(&install_dir);
        let _ = fs::remove_dir_all(&mount);
    }
}
