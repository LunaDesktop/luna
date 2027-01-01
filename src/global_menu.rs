//! Shell-side Global Menu client (`luna-menu` IPC + D-Bus `com.canonical.AppMenu.Registrar`).
//!
//! Combines three sources into a single [`ActiveGlobalMenu`] snapshot for `luna-shell`:
//! 1. **Native `libluna` apps** — received over `$XDG_RUNTIME_DIR/luna-menu` from `selene`
//!    and activated back via `activate\t<pid>\t<action_id>`.
//! 2. **External GTK/Qt/Electron/X11 apps** — registered via Session D-Bus
//!    `com.canonical.AppMenu.Registrar` (`/com/canonical/AppMenu/Registrar`), read via
//!    `com.canonical.dbusmenu` (`AboutToShow` + `GetLayout`), and activated via
//!    `com.canonical.dbusmenu.Event("clicked")`.
//! 3. **Fallback Window menu** — when an active application does not publish a menu,
//!    the top bar still shows the application's name and a clean window-actions menu.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libluna_core::{GlobalMenu, GlobalMenuItem, GlobalMenuTop};
use libluna_platform::WakeHandle;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// How an activated Global Menu item should be dispatched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuSource {
    /// Native `libluna` app via Selene's `luna-menu` broker.
    Native { pid: i32 },
    /// External app speaking `com.canonical.dbusmenu` on Session D-Bus.
    DbusMenu { service: String, path: String },
    /// Built-in fallback window/desktop menu handled locally by `luna-shell`.
    Fallback,
}

/// Snapshot of the currently active Global Menu shown in the top bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveGlobalMenu {
    pub pid: i32,
    pub xid: u32,
    pub app_id: String,
    pub title: String,
    pub menu: GlobalMenu,
    pub source: MenuSource,
}

type RegistrarMap = Arc<Mutex<HashMap<u32, (String, String)>>>;

struct AppMenuRegistrar {
    windows: RegistrarMap,
    waker: Option<WakeHandle>,
}

#[zbus::interface(name = "com.canonical.AppMenu.Registrar")]
impl AppMenuRegistrar {
    fn register_window(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        window_id: u32,
        menu_object_path: OwnedObjectPath,
    ) {
        let Some(sender) = header.sender() else {
            return;
        };
        let service = sender.as_str().to_owned();
        let path = menu_object_path.as_str().to_owned();
        if let Ok(mut map) = self.windows.lock() {
            map.insert(window_id, (service, path));
        }
        if let Some(w) = &self.waker {
            w.wake();
        }
    }

    fn unregister_window(&self, window_id: u32) {
        if let Ok(mut map) = self.windows.lock() {
            map.remove(&window_id);
        }
        if let Some(w) = &self.waker {
            w.wake();
        }
    }

    fn get_menu_for_window(&self, window_id: u32) -> (String, OwnedObjectPath) {
        let found = self
            .windows
            .lock()
            .ok()
            .and_then(|map| map.get(&window_id).cloned());
        match found {
            Some((service, path)) => (
                service,
                OwnedObjectPath::try_from(path)
                    .unwrap_or_else(|_| OwnedObjectPath::try_from("/").unwrap()),
            ),
            None => (String::new(), OwnedObjectPath::try_from("/").unwrap()),
        }
    }
}

/// Thread-safe handle owned by `luna-shell`.
pub struct GlobalMenuClient {
    current: Arc<Mutex<Option<ActiveGlobalMenu>>>,
    writer: Arc<Mutex<Option<UnixStream>>>,
    registrar: RegistrarMap,
    _dbus_conn: Option<zbus::blocking::Connection>,
}

impl GlobalMenuClient {
    /// Spawns the `luna-menu` subscriber thread and registers `com.canonical.AppMenu.Registrar`.
    pub fn spawn(waker: Option<WakeHandle>) -> Self {
        let current: Arc<Mutex<Option<ActiveGlobalMenu>>> = Arc::new(Mutex::new(None));
        let writer: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let registrar: RegistrarMap = Arc::new(Mutex::new(HashMap::new()));

        let dbus_conn = start_dbus_registrar(Arc::clone(&registrar), waker.clone());

        let state_slot = Arc::clone(&current);
        let writer_slot = Arc::clone(&writer);
        let reg_slot = Arc::clone(&registrar);
        let wake_slot = waker;

        let _ = std::thread::Builder::new()
            .name("luna-global-menu".into())
            .spawn(move || {
                subscriber_loop(state_slot, writer_slot, reg_slot, wake_slot);
            });

        Self {
            current,
            writer,
            registrar,
            _dbus_conn: dbus_conn,
        }
    }

    /// Returns the latest active Global Menu snapshot (cheap clone).
    pub fn current(&self) -> Option<ActiveGlobalMenu> {
        self.current.lock().ok().and_then(|g| g.clone())
    }

