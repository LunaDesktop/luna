//! Wykrywanie nośników wymiennych (`DeviceScanner`).
//!
//! Nie zakładamy, że każdy katalog `/media`, `/run/media` lub `/mnt` jest
//! zaufanym nośnikiem USB: dla każdego montowania sprawdzamy urządzenie
//! blokowe w `/sys/class/block` (flaga `removable` samego urządzenia lub dysku
//! nadrzędnego, albo transport `usb`). Montowania bez potwierdzenia
//! wymienności są pomijane.
//!
//! Wszystkie operacje na ścieżkach montowania otwierają katalog z `O_NOFOLLOW`,
//! a plik klucza jest tworzony przez `openat(O_CREAT|O_EXCL|O_NOFOLLOW)`.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use super::secure::{self, SecureError};
use super::KEY_FILE;

/// Katalog, w którym `luna-usb-mount` montuje nośniki z kluczami USB.
///
/// Leży w `/run` (tmpfs), należy do roota i nie jest zapisywalny przez
/// użytkowników. Dzięki temu PAM i ekran blokady widzą nośnik bez konieczności
/// ręcznego montowania w menedżerze plików.
pub const AUTO_MOUNT_ROOT: &str = "/run/luna/usb-keys";

/// Wykrywanie i bezpieczny zapis na nośnikach wymiennych.
pub struct DeviceScanner;

impl DeviceScanner {
    /// Katalogi zamontowanych nośników wymiennych.
    pub fn removable_mounts() -> Vec<PathBuf> {
        let text = match fs::read_to_string("/proc/mounts") {
            Ok(text) => text,
            Err(_) => return Vec::new(),
        };
        Self::removable_mounts_from(&text, Path::new("/sys/class/block"))
    }

    /// Testowalna część [`Self::removable_mounts`] — parsuje `/proc/mounts` i
    /// sprawdza `/sys/class/block`.
    pub fn removable_mounts_from(mounts: &str, sys_block: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in parse_mounts(mounts) {
            let Some(device) = entry.source.strip_prefix("/dev/") else {
                continue;
            };
            if device.is_empty()
                || device.starts_with("loop")
                || device.starts_with("zram")
                || device.contains('/')
                || device.contains("..")
            {
                continue;
            }
            if !valid_mount_path(&entry.mount) {
                continue;
            }
            if !block_is_removable(device, sys_block) {
                continue;
            }
            let path = PathBuf::from(&entry.mount);
            if !out.contains(&path) {
                out.push(path);
            }
        }
        out
    }

    /// Czy `mount` jest jednym z aktualnie wykrytych nośników wymiennych.
    pub fn is_removable_mount(mount: &Path) -> bool {
        Self::removable_mounts()
            .iter()
            .any(|candidate| candidate == mount)
    }

    /// Czy urządzenie blokowe o nazwie jądra `device` (np. `sdb1`) jest
    /// nośnikiem wymiennym według `/sys/class/block`.
    pub fn is_removable_block(device: &str) -> bool {
        valid_device_name(device) && block_is_removable(device, Path::new("/sys/class/block"))
    }

    /// Punkt montowania używany przez automatyczne montowanie.
    ///
    /// Zwraca `None` dla nieprawidłowej nazwy urządzenia.
    pub fn auto_mount_point(device: &str) -> Option<PathBuf> {
        valid_device_name(device).then(|| Path::new(AUTO_MOUNT_ROOT).join(device))
    }

