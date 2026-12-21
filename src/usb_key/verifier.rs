//! `KeyVerifier` — weryfikacja kluczy USB V3.
//!
//! Dwie ścieżki (jedna implementacja kryptografii i parsera):
//! - **publiczna** (ekran blokady, użytkownik): weryfikuje podpis Ed25519
//!   publicznym kluczem instalacji + wpis w rejestrze użytkownika; nie potrzebuje
//!   prywatnego klucza instalacji ani deszyfrowania sekretu.
//! - **PAM** (root): dodatkowo deszyfruje sekret AES-GCM kluczem instalacji i
//!   porównuje jego skrót z rejestrem. Wszelkie błędy = brak akceptacji
//!   (fail closed, przejście do hasła).
//!
//! Tylko format V3 jest akceptowany; V1/V2 są rozpoznawane jako legacy i
//! odrzucane.

use std::path::{Path, PathBuf};

use super::device::DeviceScanner;
use super::format::{
    open_v3, parse_v3, read_key_file, verify_file_signature, verify_file_signature_with,
};
use super::installation::{
    InstallationKey, InstallationKeyProvider, InstallationPaths, InstallationPublicKey,
};
use super::manager::lookup_user;
use super::registry::{load_registry_in_home, Registry};
use super::secure;
use super::KEY_FILE;

/// Znaleziony, zweryfikowany klucz na nośniku.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbKeyMatch {
    pub id: String,
    pub label: String,
    pub mount: PathBuf,
    pub path: PathBuf,
}

/// Weryfikacja kluczy USB.
pub struct KeyVerifier;

impl KeyVerifier {
    /// Weryfikuje plik V3 publicznym kluczem instalacji (ścieżka ekranu blokady).
    pub fn verify_public_file(
        path: &Path,
        mount: &Path,
        expected_login: &str,
        registry: &Registry,
        public: &InstallationPublicKey,
    ) -> Option<UsbKeyMatch> {
        let text = read_key_file(path).ok()?;
        let file = parse_v3(&text).ok()?;
        if file.login != expected_login {
            return None;
        }
        if !verify_file_signature_with(&file, public) {
            return None;
        }
        let record = registry.active_key(expected_login, &file.id)?;
        Some(UsbKeyMatch {
            id: file.id,
            label: record.label.clone(),
            mount: mount.to_path_buf(),
            path: path.to_path_buf(),
        })
    }

    /// Weryfikuje plik V3 kluczem instalacji (ścieżka PAM/roota): podpis,
    /// deszyfrowanie AES-GCM oraz zgodność skrótu sekretu z rejestrem.
    pub fn verify_pam_file(
        path: &Path,
        mount: &Path,
        expected_login: &str,
        registry: &Registry,
        installation: &InstallationKey,
    ) -> Option<UsbKeyMatch> {
        let text = read_key_file(path).ok()?;
        let file = parse_v3(&text).ok()?;
        if file.login != expected_login {
            return None;
        }
        if !verify_file_signature(&file, installation) {
            return None;
        }
        let key = open_v3(&file, installation).ok()?;
        let record = registry.active_key(expected_login, &key.id)?;
        if !secure::constant_time_eq(record.hash.as_bytes(), key.hash.as_bytes()) {
            return None;
        }
        Some(UsbKeyMatch {
            id: key.id,
            label: record.label.clone(),
            mount: mount.to_path_buf(),
            path: path.to_path_buf(),
        })
    }

    /// Szuka pierwszego pasującego klucza V3 na podanych katalogach (publicznie).
    pub fn public_verify_in_mounts(
        mounts: &[PathBuf],
        registry: &Registry,
        login: &str,
        public: &InstallationPublicKey,
    ) -> Option<UsbKeyMatch> {
        if registry.active_keys_for(login).is_empty() {
            return None;
        }
        for mount in mounts {
            let path = mount.join(KEY_FILE);
            if let Some(found) = Self::verify_public_file(&path, mount, login, registry, public) {
                return Some(found);
            }
        }
        None
    }

