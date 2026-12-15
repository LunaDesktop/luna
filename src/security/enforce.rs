//! Warstwa wykonawcza polityk prywatności — kryptonim „Mjolnir”.
//!
//! Dotąd `luna-security` był wyłącznie **monitorem**: `deny` kończyło się
//! wpisem w dzienniku i statusem `Status::Denied`, ale nie odbierało aplikacji
//! dostępu do mikrofonu, kamery ani sieci. Ten moduł dokłada twarde
//! egzekwowanie oparte wyłącznie o mechanizmy systemowe:
//!
//! - **sieć** — przypisanie PID-ów do cgroup v2 (`luna-security-deny`) i reguła
//!   `nftables` (`socket cgroupv2 … drop`), czyli realne odrzucanie pakietów
//!   wychodzących bez `D-Busa`; gdy brak `CAP_NET_ADMIN`/`nft`/cgroup v2,
//!   daemon **nie wywraca się** — loguje fallback i dalej tylko monitoruje,
//! - **mikrofon/kamera** — zniszczenie aktywnego strumienia wejściowego
//!   (`pw-cli destroy`) + wyciszenie węzła (`wpctl set-mute`), a przy
//!   bezpośrednim otwarciu `/dev/video*` lub `/dev/snd/pcm*c` mimo `deny`
//!   wysłanie `SIGKILL`,
//! - **freeze on ask** — tymczasowy `SIGSTOP` procesu w momencie pojawienia się
//!   prośby o kamerę/mikrofon; `SIGCONT` natychmiast po decyzji, przy
//!   bezczynności oraz — co krytyczne — przy starcie i zamknięciu daemona,
//!   żeby restart nigdy nie zostawił procesów w stanie wstrzymania.
//!
//! Reguła bezpieczeństwa: [`super::is_trusted_app`] i
//! [`super::is_background_tool`] **nigdy** nie dostają `SIGSTOP`.
//!
//! Cała decyzyjność (kogo zamrozić/zabić/odblokować, który strumień zniszczyć)
//! jest wydzielona do czystych funkcji, więc da się ją testować bez uprawnień
//! roota i bez działającego PipeWire.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{
    frozen_path, is_background_tool, is_trusted_app, log_line, now, Capability, PipewireStream,
    Policy, Snapshot,
};

/// `CAP_NET_ADMIN` — numer bitu w `CapEff`.
const CAP_NET_ADMIN: u32 = 12;
/// `CAP_BPF` — numer bitu w `CapEff` (diagnostyka przyszłych backendów eBPF).
const CAP_BPF: u32 = 39;
/// Mount cgroup v2.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

// ── Decyzje per proces (czysta logika, testowalna) ─────────────────────────

/// Akcja, jaką należy wykonać wobec procesu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcAction {
    /// Nic nie rób.
    None,
    /// `SIGSTOP` — wstrzymanie (freeze on ask).
    Stop,
    /// `SIGKILL` — twarda blokada bezpośredniego dostępu mimo `deny`.
    Kill,
    /// `SIGCONT` — wznowienie wcześniej wstrzymanego procesu.
    Continue,
}

/// Kontekst jednego procesu w danym ticku reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcContext {
    /// Składnik Luny — nigdy nie ruszamy.
    pub trusted: bool,
    /// Narzędzie tła (curl, python, …) — nigdy nie zamrażamy.
    pub background: bool,
    /// Globalny przełącznik trybu „freeze on ask”.
    pub freeze_on_ask: bool,
    /// Polityka ma `deny` dla tej zdolności.
    pub denied: bool,
    /// Czeka prośba o zgodę (`Status::Ask`) na mic/kamerę.
    pub asking: bool,
    /// Proces ma otwarty uchwyt urządzenia capture (`/dev/video*`, `/dev/snd/pcm*c`).
    pub direct_device: bool,
    /// Proces jest już w zbiorze wstrzymanych.
    pub already_frozen: bool,
}