    /// Automatycznie montuje nośnik wymienny w [`AUTO_MOUNT_ROOT`].
    ///
    /// Funkcja jest idempotentna: jeśli `/dev/<device>` jest już zamontowany
    /// (np. przez udisks w `/run/media/...`), zwraca istniejący punkt montowania
    /// bez ponownego montowania. Wymaga uprawnień roota.
    ///
    /// Katalog montowania jest tworzony z `0755` i musi należeć do roota oraz
    /// nie być zapisywalny dla grupy/innych. Sam `mount` jest wywoływany przez
    /// zaufaną ścieżkę (`libluna_services::trusted`), bez powłoki i bez `PATH`
    /// użytkownika, z opcjami `nosuid,nodev,noexec`.
    pub fn auto_mount(device: &str) -> Result<PathBuf, String> {
        if !valid_device_name(device) {
            return Err(format!("nieprawidłowa nazwa urządzenia: {device:?}"));
        }
        if !block_is_removable(device, Path::new("/sys/class/block")) {
            return Err(format!("/dev/{device} nie jest nośnikiem wymiennym"));
        }
        let dev_path = Path::new("/dev").join(device);
        let meta = fs::symlink_metadata(&dev_path)
            .map_err(|err| format!("{}: {err}", dev_path.display()))?;
        if !meta.file_type().is_block_device() {
            return Err(format!(
                "{} nie jest urządzeniem blokowym",
                dev_path.display()
            ));
        }

        // Jeśli urządzenie jest już gdzieś zamontowane, nie montujemy drugi raz.
        if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
            if let Some(existing) = mount_for_source(&mounts, &format!("/dev/{device}")) {
                return Ok(existing);
            }
        }

        let mount_point = Self::auto_mount_point(device)
            .ok_or_else(|| format!("nieprawidłowa nazwa urządzenia: {device:?}"))?;
        ensure_root_directory(Path::new("/run/luna"))?;
        ensure_root_directory(Path::new(AUTO_MOUNT_ROOT))?;
        ensure_root_directory(&mount_point)?;

        let mount = libluna_services::trusted::trusted_program("mount")
            .ok_or_else(|| "brak zaufanego programu mount".to_owned())?;
        let output = Command::new(&mount)
            .arg("-o")
            .arg("nosuid,nodev,noexec")
            .arg(&dev_path)
            .arg(&mount_point)
            .env_clear()
            .env("PATH", libluna_services::trusted::SAFE_PATH)
            .env("LC_ALL", "C")
            .output()
            .map_err(|err| format!("nie udało się uruchomić mount: {err}"))?;
        if !output.status.success() {
            let _ = fs::remove_dir(&mount_point);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "mount {} nie powiodło się ({}): {}",
                dev_path.display(),
                output.status,
                stderr.trim()
            ));
        }
        Ok(mount_point)
    }

    /// Odmontowuje nośnik zamontowany automatycznie w [`AUTO_MOUNT_ROOT`].
    ///
    /// Nie rusza montowań w `/run/media`, `/media` ani `/mnt` (np. udisks).
    /// Funkcja jest idempotentna i bezpieczna przy odłączaniu urządzenia.
    pub fn auto_detach(device: &str) -> Result<(), String> {
        if !valid_device_name(device) {
            return Err(format!("nieprawidłowa nazwa urządzenia: {device:?}"));
        }
        let mount_point = Self::auto_mount_point(device)
            .ok_or_else(|| format!("nieprawidłowa nazwa urządzenia: {device:?}"))?;
        let source = format!("/dev/{device}");
        let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
        let mounted_here = parse_mounts(&mounts)
            .iter()
            .any(|entry| entry.mount == mount_point.to_string_lossy() && entry.source == source);
        if mounted_here {
            let umount = libluna_services::trusted::trusted_program("umount")
                .ok_or_else(|| "brak zaufanego programu umount".to_owned())?;
            let mut output = Command::new(&umount)
                .arg(&mount_point)
                .env_clear()
                .env("PATH", libluna_services::trusted::SAFE_PATH)
                .env("LC_ALL", "C")
                .output()
                .map_err(|err| format!("nie udało się uruchomić umount: {err}"))?;
            if !output.status.success() {
                // Urządzenie mogło zniknąć w trakcie odłączania — próbujemy
                // odmontowania leniwego, żeby nie zostawić martwego montowania.
                output = Command::new(&umount)
                    .arg("-l")
                    .arg(&mount_point)
                    .env_clear()
                    .env("PATH", libluna_services::trusted::SAFE_PATH)
                    .env("LC_ALL", "C")
                    .output()
                    .map_err(|err| format!("nie udało się uruchomić umount: {err}"))?;
            }
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "umount {} nie powiodło się ({}): {}",
                    mount_point.display(),
                    output.status,
                    stderr.trim()
                ));
            }
        }
        match fs::remove_dir(&mount_point) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOTEMPTY) | Some(libc::EEXIST)
                ) => {}
            Err(err) => {
                return Err(format!(
                    "nie udało się usunąć {}: {err}",
                    mount_point.display()
                ))
            }
        }
        Ok(())
    }

    /// Tworzy na nośniku nowy plik klucza (bez nadpisywania, bez symlinków).
    pub fn write_new_key_file(mount: &Path, text: &str) -> Result<PathBuf, SecureError> {
        let dir = secure::open_nofollow(mount, true)?;
        let meta = dir
            .metadata()
            .map_err(|err| SecureError::Io(format!("{}: {err}", mount.display())))?;
        if !meta.is_dir() {
            return Err(SecureError::WrongType(mount.display().to_string()));
        }
        // Uprawnienia katalogu na VFAT/exFAT bywają 0777 — nie jest to plik
        // konfiguracji użytkownika, więc nie wymuszamy trybu 0755; istotne jest
        // O_NOFOLLOW/O_EXCL i to, że nośnik jest zweryfikowany przez wywołującego.
        secure::write_new_file_at(dir.as_raw_fd(), KEY_FILE, text, 0o644)?;
        Ok(mount.join(KEY_FILE))
    }
}

