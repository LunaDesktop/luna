//! `luna-usb-mount` — pomocnik roota do automatycznego montowania nośników USB.
//!
//! Uruchamiany przez udev/systemd przy podłączeniu i odłączeniu nośnika USB:
//!
//! ```text
//! luna-usb-mount attach sdb1   # zamontuj /dev/sdb1 w /run/luna/usb-keys/sdb1
//! luna-usb-mount detach sdb1   # odmontuj /run/luna/usb-keys/sdb1
//! ```
//!
//! - Działa **wyłącznie jako root**.
//! - Montuje tylko urządzenia blokowe potwierdzone jako wymienne przez
//!   `DeviceScanner` (`/sys/class/block`), z opcjami `nosuid,nodev,noexec`.
//! - Nie montuje drugi raz urządzenia, które jest już zamontowane (np. przez
//!   udisks w `/run/media/...`).
//! - `detach` odmontowuje wyłącznie własny punkt montowania
//!   `/run/luna/usb-keys/<device>` — nie rusza montowań w `/run/media`.
//! - Nie używa powłoki ani `PATH` użytkownika; `mount`/`umount` są rozwiązywane
//!   przez `libluna_services::trusted`.

use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("luna-usb-mount: {err}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some("help" | "-h" | "--help") = args.first().map(String::as_str) {
        print_help();
        return Ok(());
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err("luna-usb-mount musi działać jako administrator (root)".to_owned());
    }
    match args.as_slice() {
        [command, device] if command == "attach" => {
            let mount = luna::usb_key::DeviceScanner::auto_mount(device)?;
            println!("{}", mount.display());
            Ok(())
        }
        [command, device] if command == "detach" => {
            luna::usb_key::DeviceScanner::auto_detach(device)
        }
        _ => Err("użycie: luna-usb-mount attach <device> | detach <device>".to_owned()),
    }
}

fn print_help() {
    println!(
        "luna-usb-mount — automatyczne montowanie nośników USB (wymaga roota)\n\n\
         Użycie:\n  \
           luna-usb-mount attach <device>   # np. sdb1, nvme0n1p1\n  \
           luna-usb-mount detach <device>\n\n\
         Nośnik jest montowany w {} z opcjami nosuid,nodev,noexec.\n\
         Urządzenia wewnętrzne i już zamontowane są pomijane.",
        luna::usb_key::device::AUTO_MOUNT_ROOT
    );
}