/// Czysta decyzja: co zrobić z procesem.
///
/// - Zaufane składniki Luny nigdy nie są zatrzymywane ani zabijane.
/// - Narzędzia tła nigdy nie dostają `SIGSTOP`.
/// - `freeze_on_ask` wstrzymuje tylko aktywne aplikacje korzystające z mic/kamery.
/// - Po decyzji (`deny`) proces jest wznawiany; w trybie twardym bezpośredni
///   dostęp do urządzenia kończy się `SIGKILL`.
pub fn decide_process_action(ctx: ProcContext) -> ProcAction {
    if ctx.trusted {
        return if ctx.already_frozen {
            ProcAction::Continue
        } else {
            ProcAction::None
        };
    }
    if ctx.asking && ctx.freeze_on_ask && !ctx.background {
        return ProcAction::Stop;
    }
    if ctx.denied && ctx.direct_device && !ctx.freeze_on_ask && !ctx.background {
        return ProcAction::Kill;
    }
    if ctx.already_frozen {
        ProcAction::Continue
    } else {
        ProcAction::None
    }
}

/// PID-y, których ruch sieciowy trzeba odciąć (jawny `deny` = network).
/// Zaufane składniki Luny są wykluczone — nigdy nie odcinamy powłoki.
pub fn network_block_targets(policy: &Policy, snapshot: &Snapshot) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    for activity in &snapshot.activities {
        if is_trusted_app(&activity.app) {
            continue;
        }
        if policy.denies(&activity.app, Capability::Network) {
            out.extend(activity.pids.iter().copied());
        }
    }
    out
}

/// Węzły PipeWire do zniszczenia: należą do PID-ów aplikacji z `deny` dla
/// mikrofonu/kamery i odpowiadają dokładnie zablokowanej zdolności.
pub fn capture_streams_to_destroy(
    policy: &Policy,
    snapshot: &Snapshot,
    streams: &[PipewireStream],
) -> Vec<u64> {
    let mut denied: HashMap<u32, BTreeSet<Capability>> = HashMap::new();
    for activity in &snapshot.activities {
        if is_trusted_app(&activity.app) {
            continue;
        }
        let mut caps = BTreeSet::new();
        for cap in [Capability::Microphone, Capability::Camera] {
            if policy.denies(&activity.app, cap) {
                caps.insert(cap);
            }
        }
        if caps.is_empty() {
            continue;
        }
        for &pid in &activity.pids {
            denied.entry(pid).or_default().extend(caps.iter().copied());
        }
    }
    let mut ids = BTreeSet::new();
    for stream in streams {
        if stream.node_id == 0 {
            continue;
        }
        let Some(pid) = stream.pid else {
            continue;
        };
        if denied
            .get(&pid)
            .is_some_and(|caps| caps.contains(&stream.capability))
        {
            ids.insert(stream.node_id);
        }
    }
    ids.into_iter().collect()
}

/// PID-y wstrzymane, których nie należy już trzymać w `SIGSTOP`.
pub fn resume_plan(frozen: &BTreeSet<u32>, keep: &BTreeSet<u32>) -> Vec<u32> {
    frozen
        .iter()
        .copied()
        .filter(|pid| !keep.contains(pid))
        .collect()
}

// ── Enforcer ───────────────────────────────────────────────────────────────

/// Aktywny strażnik uprawnień: utrzymuje spójny stan między polityką,
/// procesami i PipeWire.
pub struct Enforcer {
    frozen: BTreeSet<u32>,
    frozen_stamp: String,
    killed: BTreeSet<u32>,
    destroyed: BTreeSet<u64>,
    freeze_on_ask: bool,
    network: NetworkGuard,
    incidents: u64,
}

impl Default for Enforcer {
    fn default() -> Self {
        Self::new()
    }
}

impl Enforcer {
    pub fn new() -> Self {
        Self {
            frozen: BTreeSet::new(),
            frozen_stamp: String::new(),
            killed: BTreeSet::new(),
            destroyed: BTreeSet::new(),
            freeze_on_ask: false,
            network: NetworkGuard::default(),
            incidents: 0,
        }
    }

