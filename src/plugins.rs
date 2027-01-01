//! Host for Lua desktop plugins: loading, placement filtering and popup state.
//!
//! Plugin Lua scripts (including `luna.http_get` network fetches) run on a
//! dedicated background worker thread so UI loops (`luna-shell`, `luna-desktop`)
//! never stall on slow network or disk I/O. The UI thread always receives the
//! latest cached [`RenderedWidget`] snapshot immediately and is woken via
//! [`PluginHost::set_waker`] as soon as fresh data is ready.
//!
//! The visual style of plugin cards and the detail window lives in
//! [`libluna_plugins::ui`]; this module only keeps the live plugin manager and
//! the shared "hidden on desktop while a popup shows the same plugin" state.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libluna_plugins::Placement;
use libluna_plugins::{PluginManager, RenderedWidget};

/// Współdzielony plik z listą wtyczek pokazywanych w otwartym popupie.
const POPUP_STATE_POLL_MS: u64 = 80;
const POPUP_STATE_HEARTBEAT_MS: u64 = 150;
/// Po zamknięciu popupu wpis wygasa — widget wraca na pulpit.
const POPUP_STALE_MS: u128 = 500;
/// How often the UI thread nudges the background worker to check per-plugin TTLs.
/// Each plugin still enforces its own `manifest.refresh_secs` inside the worker.
const ASYNC_REFRESH_POLL: Duration = Duration::from_secs(5);

type WakerFn = Arc<dyn Fn() + Send + Sync>;

struct CachedPlacement {
    locale: String,
    widgets: Vec<RenderedWidget>,
    rendered_at: Instant,
    generation: u64,
}

struct PendingJob {
    placement: Placement,
    locale: String,
    reload_generation: u64,
}

struct WorkerState {
    latest: HashMap<Placement, CachedPlacement>,
    pending: Vec<PendingJob>,
    in_flight: HashSet<Placement>,
    waker: Option<WakerFn>,
    shutdown: bool,
}

struct AsyncWorker {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
    ready: Arc<AtomicBool>,
    spawned: bool,
    generation: u64,
}

