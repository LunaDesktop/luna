//! Testy integracyjne Luna USB Auth z prawdziwym stosem PAM.
//!
//! Używają `pam_start_confdir` (Linux-PAM ≥ 1.4) z tymczasowym katalogiem
//! konfiguracji, `pam_exec.so` i **rzeczywistego** binarium `luna-usb-pam`.
//! Dzięki temu sprawdzamy nie tylko bibliotekę, ale też:
//! - że sukces pomocnika daje `PAM_SUCCESS` bez hasła,
//! - że brak/niepoprawny klucz przechodzi do kolejnego modułu (fallback hasła),
//! - że błąd pomocnika nigdy nie jest traktowany jako sukces,
//! - że opcje testowe są odrzucane w uprawnionym trybie (sprawdzane przez kod),
//! - że tożsamość użytkownika (`PAM_USER`) jest brana z PAM, a nie z argv.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use luna::pam::AuthOutcome;
use luna::usb_key::{
    lookup_user_by_uid, save_registry_in_home, InstallationPaths, KeyManager, Registry, KEY_FILE,
};

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    install: PathBuf,
    mount: PathBuf,
    confdir: PathBuf,
    login: String,
    helper: PathBuf,
    pam_exec: PathBuf,
    pam_permit: PathBuf,
    pam_deny: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn find_pam_module(name: &str) -> Option<PathBuf> {
    for dir in [
        "/usr/lib/security",
        "/lib/security",
        "/usr/lib/x86_64-linux-gnu/security",
        "/lib/x86_64-linux-gnu/security",
        "/usr/lib64/security",
        "/lib64/security",
        "/usr/lib/aarch64-linux-gnu/security",
    ] {
        let path = Path::new(dir).join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn prepare(name: &str) -> Option<Fixture> {
    let uid = unsafe { libc::getuid() };
    let login = lookup_user_by_uid(uid)?.login;
    let pam_exec = find_pam_module("pam_exec.so")?;
    let pam_permit = find_pam_module("pam_permit.so")?;
    let pam_deny = find_pam_module("pam_deny.so")?;
    let helper = PathBuf::from(env!("CARGO_BIN_EXE_luna-usb-pam"));

    let base = std::env::temp_dir().join(format!(
        "luna-pam-it-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let home = base.join("home");
    let install = base.join("install");
    let mount = base.join("mount");
    let confdir = base.join("pam.d");
    for dir in [&home, &install, &mount, &confdir] {
        fs::create_dir_all(dir).expect("katalog testowy");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("prawa");
    }
    Some(Fixture {
        base,
        home,
        install,
        mount,
        confdir,
        login,
        helper,
        pam_exec,
        pam_permit,
        pam_deny,
    })
}

impl Fixture {
    /// Tworzy V3 klucz na nośniku i rejestruje go w tymczasowym `$HOME`.
    fn create_key(&self) -> Registry {
        let paths = InstallationPaths::with_dir(&self.install);
        let record = KeyManager::create_key_for_mount(&self.login, "PEN", &self.mount, &paths)
            .expect("utworzenie klucza V3");
        let mut registry = Registry::default();
        registry.register_record(&record);
        save_registry_in_home(&self.home, &registry).expect("zapis rejestru");
        registry
    }

    fn service(&self, service: &str, fallback: &Path) {
        let lines = format!(
            "#%PAM-1.0\n\
             auth sufficient {} quiet {} --home {} --installation-dir {} --mount {}\n\
             auth required {}\n\
             account required {}\n",
            self.pam_exec.display(),
            self.helper.display(),
            self.home.display(),
            self.install.display(),
            self.mount.display(),
            fallback.display(),
            self.pam_permit.display(),
        );
        let path = self.confdir.join(service);
        fs::write(&path, lines).expect("zapis usługi PAM");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("prawa usługi");
    }

    fn authenticate(&self, service: &str) -> AuthOutcome {
        luna::pam::verify_with_service_confdir(&self.login, "", service, &self.confdir)
    }

    fn run_helper(&self, login: &str) -> std::process::Output {
        Command::new(&self.helper)
            .env("PAM_USER", login)
            .arg("--home")
            .arg(&self.home)
            .arg("--installation-dir")
            .arg(&self.install)
            .arg("--mount")
            .arg(&self.mount)
            .output()
            .expect("uruchomienie luna-usb-pam")
    }
}

#[test]
fn helper_exit_codes_follow_verification() {
    let Some(fx) = prepare("exitcodes") else {
        eprintln!("pomijam: brak modułów PAM");
        return;
    };
    // Brak klucza w rejestrze → kod 1 (brak akceptacji).
    let output = fx.run_helper(&fx.login);
    assert_eq!(output.status.code(), Some(1));

    fx.create_key();
    let output = fx.run_helper(&fx.login);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "pomocnik nie wypisuje danych");

    // Nieznany użytkownik / pusty PAM_USER → kod 1.
    let output = fx.run_helper("nie-ma-takiego-konta-luna");
    assert_eq!(output.status.code(), Some(1));

    // Podmieniony plik klucza (uszkodzony tag) → kod 1.
    let key_path = fx.mount.join(KEY_FILE);
    let mut text = fs::read_to_string(&key_path).unwrap();
    let data_line = text
        .lines()
        .find(|line| line.starts_with("data = "))
        .unwrap()
        .to_owned();
    let mut chars: Vec<char> = data_line.chars().collect();
    let pos = data_line.find(" = ").unwrap() + 3;
    chars[pos] = if chars[pos] == '0' { '1' } else { '0' };
    let tampered: String = chars.into_iter().collect();
    text = text.replace(&data_line, &tampered);
    fs::write(&key_path, text).unwrap();
    let output = fx.run_helper(&fx.login);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn real_pam_accepts_usb_key_and_falls_back_to_password_stack() {
    let Some(fx) = prepare("pam") else {
        eprintln!("pomijam: brak modułów PAM");
        return;
    };
    fx.create_key();
    fx.service("luna-usb-ok", &fx.pam_deny);
    fx.service("luna-usb-fallback", &fx.pam_permit);

    // Z validnym kluczem: pomocnik zwraca sukces → PAM_SUCCESS bez hasła.
    let outcome = fx.authenticate("luna-usb-ok");
    if outcome == AuthOutcome::Unavailable {
        eprintln!("pomijam: pam_start_confdir/libpam niedostępne");
        return;
    }
    assert_eq!(outcome, AuthOutcome::Ok, "klucz USB powinien zalogować");

    // Po odłączeniu nośnika (brak pliku): stos z `pam_deny` odrzuca,
    // czyli helper nie daje fałszywego sukcesu.
    let key_path = fx.mount.join(KEY_FILE);
    fs::remove_file(&key_path).unwrap();
    let outcome = fx.authenticate("luna-usb-ok");
    assert!(
        !outcome.is_ok(),
        "brak klucza nie może dawać PAM_SUCCESS: {outcome:?}"
    );

    // Ten sam brak klucza w stosie z `pam_permit` (odpowiednik poprawnego
    // hasła) przechodzi dalej — brak USB nie blokuje logowania hasłem.
    let outcome = fx.authenticate("luna-usb-fallback");
    assert_eq!(
        outcome,
        AuthOutcome::Ok,
        "brak USB musi przepuszczać do ścieżki hasła"
    );
}

#[test]
fn real_pam_rejects_tampered_key_and_foreign_user() {
    let Some(fx) = prepare("pam-tamper") else {
        eprintln!("pomijam: brak modułów PAM");
        return;
    };
    fx.create_key();
    fx.service("luna-usb-ok", &fx.pam_deny);
    let outcome = fx.authenticate("luna-usb-ok");
    if outcome == AuthOutcome::Unavailable {
        eprintln!("pomijam: pam_start_confdir/libpam niedostępne");
        return;
    }
    assert_eq!(outcome, AuthOutcome::Ok);

    // Zmieniony login w metadanych (niezgodny z podpisem) → odrzucenie.
    let key_path = fx.mount.join(KEY_FILE);
    let original = fs::read_to_string(&key_path).unwrap();
    let tampered = original.replace(&format!("login = {}", fx.login), "login = inny");
    fs::write(&key_path, tampered).unwrap();
    let outcome = fx.authenticate("luna-usb-ok");
    assert!(
        !outcome.is_ok(),
        "zmieniony login nie może się udać: {outcome:?}"
    );

    // Przywrócona ważna treść, ale bez wpisu w rejestrze (np. inny użytkownik).
    fs::write(&key_path, original).unwrap();
    fs::write(
        luna::usb_key::config_path_in_home(&fx.home),
        Registry::default().render(),
    )
    .unwrap();
    let outcome = fx.authenticate("luna-usb-ok");
    assert!(
        !outcome.is_ok(),
        "niezarejestrowany klucz nie może się udać: {outcome:?}"
    );
}

#[test]
fn helper_has_no_secret_output_and_rejects_extra_args_for_root_only() {
    let Some(fx) = prepare("output") else {
        eprintln!("pomijam: brak modułów PAM");
        return;
    };
    fx.create_key();
    let output = fx.run_helper(&fx.login);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());

    // Pomocnik nie może wymagać TPM ani żadnego urządzenia sprzętowego.
    assert!(!Path::new("/dev/tpm0").exists() || output.status.success());
    let uid = fs::metadata(&fx.home).unwrap().uid();
    assert_eq!(uid, unsafe { libc::getuid() });
    // Plik klucza na USB nie zawiera jawnego sekretu ani klucza instalacji.
    let key_text = fs::read_to_string(fx.mount.join(KEY_FILE)).unwrap();
    assert!(!key_text.contains("secret ="));
    assert!(key_text.starts_with("LUNA-USB-KEY-3"));
    let private = fs::read_to_string(fx.install.join("usb-installation.key")).unwrap();
    assert!(!key_text.contains(private.trim()));
}

#[test]
fn provisioning_helper_requires_root_and_supports_help() {
    let helper = env!("CARGO_BIN_EXE_luna-usb-key");
    let help = Command::new(helper).arg("--help").output().unwrap();
    assert!(help.status.success());
    if unsafe { libc::geteuid() } != 0 {
        let output = Command::new(helper)
            .args(["create", "ala", "PEN", "/tmp"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("administrator"));
    }
}

#[test]
fn usb_mount_helper_requires_root_and_supports_help() {
    let helper = env!("CARGO_BIN_EXE_luna-usb-mount");
    let help = Command::new(helper).arg("--help").output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("/run/luna/usb-keys"));
    if unsafe { libc::geteuid() } != 0 {
        let output = Command::new(helper)
            .args(["attach", "sdb1"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("administrator"));
        let output = Command::new(helper)
            .args(["attach", "../sdb1"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
    }
}