    /// Liczba zdarzeń egzekwowania zalogowanych przez ten przebieg.
    pub fn incidents(&self) -> u64 {
        self.incidents
    }

    /// PID-y aktualnie wstrzymane przez tryb „freeze on ask”.
    pub fn frozen(&self) -> &BTreeSet<u32> {
        &self.frozen
    }

    /// Odblokowuje PID-y zapisane przez poprzedni (np. zabity sygnałem) daemon.
    pub fn recover_stale(&mut self) {
        let Some(path) = frozen_path() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let mut resumed = 0usize;
        for line in text.lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                if send_signal(pid, libc::SIGCONT) {
                    resumed += 1;
                }
            }
        }
        let _ = std::fs::remove_file(&path);
        if resumed > 0 {
            log_line(&format!("{} enforce recover resumed={resumed}", now()));
        }
    }

    /// Uzgadnia stan systemu z polityką i migawką aktywności.
    pub fn reconcile(&mut self, policy: &Policy, snapshot: &Snapshot, streams: &[PipewireStream]) {
        self.freeze_on_ask = policy.freeze_on_ask();

        // 1. Sieć: cgroup + nftables (albo bezpieczny fallback).
        self.network.apply(&network_block_targets(policy, snapshot));

        // 2. PipeWire: rozłącz aktywne strumienie capture dla zablokowanych aplikacji.
        for id in capture_streams_to_destroy(policy, snapshot, streams) {
            if self.destroyed.contains(&id) {
                continue;
            }
            if destroy_pipewire_node(id) {
                let _ = mute_pipewire_node(id);
                self.destroyed.insert(id);
                self.incident(&format!("destroy stream node={id} reason=denied-capture"));
            }
        }
        let live_ids: BTreeSet<u64> = streams
            .iter()
            .map(|s| s.node_id)
            .filter(|id| *id != 0)
            .collect();
        self.destroyed.retain(|id| live_ids.contains(id));

        // 3. Procesy: SIGSTOP / SIGKILL / SIGCONT.
        let mic_pids: BTreeSet<u32> = streams
            .iter()
            .filter(|s| s.capability == Capability::Microphone)
            .filter_map(|s| s.pid)
            .collect();
        let cam_pids: BTreeSet<u32> = streams
            .iter()
            .filter(|s| s.capability == Capability::Camera)
            .filter_map(|s| s.pid)
            .collect();

        let mut keep_frozen = BTreeSet::new();
        for activity in &snapshot.activities {
            let app = activity.app.as_str();
            if is_trusted_app(app) {
                continue;
            }
            let background = is_background_tool(app);
            let asking_mic = self.freeze_on_ask
                && snapshot
                    .prompts
                    .iter()
                    .any(|p| p.app.as_str() == app && p.capability == Capability::Microphone);
            let asking_cam = self.freeze_on_ask
                && snapshot
                    .prompts
                    .iter()
                    .any(|p| p.app.as_str() == app && p.capability == Capability::Camera);
            let denied_mic = policy.denies(app, Capability::Microphone);
            let denied_cam = policy.denies(app, Capability::Camera);

            for &pid in &activity.pids {
                if !pid_alive(pid) {
                    continue;
                }
                let (direct_mic, direct_cam) = capture_handles(pid);
                let mic = direct_mic || mic_pids.contains(&pid);
                let cam = direct_cam || cam_pids.contains(&pid);
                let asking = (asking_mic && mic) || (asking_cam && cam);
                let denied_direct = (denied_mic && direct_mic) || (denied_cam && direct_cam);

                let ctx = ProcContext {
                    trusted: false,
                    background,
                    freeze_on_ask: self.freeze_on_ask,
                    denied: denied_direct,
                    asking,
                    direct_device: direct_mic || direct_cam,
                    already_frozen: self.frozen.contains(&pid),
                };
                match decide_process_action(ctx) {
                    ProcAction::Stop => {
                        keep_frozen.insert(pid);
                    }
                    ProcAction::Kill => {
                        if self.frozen.remove(&pid) {
                            let _ = send_signal(pid, libc::SIGCONT);
                        }
                        if send_signal(pid, libc::SIGKILL) && self.killed.insert(pid) {
                            self.incident(&format!(
                                "kill app={app} pid={pid} reason=direct-capture-while-denied"
                            ));
                        }
                    }
                    ProcAction::Continue | ProcAction::None => {}
                }
            }
        }

        // 4. Wznów te, które nie muszą już być wstrzymane (decyzja/idle).
        for pid in resume_plan(&self.frozen, &keep_frozen) {
            if send_signal(pid, libc::SIGCONT) {
                self.incident(&format!("resume pid={pid} reason=decision-or-idle"));
            }
            self.frozen.remove(&pid);
        }

        // 5. Wstrzymaj nowe prośby (freeze on ask), nigdy zaufanych/narzędzi tła.
        for pid in keep_frozen {
            if self.frozen.contains(&pid) {
                continue;
            }
            if send_signal(pid, libc::SIGSTOP) {
                self.frozen.insert(pid);
                self.incident(&format!("freeze pid={pid} reason=ask"));
            }
        }

        self.killed.retain(|pid| pid_alive(*pid));
        self.persist_frozen();
    }

    /// Odblokowuje wszystkie wstrzymane PID-y i usuwa plik stanu.
    pub fn unfreeze_all(&mut self) {
        let frozen: Vec<u32> = self.frozen.iter().copied().collect();
        for pid in &frozen {
            let _ = send_signal(*pid, libc::SIGCONT);
        }
        if !frozen.is_empty() {
            log_line(&format!(
                "{} enforce unfreeze-all count={}",
                now(),
                frozen.len()
            ));
        }
        self.frozen.clear();
        self.frozen_stamp.clear();
        if let Some(path) = frozen_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Sprzątanie przy zamykaniu daemona: odblokuj procesy, zdejmij nft/cgroup.
    pub fn shutdown(&mut self) {
        self.unfreeze_all();
        self.network.reset();
    }

    fn persist_frozen(&mut self) {
        let text: String = self.frozen.iter().map(|pid| format!("{pid}\n")).collect();
        if text == self.frozen_stamp {
            return;
        }
        self.frozen_stamp = text.clone();
        let Some(path) = frozen_path() else {
            return;
        };
        if text.is_empty() {
            let _ = std::fs::remove_file(path);
        } else {
            let _ = libluna_core::config::save_atomic(&path, &text);
        }
    }

    fn incident(&mut self, message: &str) {
        self.incidents += 1;
        log_line(&format!("{} enforce {message}", now()));
    }
}