impl AsyncWorker {
    fn new() -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(WorkerState {
                    latest: HashMap::new(),
                    pending: Vec::new(),
                    in_flight: HashSet::new(),
                    waker: None,
                    shutdown: false,
                }),
                Condvar::new(),
            )),
            ready: Arc::new(AtomicBool::new(false)),
            spawned: false,
            generation: 0,
        }
    }

    fn ensure_spawned(&mut self, plugins_dir: PathBuf, config_dir: PathBuf) {
        if self.spawned {
            return;
        }
        self.spawned = true;
        let shared = Arc::clone(&self.shared);
        let ready = Arc::clone(&self.ready);
        let _ = std::thread::Builder::new()
            .name("luna-plugins-worker".to_owned())
            .spawn(move || {
                let mut manager = PluginManager::load(plugins_dir, config_dir);
                let mut loaded_generation = 0u64;
                loop {
                    let job = {
                        let (lock, cv) = &*shared;
                        let mut guard = match lock.lock() {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        while guard.pending.is_empty() && !guard.shutdown {
                            guard = match cv.wait(guard) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if guard.shutdown {
                            return;
                        }
                        let job = guard.pending.remove(0);
                        guard.in_flight.insert(job.placement);
                        job
                    };

                    if job.reload_generation != loaded_generation {
                        manager.refresh();
                        loaded_generation = job.reload_generation;
                    }
                    let widgets = manager.render(job.placement, &job.locale);

                    let wake = {
                        let (lock, _) = &*shared;
                        let Ok(mut guard) = lock.lock() else {
                            return;
                        };
                        guard.in_flight.remove(&job.placement);
                        let changed = guard
                            .latest
                            .get(&job.placement)
                            .map(|prev| prev.widgets != widgets || prev.locale != job.locale)
                            .unwrap_or(true);
                        guard.latest.insert(
                            job.placement,
                            CachedPlacement {
                                locale: job.locale,
                                widgets,
                                rendered_at: Instant::now(),
                                generation: job.reload_generation,
                            },
                        );
                        if changed {
                            ready.store(true, Ordering::Release);
                            guard.waker.clone()
                        } else {
                            None
                        }
                    };
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            });
    }
}

impl Drop for AsyncWorker {
    fn drop(&mut self) {
        if !self.spawned {
            return;
        }
        let (lock, cv) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cv.notify_all();
        }
    }
}

/// Owns the plugin manager and notices when plugins are installed/removed.
pub struct PluginHost {
    manager: PluginManager,
    worker: AsyncWorker,
    stamp: Option<std::time::SystemTime>,
    prefs_stamp: Option<std::time::SystemTime>,
    last_check: Instant,
    last_popup_write: Option<Instant>,
    last_popup_ids: Vec<String>,
    popup_hidden: Vec<String>,
    popup_hidden_next: Instant,
}

impl PluginHost {
    pub fn new() -> Self {
        let manager = PluginManager::system();
        // Wtyczki z `pseudo_app` dostają wpis `.desktop` w aplikacjach użytkownika.
        let _ = manager.sync_pseudo_apps();
        let stamp = dir_stamp(manager.plugins_dir());
        let prefs_stamp = dir_stamp(&libluna_plugins::PluginPrefs::path(manager.config_dir()));
        Self {
            manager,
            worker: AsyncWorker::new(),
            stamp,
            prefs_stamp,
            last_check: Instant::now(),
            last_popup_write: None,
            last_popup_ids: Vec::new(),
            popup_hidden: Vec::new(),
            popup_hidden_next: Instant::now(),
        }
    }

    /// Registers a callback invoked from the background plugin worker whenever
    /// freshly rendered widget data arrives (typically `WakeHandle::wake`).
    pub fn set_waker(&mut self, waker: impl Fn() + Send + Sync + 'static) {
        let (lock, _) = &*self.worker.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.waker = Some(Arc::new(waker));
        }
    }

    /// Returns `true` once after the background worker publishes updated widgets.
    pub fn take_ready(&self) -> bool {
        self.worker.ready.swap(false, Ordering::AcqRel)
    }

    pub fn reload_if_changed(&mut self) {
        if self.last_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.reload_if_changed_now();
    }

    /// Immediate variant of [`PluginHost::reload_if_changed`] for event-driven
    /// surfaces (desktop) that must react to settings or prefs edits at once.
    pub fn reload_if_changed_now(&mut self) {
        self.last_check = Instant::now();
        let stamp = dir_stamp(self.manager.plugins_dir());
        let prefs_stamp = dir_stamp(&libluna_plugins::PluginPrefs::path(
            self.manager.config_dir(),
        ));
        if stamp != self.stamp {
            self.stamp = stamp;
            self.manager.refresh();
            let _ = self.manager.sync_pseudo_apps();
            self.prefs_stamp = prefs_stamp;
            self.worker.generation = self.worker.generation.wrapping_add(1);
        } else if prefs_stamp != self.prefs_stamp {
            self.prefs_stamp = prefs_stamp;
            self.manager.reload_prefs();
            let _ = self.manager.sync_pseudo_apps();
            self.worker.generation = self.worker.generation.wrapping_add(1);
        }
    }

    /// Notifies the background worker that preferences were changed by this
    /// host (e.g. context menu removed a desktop widget or moved it to another
    /// monitor). The worker reloads `prefs.json` and re-renders widgets.
    pub fn apply_prefs_change(&mut self) {
        self.prefs_stamp = dir_stamp(&libluna_plugins::PluginPrefs::path(
            self.manager.config_dir(),
        ));
        self.worker.generation = self.worker.generation.wrapping_add(1);
    }

    fn has_active_plugins_for(&self, placement: Placement) -> bool {
        self.manager.plugins().iter().any(|plugin| {
            plugin.manifest.placements.contains(&placement)
                && self
                    .manager
                    .prefs()
                    .preference(&plugin.manifest.id)
                    .allows_placement(placement, &plugin.manifest.placements)
        })
    }

    /// Ensures the background worker will render `placement` soon.
    fn enqueue_render(&mut self, placement: Placement, locale: &str) {
        self.worker.ensure_spawned(
            self.manager.plugins_dir().to_path_buf(),
            self.manager.config_dir().to_path_buf(),
        );
        let generation = self.worker.generation;
        let (lock, cv) = &*self.worker.shared;
        if let Ok(mut guard) = lock.lock() {
            let needs_refresh = match guard.latest.get(&placement) {
                Some(entry) => {
                    entry.locale != locale
                        || entry.generation != generation
                        || entry.rendered_at.elapsed() >= ASYNC_REFRESH_POLL
                }
                None => true,
            };
            if needs_refresh
                && !guard.in_flight.contains(&placement)
                && !guard.pending.iter().any(|job| job.placement == placement)
            {
                guard.pending.push(PendingJob {
                    placement,
                    locale: locale.to_owned(),
                    reload_generation: generation,
                });
                cv.notify_one();
            }
        }
    }

    /// Pre-renders popup placements in the background while their popups are
    /// closed, without touching the shared „hidden on desktop” popup state.
    ///
    /// Karty wtyczek w Quick Panelu/kalendarzu są gotowe już przy otwarciu,
    /// zamiast czekać na pierwsze (często sieciowe) wykonanie Lua.
    pub fn warm(&mut self, placements: &[Placement], locale: &str) {
        self.reload_if_changed_now();
        for placement in placements {
            if *placement == Placement::Desktop || !self.has_active_plugins_for(*placement) {
                continue;
            }
            self.enqueue_render(*placement, locale);
        }
    }

    pub fn render(&mut self, placement: Placement, locale: &str) -> Vec<RenderedWidget> {
        self.reload_if_changed();
        let mut widgets = if !self.has_active_plugins_for(placement) {
            Vec::new()
        } else {
            self.worker.ensure_spawned(
                self.manager.plugins_dir().to_path_buf(),
                self.manager.config_dir().to_path_buf(),
            );
            let generation = self.worker.generation;
            let (lock, cv) = &*self.worker.shared;
            if let Ok(mut guard) = lock.lock() {
                let (cached_widgets, needs_refresh) = match guard.latest.get(&placement) {
                    Some(entry) => {
                        let stale = entry.locale != locale
                            || entry.generation != generation
                            || entry.rendered_at.elapsed() >= ASYNC_REFRESH_POLL;
                        (entry.widgets.clone(), stale)
                    }
                    None => (Vec::new(), true),
                };
                if needs_refresh
                    && !guard.in_flight.contains(&placement)
                    && !guard.pending.iter().any(|j| j.placement == placement)
                {
                    guard.pending.push(PendingJob {
                        placement,
                        locale: locale.to_owned(),
                        reload_generation: generation,
                    });
                    cv.notify_one();
                }
                cached_widgets
            } else {
                Vec::new()
            }
        };

        if placement == Placement::Desktop {
            // Gdy popup pokazuje tę samą wtyczkę, chowamy jej kopię z pulpitu.
            let now = Instant::now();
            if now >= self.popup_hidden_next {
                self.popup_hidden = read_popup_state()
                    .filter(|(ids, stamp)| {
                        !ids.is_empty() && now_ms().saturating_sub(*stamp) < POPUP_STALE_MS
                    })
                    .map(|(ids, _)| ids)
                    .unwrap_or_default();
                self.popup_hidden_next = now + Duration::from_millis(POPUP_STATE_POLL_MS);
            }
            if !self.popup_hidden.is_empty() {
                widgets.retain(|widget| !self.popup_hidden.contains(&widget.plugin_id));
            }
        } else {
            let ids: Vec<String> = widgets
                .iter()
                .map(|widget| widget.plugin_id.clone())
                .collect();
            let now = Instant::now();
            let changed = ids != self.last_popup_ids;
            let due = self.last_popup_write.is_none_or(|at| {
                now.duration_since(at) >= Duration::from_millis(POPUP_STATE_HEARTBEAT_MS)
            });
            if changed || due {
                write_popup_state(&ids);
                self.last_popup_ids = ids;
                self.last_popup_write = Some(now);
            }
        }
        widgets
    }

    pub fn manager(&self) -> &PluginManager {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut PluginManager {
        &mut self.manager
    }
}

impl Default for PluginHost {
    fn default() -> Self {
        Self::new()
    }
}

fn dir_stamp(dir: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(dir)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn popup_state_path() -> PathBuf {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_owned());
    let name = format!("luna-plugin-popups-{user}.json");
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        PathBuf::from(dir).join(name)
    } else {
        std::env::temp_dir().join(name)
    }
}

fn read_popup_state() -> Option<(Vec<String>, u128)> {
    let text = std::fs::read_to_string(popup_state_path()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let stamp = u128::from(value.get("stamp_ms")?.as_u64()?);
    let ids = value
        .get("ids")?
        .as_array()?
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect();
    Some((ids, stamp))
}

fn write_popup_state(ids: &[String]) {
    let payload = serde_json::json!({ "stamp_ms": now_ms(), "ids": ids });
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = std::fs::write(popup_state_path(), text);
    }
}

/// Widget sizing, painting and placement now live in libLuna so every host
/// (desktop, shell popups, plugin window) shares the same look.
pub use libluna_plugins::ui::{
    desktop_widget_rects, desktop_work_area, paint_desktop_stack, paint_desktop_widgets,
    paint_popup_stack, paint_stack, popup_stack_rects, widget_height, widget_height_styled,
    PANEL_CLEARANCE,
};

/// Re-exported for hosts that only need the placement enum.
pub use libluna_plugins::Placement as PluginPlacement;