    /// Triggers an item activated by the user in the top bar.
    pub fn activate(&self, source: &MenuSource, action_id: &str) {
        match source {
            MenuSource::Native { pid } => {
                if let Ok(mut guard) = self.writer.lock() {
                    if let Some(stream) = guard.as_mut() {
                        let line = format!("activate\t{pid}\t{action_id}\n");
                        let _ = stream.write_all(line.as_bytes());
                    }
                }
            }
            MenuSource::DbusMenu { service, path } => {
                let Ok(id) = action_id.parse::<i32>() else {
                    return;
                };
                let service = service.clone();
                let path = path.clone();
                let _ = std::thread::Builder::new()
                    .name("luna-dbusmenu-act".into())
                    .spawn(move || {
                        if let Some(conn) = crate::dbus::session() {
                            let _ = conn.call_method(
                                Some(service.as_str()),
                                path.as_str(),
                                Some("com.canonical.dbusmenu"),
                                "Event",
                                &(id, "clicked", Value::I32(0), 0u32),
                            );
                        }
                    });
            }
            MenuSource::Fallback => {}
        }
    }

    /// Looks up a registered D-Bus AppMenu for an X11 window ID (useful for tests/diagnostics).
    pub fn registered_dbus_menu(&self, xid: u32) -> Option<(String, String)> {
        self.registrar.lock().ok()?.get(&xid).cloned()
    }
}

fn start_dbus_registrar(
    windows: RegistrarMap,
    waker: Option<WakeHandle>,
) -> Option<zbus::blocking::Connection> {
    let registrar = AppMenuRegistrar { windows, waker };
    zbus::blocking::connection::Builder::session()
        .ok()?
        .name("com.canonical.AppMenu.Registrar")
        .ok()?
        .serve_at("/com/canonical/AppMenu/Registrar", registrar)
        .ok()?
        .build()
        .ok()
}

