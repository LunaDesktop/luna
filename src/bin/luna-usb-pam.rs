//! `luna-usb-pam` — pomocnik PAM do logowania kluczem USB Luny.
//!
//! W konfiguracji `/etc/pam.d/greetd` (root-owned):
//!
//! ```text
//! auth sufficient pam_exec.so quiet /usr/local/lib/luna/luna-usb-pam
//! ```
//!
//! Pomocnik czyta `PAM_USER` (ustawiane przez PAM), rozwiązuje konto przez NSS
//! (`getpwnam_r`), bezpiecznie czyta rejestr `~/.config/luna/usb-keys.conf`,
//! klucz instalacji z `/var/lib/luna` i weryfikuje klucz V3 na zamontowanych
//! nośnikach wymiennych (podpis Ed25519 + AES-256-GCM + skrót sekretu).
//! Kod 0 = PAM akceptuje bez hasła; kod 1 = brak akceptacji, PAM przechodzi do
//! `pam_unix` (hasło). Błąd nigdy nie oznacza sukcesu.
//!
//! Opcje `--home`, `--installation-dir`, `--mount` służą wyłącznie testom
//! integracyjnym i są **odrzucane, gdy pomocnik działa jako root** — produkcyjny
//! PAM nie przekazuje żadnych argumentów, a proces nie ufa zmiennym środowiskowym
//! użytkownika.

use std::path::PathBuf;
use std::process::ExitCode;

fn fail() -> ExitCode {
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let euid = unsafe { libc::geteuid() };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if euid == 0 && !args.is_empty() {
        // W trybie uprzywilejowanym nie przyjmujemy żadnych opcji.
        return fail();
    }
    let mut home: Option<PathBuf> = None;
    let mut installation: Option<PathBuf> = None;
    let mut mounts: Vec<PathBuf> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let Some(value) = args.get(index + 1) else {
            return fail();
        };
        match flag {
            "--home" => home = Some(PathBuf::from(value)),
            "--installation-dir" => installation = Some(PathBuf::from(value)),
            "--mount" => mounts.push(PathBuf::from(value)),
            _ => return fail(),
        }
        index += 2;
    }
    let login = match std::env::var("PAM_USER") {
        Ok(value) if !value.trim().is_empty() => value.trim().to_owned(),
        _ => return fail(),
    };
    let mounts_override = (!mounts.is_empty()).then_some(mounts.as_slice());
    let matched = luna::usb_key::pam_authorize(
        &login,
        home.as_deref(),
        installation.as_deref(),
        mounts_override,
    );
    if matched.is_some() {
        ExitCode::SUCCESS
    } else {
        fail()
    }
}
