//! Host for Lua desktop plugins: loading, placement filtering and popup state.
//!
//! The visual style of plugin cards and the detail window lives in
//! [`libluna_plugins::ui`]; this module only keeps the live plugin manager and
//! the shared "hidden on desktop while a popup shows the same plugin" state.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libluna_plugins::Placement;
use libluna_plugins::{PluginManager, RenderedWidget};

/// Współdzielony plik z listą wtyczek pokazywanych w otwartym popupie.
const POPUP_STATE_POLL_MS: u64 = 80;
const POPUP_STATE_HEARTBEAT_MS: u64 = 150;
/// Po zamknięciu popupu wpis wygasa — widget wraca na pulpit.
const POPUP_STALE_MS: u128 = 500;

/// Owns the plugin manager and notices when plugins are installed/removed.
pub struct PluginHost {
    manager: PluginManager,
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
        let stamp = dir_stamp(manager.plugins_dir());
        let prefs_stamp = dir_stamp(&libluna_plugins::PluginPrefs::path(manager.config_dir()));
        Self {
            manager,
            stamp,
            prefs_stamp,
            last_check: Instant::now(),
            last_popup_write: None,
            last_popup_ids: Vec::new(),
            popup_hidden: Vec::new(),
            popup_hidden_next: Instant::now(),
        }
    }

    pub fn reload_if_changed(&mut self) {
        if self.last_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_check = Instant::now();
        let stamp = dir_stamp(self.manager.plugins_dir());
        let prefs_stamp = dir_stamp(&libluna_plugins::PluginPrefs::path(
            self.manager.config_dir(),
        ));
        if stamp != self.stamp {
            self.stamp = stamp;
            self.manager.refresh();
            self.prefs_stamp = prefs_stamp;
        } else if prefs_stamp != self.prefs_stamp {
            self.prefs_stamp = prefs_stamp;
            self.manager.reload_prefs();
        }
    }

    pub fn render(&mut self, placement: Placement, locale: &str) -> Vec<RenderedWidget> {
        self.reload_if_changed();
        let mut widgets = self.manager.render(placement, locale);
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