impl Drop for Enforcer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ── Blokada sieci (cgroup v2 + nftables) ───────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum NetworkMode {
    CgroupNft { cgroup: PathBuf },
    Unavailable(String),
}

#[derive(Default)]
struct NetworkGuard {
    mode: Option<NetworkMode>,
    blocked: BTreeSet<u32>,
    original: HashMap<u32, PathBuf>,
    warned: bool,
}

impl NetworkGuard {
    fn apply(&mut self, desired: &BTreeSet<u32>) {
        if self.mode.is_none() {
            // Bez celów nie ma czego blokować — nie dotykamy nft/cgroup.
            if desired.is_empty() {
                return;
            }
            self.mode = Some(detect_network_mode());
        }
        let mode = self
            .mode
            .clone()
            .unwrap_or_else(|| NetworkMode::Unavailable("nieznany backend".into()));
        match mode {
            NetworkMode::Unavailable(reason) => {
                if !desired.is_empty() && !self.warned {
                    log_line(&format!(
                        "{} enforce network fallback reason={reason:?}",
                        now()
                    ));
                    self.warned = true;
                }
                self.unblock_all();
            }
            NetworkMode::CgroupNft { cgroup } => self.apply_cgroup(&cgroup, desired),
        }
    }

    fn apply_cgroup(&mut self, cgroup: &Path, desired: &BTreeSet<u32>) {
        let to_block: Vec<u32> = desired.difference(&self.blocked).copied().collect();
        let to_unblock: Vec<u32> = self.blocked.difference(desired).copied().collect();
        for pid in to_block {
            if !pid_alive(pid) {
                continue;
            }
            let original = read_cgroup_dir(pid);
            if write_procs(cgroup, pid).is_ok() {
                if let Some(dir) = original {
                    self.original.insert(pid, dir);
                }
                self.blocked.insert(pid);
                log_line(&format!("{} enforce network block pid={pid}", now()));
            }
        }
        for pid in to_unblock {
            self.unblock_pid(pid);
        }
    }

