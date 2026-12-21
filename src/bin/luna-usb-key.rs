//! `luna-usb-key` — pomocnik roota do tworzenia kluczy USB (V3).
//!
//! Uruchamiany przez Ustawienia Luny przez `sudo` po autoryzacji hasłem
//! administratora (lub ręcznie przez roota):
//!
//! ```text
//! luna-usb-key init                                  # utwórz klucz instalacji w /var/lib/luna
//! luna-usb-key create <login> <etykieta> <montowanie> # zapisz zaszyfrowany klucz V3 na nośniku
//! luna-usb-key public-key                            # wypisz klucz publiczny instalacji (hex)
//! ```
//!
//! - Działa **wyłącznie jako root**.
//! - `create` akceptuje tylko katalog będący zamontowanym nośnikiem wymiennym
//!   wykrytym przez `DeviceScanner` (porównanie skanonikalizowanej ścieżki).
//! - Plik klucza jest tworzony jako nowy (`O_CREAT|O_EXCL|O_NOFOLLOW`) — nigdy
//!   nie nadpisuje istniejącego pliku i nie podąża za dowiązaniami.
//! - Na stdout wypisuje jedną linię rejestru (`key = login|id|hash|label|3`) —
//!   bez sekretu. Sekret istnieje tylko w pamięci procesu i w zaszyfrowanym
//!   pliku na nośniku.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use luna::usb_key::{DeviceScanner, InstallationKeyProvider, InstallationPaths, KeyManager};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // Komunikaty błędów nie mogą zawierać sekretów (ich tu nie ma).
            eprintln!("luna-usb-key: {err}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("");
    match command {
        "help" | "-h" | "--help" => {
            print_help();
            return Ok(());
        }
        "public-key" => {
            let paths = InstallationPaths::system();
            let public = InstallationKeyProvider::new(paths)
                .load_public()
                .map_err(|err| err.to_string())?;
            println!("{}", public.to_hex());
            return Ok(());
        }
        _ => {}
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err("luna-usb-key musi działać jako administrator (sudo)".to_owned());
    }
    let paths = InstallationPaths::system();
    let provider = InstallationKeyProvider::new(paths.clone());
    match command {
        "init" => {
            provider.load_or_create().map_err(|err| err.to_string())?;
            let public = provider.load_public().map_err(|err| err.to_string())?;
            println!("{}", public.to_hex());
            Ok(())
        }
        "create" => {
            if args.len() != 4 {
                return Err(
                    "użycie: luna-usb-key create <login> <etykieta> <montowanie>".to_owned(),
                );
            }
            let login = &args[1];
            let label = &args[2];
            let requested = PathBuf::from(&args[3]);
            let mount = resolve_removable_mount(&requested)?;
            let record = KeyManager::create_key_verified(login, label, &mount, &paths)?;
            println!("{}", record.render_line());
            Ok(())
        }
        other => Err(format!(
            "nieznane polecenie {other:?} (użyj: init, create, public-key, help)"
        )),
    }
}

fn resolve_removable_mount(requested: &Path) -> Result<PathBuf, String> {
    if requested.as_os_str().is_empty() {
        return Err("brak ścieżki nośnika".to_owned());
    }
    let canonical = std::fs::canonicalize(requested)
        .map_err(|err| format!("{}: {err}", requested.display()))?;
    for mount in DeviceScanner::removable_mounts() {
        let Ok(candidate) = std::fs::canonicalize(&mount) else {
            continue;
        };
        if candidate == canonical {
            return Ok(mount);
        }
    }
    Err(format!(
        "{} nie jest zamontowanym nośnikiem wymiennym",
        requested.display()
    ))
}

fn print_help() {
    println!(
        "luna-usb-key — klucze USB Luny (wymaga roota dla init/create)\n\n\
         Użycie:\n  \
           luna-usb-key init\n  \
           luna-usb-key create <login> <etykieta> <montowanie>\n  \
           luna-usb-key public-key\n\n\
         Klucz instalacji jest przechowywany w {} ({} i {}) i tworzony\n\
         automatycznie przy pierwszym użyciu.",
        luna::usb_key::installation::INSTALLATION_DIR,
        luna::usb_key::installation::PRIVATE_FILE,
        luna::usb_key::installation::PUBLIC_FILE,
    );
}