    /// Szuka pierwszego pasującego klucza V3 na podanych katalogach (PAM).
    pub fn pam_verify_in_mounts(
        mounts: &[PathBuf],
        registry: &Registry,
        login: &str,
        installation: &InstallationKey,
    ) -> Option<UsbKeyMatch> {
        if registry.active_keys_for(login).is_empty() {
            return None;
        }
        for mount in mounts {
            let path = mount.join(KEY_FILE);
            if let Some(found) = Self::verify_pam_file(&path, mount, login, registry, installation)
            {
                return Some(found);
            }
        }
        None
    }

    /// Ekran blokady (`luna-lock`): weryfikacja publiczna w sesji użytkownika.
    pub fn find_matching_key(login: &str) -> Option<UsbKeyMatch> {
        let user = lookup_user(login)?;
        let registry = load_registry_in_home(&user.home, Some(user.uid)).ok()?;
        if registry.active_keys_for(login).is_empty() {
            return None;
        }
        let public = InstallationKeyProvider::system().load_public().ok()?;
        let mounts = DeviceScanner::removable_mounts();
        Self::public_verify_in_mounts(&mounts, &registry, login, &public)
    }

    /// PAM: pełna weryfikacja (root) z opcjonalnymi ścieżkami testowymi.
    ///
    /// `home_override`, `installation_dir_override` i `mounts_override` są
    /// używane wyłącznie przez testy integracyjne (pomocnik `luna-usb-pam`
    /// odrzuca argumenty, gdy działa jako root).
    pub fn pam_authorize(
        login: &str,
        home_override: Option<&Path>,
        installation_dir_override: Option<&Path>,
        mounts_override: Option<&[PathBuf]>,
    ) -> Option<UsbKeyMatch> {
        let user = lookup_user(login)?;
        let home = home_override.unwrap_or(&user.home);
        let registry = load_registry_in_home(home, Some(user.uid)).ok()?;
        if registry.active_keys_for(login).is_empty() {
            return None;
        }
        let paths = installation_dir_override
            .map(InstallationPaths::with_dir)
            .unwrap_or_else(InstallationPaths::system);
        let installation = InstallationKeyProvider::new(paths).load().ok()?;
        let scanned;
        let mounts: &[PathBuf] = match mounts_override {
            Some(mounts) => mounts,
            None => {
                scanned = DeviceScanner::removable_mounts();
                &scanned
            }
        };
        Self::pam_verify_in_mounts(mounts, &registry, login, &installation)
    }
}

/// Pomocnicza funkcja diagnostyczna: sprawdza nagłówek pliku klucza na nośniku.
pub fn inspect_mount_key(mount: &Path) -> Option<super::format::KeyFileInfo> {
    let text = read_key_file(&mount.join(KEY_FILE)).ok()?;
    Some(super::format::inspect_key_file(&text))
}