    fn unblock_pid(&mut self, pid: u32) {
        let target = self
            .original
            .remove(&pid)
            .unwrap_or_else(|| PathBuf::from(CGROUP_ROOT));
        let _ = write_procs(&target, pid);
        if self.blocked.remove(&pid) {
            log_line(&format!("{} enforce network unblock pid={pid}", now()));
        }
    }

    fn unblock_all(&mut self) {
        let pids: Vec<u32> = self.blocked.iter().copied().collect();
        for pid in pids {
            self.unblock_pid(pid);
        }
        self.blocked.clear();
        self.original.clear();
    }

    fn reset(&mut self) {
        // Gdy backend nigdy nie był inicjalizowany, nie dotykamy systemu.
        if self.mode.is_none() {
            self.blocked.clear();
            self.original.clear();
            return;
        }
        self.unblock_all();
        if matches!(&self.mode, Some(NetworkMode::CgroupNft { .. })) {
            let _ = run_nft("delete table inet luna_security\n");
        }
        if let Some(NetworkMode::CgroupNft { cgroup }) = self.mode.take() {
            let _ = std::fs::remove_dir(cgroup);
        }
        self.warned = false;
    }
}

fn detect_network_mode() -> NetworkMode {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = parse_cap_eff(&status);
    if !has_cap(mask, CAP_NET_ADMIN) {
        let hint = if has_cap(mask, CAP_BPF) {
            " (CAP_BPF bez CAP_NET_ADMIN nie wystarczy dla nftables)"
        } else {
            ""
        };
        return NetworkMode::Unavailable(format!("brak CAP_NET_ADMIN{hint}"));
    }
    if !command_exists("nft") {
        return NetworkMode::Unavailable("brak narzędzia nft".into());
    }
    let root = Path::new(CGROUP_ROOT);
    if !root.join("cgroup.controllers").exists() {
        return NetworkMode::Unavailable("brak cgroup v2".into());
    }
    let cgroup = root.join("luna-security-deny");
    if let Err(err) = std::fs::create_dir_all(&cgroup) {
        return NetworkMode::Unavailable(format!("nie mogę utworzyć cgroup: {err}"));
    }
    let rel = "/luna-security-deny";
    let level = rel.split('/').filter(|s| !s.is_empty()).count() as u32;
    if let Err(err) = install_nft_table(rel, level) {
        let _ = std::fs::remove_dir(&cgroup);
        return NetworkMode::Unavailable(format!("nft: {err}"));
    }
    NetworkMode::CgroupNft { cgroup }
}

/// Instaluje tabelę `inet luna_security` odrzucającą ruch wychodzący z cgroup
/// `luna-security-deny`. Reguła działa też dla procesów potomnych.
fn install_nft_table(rel: &str, level: u32) -> io::Result<()> {
    let _ = run_nft("delete table inet luna_security\n");
    let script = format!(
        "add table inet luna_security\n\
         add chain inet luna_security output {{ type filter hook output priority 0; policy accept; }}\n\
         add rule inet luna_security output socket cgroupv2 level {level} \"{rel}\" drop\n"
    );
    run_nft(&script)
}