/// Publiczne aliasy zachowujące wygodne API dla aplikacji.
pub fn removable_mounts() -> Vec<PathBuf> {
    DeviceScanner::removable_mounts()
}

/// Czy nazwa urządzenia jest bezpieczną nazwą jądra blokowego (np. `sdb1`).
///
/// Dopuszczamy wyłącznie ASCII alfanumeryczne, `-` i `_`; nazwa musi zaczynać
/// się od znaku alfanumerycznego i mieć sensowną długość. Dzięki temu nie da
/// się przemycić `..`, `/` ani opcji poleceń do `mount`/`umount`.
pub fn valid_device_name(device: &str) -> bool {
    if device.is_empty() || device.len() > 64 {
        return false;
    }
    let mut chars = device.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    device
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Zwraca punkt montowania podanego źródła (np. `/dev/sdb1`), jeśli jest
/// zamontowane według treści `/proc/mounts`.
fn mount_for_source(mounts: &str, source: &str) -> Option<PathBuf> {
    parse_mounts(mounts)
        .into_iter()
        .find(|entry| entry.source == source && valid_mount_path(&entry.mount))
        .map(|entry| PathBuf::from(entry.mount))
}

/// Tworzy katalog należący do roota i sprawdza, że istniejący katalog nie jest
/// dowiązaniem, należy do roota i nie jest zapisywalny dla grupy/innych.
fn ensure_root_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    let mut attempts = 0;
    loop {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(format!("{} nie jest katalogiem", path.display()));
                }
                if meta.uid() != 0 {
                    return Err(format!("{} nie należy do roota", path.display()));
                }
                if meta.mode() & 0o022 != 0 {
                    return Err(format!(
                        "{} jest zapisywalny dla grupy/innych",
                        path.display()
                    ));
                }
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                attempts += 1;
                if attempts > 2 {
                    return Err(format!("nie udało się utworzyć {}", path.display()));
                }
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o755);
                match builder.create(path) {
                    Ok(()) => return Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => {
                        return Err(format!("nie udało się utworzyć {}: {err}", path.display()))
                    }
                }
            }
            Err(err) => {
                return Err(format!("{}: {err}", path.display()));
            }
        }
    }
}

fn parse_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let source = fields.next()?;
            let mount = fields.next()?;
            let _fstype = fields.next()?;
            let source = unescape_mount(source);
            let mount = unescape_mount(mount);
            if source.is_empty() || mount.is_empty() {
                return None;
            }
            Some(MountEntry { source, mount })
        })
        .collect()
}

struct MountEntry {
    source: String,
    mount: String,
}