/// Testy weryfikacji (publicznej i PAM) — bez zależności od prawdziwego PAM.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_key::format::{generate_key, render_v3};
    use crate::usb_key::installation::InstallationKeyProvider;
    use crate::usb_key::registry::save_registry_in_home;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    struct Fixture {
        install_dir: PathBuf,
        home: PathBuf,
        mount: PathBuf,
        login: String,
        uid: u32,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.install_dir);
            let _ = fs::remove_dir_all(&self.home);
            let _ = fs::remove_dir_all(&self.mount);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let base = std::env::temp_dir().join(format!(
            "luna-verify-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let install_dir = base.join("install");
        let home = base.join("home");
        let mount = base.join("mount");
        for dir in [&install_dir, &home, &mount] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let uid = fs::metadata(&home).unwrap().uid();
        let login = crate::usb_key::lookup_user_by_uid(uid)
            .map(|user| user.login)
            .expect("bieżące konto w NSS");
        Fixture {
            install_dir,
            home,
            mount,
            login,
            uid,
        }
    }

    impl Fixture {
        fn paths(&self) -> InstallationPaths {
            InstallationPaths::with_dir(&self.install_dir)
        }

        fn create_registered_key(&self) -> (crate::usb_key::UsbKey, Registry) {
            let provider = InstallationKeyProvider::new(self.paths());
            let installation = provider.load_or_create().unwrap();
            let key = generate_key(&self.login, "PEN").unwrap();
            let text = render_v3(&key, &installation).unwrap();
            fs::write(self.mount.join(KEY_FILE), text).unwrap();
            let mut registry = Registry::default();
            registry.register(&key);
            save_registry_in_home(&self.home, &registry).unwrap();
            (key, registry)
        }
    }

    #[test]
    fn public_and_pam_verification_accept_valid_v3_key() {
        let fix = fixture("valid");
        let (key, registry) = fix.create_registered_key();
        let public = InstallationKeyProvider::new(fix.paths())
            .load_public()
            .unwrap();
        let path = fix.mount.join(KEY_FILE);

        let public_match =
            KeyVerifier::verify_public_file(&path, &fix.mount, &fix.login, &registry, &public)
                .expect("publiczny podpis");
        assert_eq!(public_match.id, key.id);
        assert_eq!(public_match.label, "PEN");

        let installation = InstallationKeyProvider::new(fix.paths()).load().unwrap();
        let pam_match =
            KeyVerifier::verify_pam_file(&path, &fix.mount, &fix.login, &registry, &installation)
                .expect("weryfikacja PAM");
        assert_eq!(pam_match.id, key.id);

        let pam = KeyVerifier::pam_authorize(
            &fix.login,
            Some(&fix.home),
            Some(&fix.install_dir),
            Some(std::slice::from_ref(&fix.mount)),
        );
        assert_eq!(pam.map(|m| m.id), Some(key.id));
        assert!(KeyVerifier::public_verify_in_mounts(
            std::slice::from_ref(&fix.mount),
            &registry,
            &fix.login,
            &public
        )
        .is_some());
    }

    #[test]
    fn copied_key_file_fails_on_another_installation() {
        let source = fixture("copy-src");
        let (key, registry) = source.create_registered_key();
        let copied = fs::read(source.mount.join(KEY_FILE)).unwrap();

        // Druga instalacja ma inny klucz instalacji (inny klucz publiczny i AES).
        let target = fixture("copy-dst");
        fs::write(target.mount.join(KEY_FILE), &copied).unwrap();
        // Rejestr skopiowany (ten sam login/id) — nadal nie wystarcza.
        save_registry_in_home(&target.home, &registry).unwrap();
        let target_provider = InstallationKeyProvider::new(target.paths());
        target_provider.load_or_create().unwrap();
        let target_public = target_provider.load_public().unwrap();
        assert!(KeyVerifier::verify_public_file(
            &target.mount.join(KEY_FILE),
            &target.mount,
            &target.login,
            &registry,
            &target_public
        )
        .is_none());
        let target_installation = InstallationKeyProvider::new(target.paths()).load().unwrap();
        assert!(KeyVerifier::verify_pam_file(
            &target.mount.join(KEY_FILE),
            &target.mount,
            &target.login,
            &registry,
            &target_installation
        )
        .is_none());
        assert!(KeyVerifier::pam_authorize(
            &target.login,
            Some(&target.home),
            Some(&target.install_dir),
            Some(std::slice::from_ref(&target.mount)),
        )
        .is_none());
        assert_eq!(key.id.len(), 16);
    }

    #[test]
    fn legacy_v1_v2_files_are_rejected_by_both_paths() {
        let fix = fixture("legacy");
        let provider = InstallationKeyProvider::new(fix.paths());
        let installation = provider.load_or_create().unwrap();
        let public = provider.load_public().unwrap();
        let key = generate_key(&fix.login, "OLD").unwrap();
        let mut registry = Registry::default();
        registry.register_record(&crate::usb_key::RegisteredKey {
            login: fix.login.clone(),
            id: key.id.clone(),
            hash: key.hash.clone(),
            label: key.label.clone(),
            format: 3,
        });
        save_registry_in_home(&fix.home, &registry).unwrap();

        let legacy_v1 = format!(
            "LUNA-USB-KEY-1\nlogin = {}\nid = {}\nsecret = {}\nlabel = OLD\n",
            fix.login, key.id, key.secret
        );
        fs::write(fix.mount.join(KEY_FILE), &legacy_v1).unwrap();
        assert!(KeyVerifier::verify_public_file(
            &fix.mount.join(KEY_FILE),
            &fix.mount,
            &fix.login,
            &registry,
            &public
        )
        .is_none());
        assert!(KeyVerifier::verify_pam_file(
            &fix.mount.join(KEY_FILE),
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_none());

        let legacy_v2 = format!(
            "LUNA-USB-KEY-2\nlogin = {}\nid = {}\nnonce = 00\ndata = {}\nmac = {}\n",
            fix.login,
            key.id,
            "00".repeat(32),
            "00".repeat(32)
        );
        fs::write(fix.mount.join(KEY_FILE), &legacy_v2).unwrap();
        assert!(KeyVerifier::verify_pam_file(
            &fix.mount.join(KEY_FILE),
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_none());
    }

    #[test]
    fn multiple_users_and_missing_or_broken_state_fail_closed() {
        let fix = fixture("multi");
        let (key, mut registry) = fix.create_registered_key();
        // Klucz innego użytkownika w tym samym rejestrze nie pasuje do `ala`.
        let other = generate_key("bob", "BOB").unwrap();
        registry.register(&other);
        save_registry_in_home(&fix.home, &registry).unwrap();
        let installation = InstallationKeyProvider::new(fix.paths()).load().unwrap();
        assert!(KeyVerifier::verify_pam_file(
            &fix.mount.join(KEY_FILE),
            &fix.mount,
            "bob",
            &registry,
            &installation
        )
        .is_none());
        assert!(KeyVerifier::verify_pam_file(
            &fix.mount.join(KEY_FILE),
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_some());

        // Brak USB (pusta lista nośników) → brak akceptacji.
        assert!(
            KeyVerifier::pam_verify_in_mounts(&[], &registry, &fix.login, &installation).is_none()
        );
        // Próba weryfikacji nieistniejącego pliku / odłączonego nośnika.
        assert!(KeyVerifier::verify_pam_file(
            &fix.mount.join("nie-ma"),
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_none());
        // Uszkodzony/usunięty klucz instalacji → brak akceptacji (fail closed).
        let broken_install = fix.install_dir.join("missing");
        assert!(KeyVerifier::pam_authorize(
            &fix.login,
            Some(&fix.home),
            Some(&broken_install),
            Some(std::slice::from_ref(&fix.mount)),
        )
        .is_none());
        // Brak konfiguracji instalacji (pusty katalog) też nie daje sukcesu.
        let empty_install = fix.install_dir.join("empty");
        fs::create_dir_all(&empty_install).unwrap();
        fs::set_permissions(&empty_install, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(KeyVerifier::pam_authorize(
            &fix.login,
            Some(&fix.home),
            Some(&empty_install),
            Some(std::slice::from_ref(&fix.mount)),
        )
        .is_none());

        // Zbyt szerokie prawa rejestru → PAM nie ufa konfiguracji.
        let config = crate::usb_key::registry::config_path_in_home(&fix.home);
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
        let installation = InstallationKeyProvider::new(fix.paths()).load().unwrap();
        let broken = load_registry_in_home(&fix.home, Some(fix.uid));
        assert!(broken.is_err());
        assert!(KeyVerifier::pam_authorize(
            &fix.login,
            Some(&fix.home),
            Some(&fix.install_dir),
            Some(std::slice::from_ref(&fix.mount)),
        )
        .is_none());
        assert_eq!(key.id.len(), 16);
        let _ = installation;
    }

    #[test]
    fn symlink_and_oversized_key_files_are_rejected() {
        use std::os::unix::fs::symlink;
        let fix = fixture("symlink");
        let (key, registry) = fix.create_registered_key();
        let public = InstallationKeyProvider::new(fix.paths())
            .load_public()
            .unwrap();
        let installation = InstallationKeyProvider::new(fix.paths()).load().unwrap();
        let key_path = fix.mount.join(KEY_FILE);
        let real = fix.mount.join("real.key");
        fs::rename(&key_path, &real).unwrap();
        symlink(&real, &key_path).unwrap();
        assert!(KeyVerifier::verify_public_file(
            &key_path, &fix.mount, &fix.login, &registry, &public
        )
        .is_none());
        assert!(KeyVerifier::verify_pam_file(
            &key_path,
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_none());

        fs::remove_file(&key_path).unwrap();
        fs::write(&key_path, "a".repeat(64 * 1024)).unwrap();
        assert!(KeyVerifier::verify_pam_file(
            &key_path,
            &fix.mount,
            &fix.login,
            &registry,
            &installation
        )
        .is_none());
        assert_eq!(key.id.len(), 16);
    }
}