fn run_nft(script: &str) -> io::Result<()> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(script.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if out.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(io::Error::other(if message.is_empty() {
        "nft nie powiódł się".to_owned()
    } else {
        message
    }))
}

fn write_procs(dir: &Path, pid: u32) -> io::Result<()> {
    std::fs::write(dir.join("cgroup.procs"), format!("{pid}\n"))
}

fn read_cgroup_dir(pid: u32) -> Option<PathBuf> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("0::") {
            let rel = rest.trim().trim_start_matches('/');
            let mut path = PathBuf::from(CGROUP_ROOT);
            path.push(rel);
            return Some(path);
        }
    }
    None
}

// ── PipeWire ───────────────────────────────────────────────────────────────

fn destroy_pipewire_node(id: u64) -> bool {
    let id = id.to_string();
    Command::new("pw-cli")
        .args(["destroy", id.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn mute_pipewire_node(id: u64) -> bool {
    let id = id.to_string();
    Command::new("wpctl")
        .args(["set-mute", id.as_str(), "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

// ── Pomocnicze: procesy, urządzenia, uprawnienia ───────────────────────────

/// Wykrywa bezpośrednie uchwyty capture (`/dev/video*`, `/dev/snd/pcm*c`).
fn capture_handles(pid: u32) -> (bool, bool) {
    let mut mic = false;
    let mut camera = false;
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return (false, false);
    };
    for fd in fds.flatten() {
        let Ok(target) = std::fs::read_link(fd.path()) else {
            continue;
        };
        let target = target.to_string_lossy();
        if target.starts_with("/dev/snd/") && target.ends_with('c') {
            mic = true;
        } else if target.starts_with("/dev/video") || target.starts_with("/dev/media") {
            camera = true;
        }
        if mic && camera {
            break;
        }
    }
    (mic, camera)
}

fn pid_alive(pid: u32) -> bool {
    pid > 0 && unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
}

fn send_signal(pid: u32, signal: libc::c_int) -> bool {
    pid > 0 && unsafe { libc::kill(pid as libc::pid_t, signal) } == 0
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(name);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// Czyta maskę `CapEff:` z `/proc/self/status`.
fn parse_cap_eff(status: &str) -> u64 {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("CapEff:") {
            return u64::from_str_radix(rest.trim(), 16).unwrap_or(0);
        }
    }
    0
}

fn has_cap(mask: u64, cap: u32) -> bool {
    cap < 64 && (mask & (1u64 << cap)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{Activity, Status};

    fn base() -> ProcContext {
        ProcContext {
            trusted: false,
            background: false,
            freeze_on_ask: false,
            denied: false,
            asking: false,
            direct_device: false,
            already_frozen: false,
        }
    }

    fn activity(app: &str, pids: &[u32], caps: &[Capability]) -> Activity {
        Activity {
            app: app.to_owned(),
            name: app.to_owned(),
            caps: caps.iter().copied().collect(),
            pids: pids.iter().copied().collect(),
            remote: None,
            status: Status::Ask,
            since: 0,
        }
    }

    fn stream(node_id: u64, pid: u32, cap: Capability) -> PipewireStream {
        PipewireStream {
            node_id,
            pid: Some(pid),
            name: Some("test".into()),
            capability: cap,
        }
    }

    #[test]
    fn cap_eff_bits_are_parsed() {
        let mask = parse_cap_eff("Name:\tfoo\nCapEff:\t0000000000001000\n");
        assert!(has_cap(mask, CAP_NET_ADMIN));
        assert!(!has_cap(mask, CAP_BPF));
        assert_eq!(parse_cap_eff("CapEff:\tffffffffffffffff\n"), u64::MAX);
        assert_eq!(parse_cap_eff("brak"), 0);
    }

    #[test]
    fn trusted_components_are_never_stopped_or_killed() {
        // Nawet gdyby polityka była wroga, zaufana powłoka zostaje nietknięta.
        let ctx = ProcContext {
            trusted: true,
            asking: true,
            freeze_on_ask: true,
            denied: true,
            direct_device: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::None);
        // A jeśli już był wstrzymany (np. stary stan), zostaje wznowiony.
        let ctx = ProcContext {
            trusted: true,
            already_frozen: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::Continue);
    }

    #[test]
    fn background_tools_are_never_frozen() {
        let ctx = ProcContext {
            background: true,
            asking: true,
            freeze_on_ask: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::None);
        // W trybie twardym bezpośredni dostęp jest egzekwowany przez cgroup/PipeWire.
        let ctx = ProcContext {
            background: true,
            denied: true,
            direct_device: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::None);
    }

    #[test]
    fn ask_freezes_and_decision_resumes() {
        let asking = ProcContext {
            asking: true,
            freeze_on_ask: true,
            ..base()
        };
        assert_eq!(decide_process_action(asking), ProcAction::Stop);

        // Po decyzji (prompt znika) proces wstrzymany wraca do życia.
        let decided = ProcContext {
            already_frozen: true,
            freeze_on_ask: true,
            ..base()
        };
        assert_eq!(decide_process_action(decided), ProcAction::Continue);
    }

    #[test]
    fn denied_direct_capture_is_killed_without_freeze_mode() {
        let ctx = ProcContext {
            denied: true,
            direct_device: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::Kill);
        // Tryb freeze nie zabija — tylko wstrzymuje na czas prośby.
        let ctx = ProcContext {
            denied: true,
            direct_device: true,
            freeze_on_ask: true,
            ..base()
        };
        assert_eq!(decide_process_action(ctx), ProcAction::None);
    }

    #[test]
    fn network_targets_only_denied_untrusted() {
        let mut policy = Policy::default();
        policy.set_deny("firefox", Capability::Network);
        policy.set_deny("luna-shell", Capability::Network);
        let snapshot = Snapshot {
            activities: vec![
                activity("firefox", &[10, 11], &[Capability::Network]),
                activity("luna-shell", &[20], &[Capability::Network]),
                activity("steam", &[30], &[Capability::Network]),
            ],
            prompts: Vec::new(),
        };
        let targets = network_block_targets(&policy, &snapshot);
        let expected: BTreeSet<u32> = [10, 11].into_iter().collect();
        assert_eq!(targets, expected);
    }

    #[test]
    fn destroy_plan_matches_denied_capture_streams() {
        let mut policy = Policy::default();
        policy.set_deny("firefox", Capability::Microphone);
        policy.set_deny("luna-shell", Capability::Camera);
        let snapshot = Snapshot {
            activities: vec![
                activity("firefox", &[10], &[Capability::Microphone]),
                activity("luna-shell", &[20], &[Capability::Camera]),
            ],
            prompts: Vec::new(),
        };
        let streams = vec![
            stream(5, 10, Capability::Microphone),
            stream(6, 10, Capability::Camera), // kamera dozwolona
            stream(7, 11, Capability::Microphone), // inny PID
            stream(8, 10, Capability::Microphone), // duplikat zdolności
            stream(9, 20, Capability::Camera), // zaufana powłoka
        ];
        assert_eq!(
            capture_streams_to_destroy(&policy, &snapshot, &streams),
            vec![5, 8]
        );
    }

    #[test]
    fn resume_plan_leaves_only_stale_pids() {
        let frozen: BTreeSet<u32> = [1, 2, 3, 4].into_iter().collect();
        let keep: BTreeSet<u32> = [2, 4].into_iter().collect();
        assert_eq!(resume_plan(&frozen, &keep), vec![1, 3]);
        assert!(resume_plan(&frozen, &frozen).is_empty());
    }

    #[test]
    fn unfreeze_all_clears_state() {
        let mut enforcer = Enforcer::new();
        enforcer.unfreeze_all();
        assert!(enforcer.frozen().is_empty());
        assert_eq!(enforcer.incidents(), 0);
    }
}