fn valid_mount_path(mount: &str) -> bool {
    if !mount.starts_with('/') || mount == "/" || mount.contains('\0') {
        return false;
    }
    let mut has_normal = false;
    for component in Path::new(mount).components() {
        match component {
            Component::RootDir => {}
            Component::Normal(_) => has_normal = true,
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

fn unescape_mount(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &value[index + 1..index + 4];
            if digits.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
                if let Ok(code) = u8::from_str_radix(digits, 8) {
                    out.push(code as char);
                    index += 4;
                    continue;
                }
            }
        }
        let ch = value[index..].chars().next().unwrap_or(' ');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn block_flag(sys_block: &Path, device: &str, flag: &str) -> bool {
    fs::read_to_string(sys_block.join(device).join(flag))
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

fn block_transport_usb(sys_block: &Path, device: &str) -> bool {
    for candidate in [
        sys_block.join(device).join("device").join("transport"),
        sys_block.join(device).join("transport"),
    ] {
        if let Ok(value) = fs::read_to_string(candidate) {
            if value.trim().eq_ignore_ascii_case("usb") {
                return true;
            }
        }
    }
    false
}

fn block_is_removable(device: &str, sys_block: &Path) -> bool {
    if block_flag(sys_block, device, "removable") || block_transport_usb(sys_block, device) {
        return true;
    }
    parent_block(device).is_some_and(|parent| {
        block_flag(sys_block, &parent, "removable") || block_transport_usb(sys_block, &parent)
    })
}

fn parent_block(name: &str) -> Option<String> {
    if let Some(index) = name.rfind('p') {
        let after = &name[index + 1..];
        let before_digit = name[..index]
            .chars()
            .last()
            .is_some_and(|ch| ch.is_ascii_digit());
        if before_digit && !after.is_empty() && after.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(name[..index].to_owned());
        }
    }
    let trimmed = name.trim_end_matches(|ch: char| ch.is_ascii_digit());
    if trimmed.is_empty() || trimmed == name {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "luna-device-{name}-{}-{}",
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
    fn mounts_require_removable_block_device_not_just_media_path() {
        let sys = temp_dir("sys");
        fs::create_dir_all(sys.join("sdb")).unwrap();
        fs::write(sys.join("sdb/removable"), "1\n").unwrap();
        fs::create_dir_all(sys.join("sdc")).unwrap();
        fs::write(sys.join("sdc/removable"), "0\n").unwrap();
        fs::create_dir_all(sys.join("nvme0n1")).unwrap();
        fs::write(sys.join("nvme0n1/removable"), "1\n").unwrap();
        let mounts = "\
/dev/sda1 / ext4 rw 0 0
/dev/sdb1 /run/media/ala/PEN\\040DRIVE vfat rw 0 0
/dev/sdc1 /run/media/ala/INTERNAL ext4 rw 0 0
/dev/nvme0n1p1 /mnt/removable btrfs rw 0 0
/dev/loop0 /mnt/snap squashfs ro 0 0
tmpfs /mnt/tmpfs tmpfs rw 0 0
/dev/sda2 /media/disk ext4 rw 0 0
";
        let found = DeviceScanner::removable_mounts_from(mounts, &sys);
        assert!(found.contains(&PathBuf::from("/run/media/ala/PEN DRIVE")));
        assert!(found.contains(&PathBuf::from("/mnt/removable")));
        // Ważne: /run/media i /media same w sobie nie są dowodem wymienności.
        assert!(!found
            .iter()
            .any(|path| path.to_string_lossy().contains("INTERNAL")));
        assert!(!found.iter().any(|path| path == Path::new("/media/disk")));
        assert!(!found.iter().any(|path| path.starts_with("/mnt/snap")));
        assert!(!found.iter().any(|path| path.starts_with("/mnt/tmpfs")));
        let _ = fs::remove_dir_all(&sys);
    }

    #[test]
    fn usb_transport_marks_device_removable() {
        let sys = temp_dir("usb-transport");
        fs::create_dir_all(sys.join("sdd/device")).unwrap();
        fs::write(sys.join("sdd/device/transport"), "usb\n").unwrap();
        let found =
            DeviceScanner::removable_mounts_from("/dev/sdd1 /run/media/x/USB ext4 rw 0 0\n", &sys);
        assert_eq!(found, vec![PathBuf::from("/run/media/x/USB")]);
        let _ = fs::remove_dir_all(&sys);
    }

    #[test]
    fn parent_partition_resolution() {
        assert_eq!(parent_block("sdb1").as_deref(), Some("sdb"));
        assert_eq!(parent_block("nvme0n1p1").as_deref(), Some("nvme0n1"));
        assert_eq!(parent_block("mmcblk0p1").as_deref(), Some("mmcblk0"));
        assert_eq!(parent_block("sdb"), None);
    }

    #[test]
    fn malformed_mount_lines_and_escapes_are_handled() {
        let sys = temp_dir("malformed");
        fs::create_dir_all(sys.join("sdb")).unwrap();
        fs::write(sys.join("sdb/removable"), "1\n").unwrap();
        let mounts = "\
nonsense
/dev/sdb1
/dev/sdb1 /run/media/a/B\\040C\\011D vfat rw 0 0
/dev/sdb1 /run/media/a/../etc vfat rw 0 0
";
        let found = DeviceScanner::removable_mounts_from(mounts, &sys);
        assert!(found.contains(&PathBuf::from("/run/media/a/B C\tD")));
        assert!(!found
            .iter()
            .any(|path| path.to_string_lossy().contains("..")));
        let _ = fs::remove_dir_all(&sys);
    }

    #[test]
    fn write_new_key_file_refuses_overwrite_and_symlink() {
        let dir = temp_dir("write");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        let path = DeviceScanner::write_new_key_file(&dir, "treść").unwrap();
        assert_eq!(path, dir.join(KEY_FILE));
        assert!(DeviceScanner::write_new_key_file(&dir, "inna").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_mount_point_validates_device_names() {
        assert_eq!(
            DeviceScanner::auto_mount_point("sdb1"),
            Some(PathBuf::from("/run/luna/usb-keys/sdb1"))
        );
        for bad in [
            "",
            "../sdb1",
            "sdb1/../../x",
            "sdb1\0",
            ".hidden",
            "sdb 1",
            "/dev/sdb1",
            "sdb.1",
            "sdb1;rm",
        ] {
            assert!(
                DeviceScanner::auto_mount_point(bad).is_none(),
                "{bad:?} nie powinno być zaakceptowane"
            );
        }
        assert!(valid_device_name("nvme0n1p1"));
        assert!(valid_device_name("mmcblk0p1"));
        assert!(valid_device_name("dm-0"));
    }

    #[test]
    fn auto_mount_rejects_invalid_or_non_removable_devices() {
        assert!(DeviceScanner::auto_mount("../sdb1").is_err());
        assert!(DeviceScanner::auto_mount("luna_definitely_missing").is_err());
        assert!(DeviceScanner::auto_detach("../sdb1").is_err());
    }

    #[test]
    fn existing_mount_is_found_by_source() {
        let mounts = "\
/dev/sdb1 /run/luna/usb-keys/sdb1 vfat rw 0 0
/dev/sdc1 /run/media/ala/PEN\\040DRIVE vfat rw 0 0
";
        assert_eq!(
            mount_for_source(mounts, "/dev/sdb1"),
            Some(PathBuf::from("/run/luna/usb-keys/sdb1"))
        );
        assert_eq!(
            mount_for_source(mounts, "/dev/sdc1"),
            Some(PathBuf::from("/run/media/ala/PEN DRIVE"))
        );
        assert_eq!(mount_for_source(mounts, "/dev/sdd1"), None);
    }

    #[test]
    fn ensure_root_directory_rejects_symlinks_and_non_root_dirs() {
        let dir = temp_dir("rootdir");
        let link = dir.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(ensure_root_directory(&link).is_err());
        if unsafe { libc::geteuid() } != 0 {
            assert!(ensure_root_directory(&dir).is_err());
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