fn subscriber_loop(
    current: Arc<Mutex<Option<ActiveGlobalMenu>>>,
    writer_slot: Arc<Mutex<Option<UnixStream>>>,
    registrar: RegistrarMap,
    waker: Option<WakeHandle>,
) {
    loop {
        let Some(path) = libluna_core::global_menu::socket_path() else {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        let Ok(mut stream) = UnixStream::connect(&path) else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        if stream.write_all(b"subscribe\n").is_err() {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if let Ok(writer) = stream.try_clone() {
            if let Ok(mut guard) = writer_slot.lock() {
                *guard = Some(writer);
            }
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let next = parse_broker_line(line.trim_end_matches(['\r', '\n']), &registrar);
                    if let Ok(mut slot) = current.lock() {
                        if *slot != next {
                            *slot = next;
                            drop(slot);
                            if let Some(w) = &waker {
                                w.wake();
                            }
                        }
                    }
                }
            }
        }
        if let Ok(mut guard) = writer_slot.lock() {
            *guard = None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Parses a single push line from Selene's `luna-menu` broker.
pub(crate) fn parse_broker_line(
    line: &str,
    registrar: &RegistrarMap,
) -> Option<ActiveGlobalMenu> {
    if line == "none" || line.is_empty() {
        return None;
    }
    let parts: Vec<&str> = line.splitn(6, '\t').collect();
    match parts.first().copied()? {
        "menu" if parts.len() >= 6 => {
            let pid: i32 = parts[1].parse().ok()?;
            let xid: u32 = parts[2].parse().unwrap_or(0);
            let app_id = parts[3].to_owned();
            let title = parts[4].to_owned();
            let mut menu = GlobalMenu::decode_wire(parts[5])?;
            if menu.app_name.trim().is_empty() {
                menu.app_name = friendly_app_name(&app_id, &title);
            }
            Some(ActiveGlobalMenu {
                pid,
                xid,
                app_id,
                title,
                menu,
                source: MenuSource::Native { pid },
            })
        }
        "active" if parts.len() >= 5 => {
            let pid: i32 = parts[1].parse().unwrap_or(0);
            let xid: u32 = parts[2].parse().unwrap_or(0);
            let app_id = parts[3].to_owned();
            let title = parts[4].to_owned();
            let app_name = friendly_app_name(&app_id, &title);

            if xid != 0 {
                let dbus_target = registrar.lock().ok().and_then(|map| map.get(&xid).cloned());
                if let Some((service, path)) = dbus_target {
                    if let Some(menu) = fetch_dbusmenu(&service, &path, &app_name) {
                        return Some(ActiveGlobalMenu {
                            pid,
                            xid,
                            app_id,
                            title,
                            menu,
                            source: MenuSource::DbusMenu { service, path },
                        });
                    }
                }
            }

            Some(ActiveGlobalMenu {
                pid,
                xid,
                app_id,
                title,
                menu: GlobalMenu::new(app_name),
                source: MenuSource::Fallback,
            })
        }
        _ => None,
    }
}

/// Derives a clean display name from an `app_id` (e.g. `eu.paganlinux.Luna.Files` -> `Files`)
/// or falls back to the window title.
pub fn friendly_app_name(app_id: &str, title: &str) -> String {
    let raw = app_id.trim();
    if !raw.is_empty() {
        let stripped = raw.strip_suffix(".desktop").unwrap_or(raw);
        let tail = stripped.rsplit('.').next().unwrap_or(stripped);
        let clean = tail.strip_prefix("luna-").unwrap_or(tail);
        let mut chars = clean.chars();
        if let Some(first) = chars.next() {
            let mut out = String::new();
            for c in first.to_uppercase() {
                out.push(c);
            }
            out.push_str(chars.as_str());
            return out;
        }
    }
    let t = title.trim();
    if !t.is_empty() {
        t.to_owned()
    } else {
        "Luna".to_owned()
    }
}

type DbusMenuLayout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn fetch_dbusmenu(service: &str, path: &str, app_name: &str) -> Option<GlobalMenu> {
    if path.is_empty() || path == "/" {
        return None;
    }
    let conn = crate::dbus::session()?;
    let _ = conn.call_method(
        Some(service),
        path,
        Some("com.canonical.dbusmenu"),
        "AboutToShow",
        &(0i32,),
    );
    let reply = conn
        .call_method(
            Some(service),
            path,
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0i32, 3i32, Vec::<String>::new()),
        )
        .ok()?;
    let (_, root): (u32, DbusMenuLayout) = reply.body().deserialize().ok()?;
    let mut menus = Vec::new();
    for child in &root.2 {
        let Ok(cloned) = child.try_clone() else {
            continue;
        };
        let Ok(node) = DbusMenuLayout::try_from(cloned) else {
            continue;
        };
        if let Some(top) = dbusmenu_top_node(&node) {
            menus.push(top);
        }
    }
    (!menus.is_empty()).then(|| GlobalMenu {
        app_name: app_name.to_owned(),
        menus,
    })
}

fn dbusmenu_str(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .map(str::to_owned)
}

fn dbusmenu_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    props.get(key).and_then(|v| bool::try_from(v).ok())
}

fn strip_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if let Some(&next) = chars.peek() {
                if next == '_' {
                    out.push('_');
                    chars.next();
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn dbusmenu_top_node(node: &DbusMenuLayout) -> Option<GlobalMenuTop> {
    let (_, props, children) = node;
    if !dbusmenu_bool(props, "visible").unwrap_or(true) {
        return None;
    }
    let label = strip_mnemonic(&dbusmenu_str(props, "label")?);
    if label.trim().is_empty() {
        return None;
    }
    let mut items = Vec::new();
    for child in children {
        let Ok(cloned) = child.try_clone() else {
            continue;
        };
        let Ok(sub) = DbusMenuLayout::try_from(cloned) else {
            continue;
        };
        collect_dbusmenu_items(&sub, &mut items);
    }
    Some(GlobalMenuTop { label, items })
}

fn collect_dbusmenu_items(node: &DbusMenuLayout, out: &mut Vec<GlobalMenuItem>) {
    let (id, props, children) = node;
    if !dbusmenu_bool(props, "visible").unwrap_or(true) {
        return;
    }
    if dbusmenu_str(props, "type").as_deref() == Some("separator") {
        out.push(GlobalMenuItem::Separator);
        return;
    }
    let label = dbusmenu_str(props, "label")
        .map(|s| strip_mnemonic(&s))
        .unwrap_or_default();
    let enabled = dbusmenu_bool(props, "enabled").unwrap_or(true);
    let checked = match props.get("toggle-state").and_then(|v| i32::try_from(v).ok()) {
        Some(1) => Some(true),
        Some(0) => Some(false),
        _ => None,
    };
    if !label.trim().is_empty() {
        if !children.is_empty() {
            out.push(GlobalMenuItem::Section(label));
            for child in children {
                if let Ok(cloned) = child.try_clone() {
                    if let Ok(sub) = DbusMenuLayout::try_from(cloned) {
                        collect_dbusmenu_items(&sub, out);
                    }
                }
            }
        } else {
            out.push(GlobalMenuItem::Action {
                id: id.to_string(),
                label,
                shortcut: None,
                enabled,
                checked,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_native_and_fallback_broker_lines() {
        let reg: RegistrarMap = Arc::new(Mutex::new(HashMap::new()));
        let menu = GlobalMenu::new("Pliki")
            .menu("Plik", vec![GlobalMenuItem::action("new_tab", "Nowa karta")]);
        let line = format!(
            "menu\t1234\t0\teu.paganlinux.Luna.Files\tDom\t{}",
            menu.encode_wire()
        );
        let parsed = parse_broker_line(&line, &reg).expect("native menu");
        assert_eq!(parsed.pid, 1234);
        assert_eq!(parsed.source, MenuSource::Native { pid: 1234 });
        assert_eq!(parsed.menu, menu);

        let fallback = parse_broker_line("active\t5678\t0\tluna-terminal\tBash", &reg).unwrap();
        assert_eq!(fallback.source, MenuSource::Fallback);
        assert_eq!(fallback.menu.app_name, "Terminal");

        assert!(parse_broker_line("none", &reg).is_none());
    }

    #[test]
    fn strip_mnemonic_removes_single_underscores_and_keeps_escaped() {
        assert_eq!(strip_mnemonic("_File"), "File");
        assert_eq!(strip_mnemonic("Save _As…"), "Save As…");
        assert_eq!(strip_mnemonic("foo__bar"), "foo_bar");
    }
}
