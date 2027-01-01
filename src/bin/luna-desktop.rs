//! Pulpit Luny — ikony plików, folderów i skrótów `.desktop`.
//!
//! Działa jako powierzchnia warstwowa **pod oknami** (`Layer::Background`):
//! rysuje tylko ikony, a resztę zostawia przezroczystą, więc tapeta kompozytora
//! pozostaje widoczna. Kliknięcia w puste miejsce nie przechodzą do okien —
//! pulpit jest warstwą najniższą, więc nic pod nim nie ma.
//!
//! Zachowanie:
//! - dwuklik otwiera plik (`gio open`), folder (`luna-files`) albo skrót (`gio launch`),
//! - przeciągnięcie ikony zmienia jej pozycję (zapis w `desktop.conf`),
//! - `Shift` + przeciągnięcie wysyła plik do innej aplikacji (Wayland DnD),
//! - upuszczenie plików z Plików kopiuje/przenosi je na pulpit,
//! - klik prawym przyciskiem otwiera menu kontekstowe.
//!
//! Uruchom: `cargo run -p luna --bin luna-desktop`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use libluna_core::desktop::{self, DesktopEntry, DesktopItemKind, DesktopSettings};
use libluna_core::{
    ButtonState, Event, PanelPosition, PanelSettings, Point, PointerButton, Rect, ScrollEvent,
    Size, Theme,
};
use libluna_i18n::LunaI18n;
use libluna_platform::{run, AppConfig, Frame, InputRegion, LayerConfig, WakeHandle};
use libluna_plugins::{Placement, RenderedWidget};
use libluna_render::TextLayout;
use libluna_widgets::PaintCtx;
use luna::desktop as view;
use luna::monitors::{self, Direction, Monitor};
use luna::panel::{self, THICKNESS};
use luna::plugins::PluginHost;

/// Margines pulpitu względem krawędzi ekranu.
const MARGIN: f64 = 16.0;
/// Odstęp między kliknięciami traktowanymi jako dwuklik.
const DOUBLE_CLICK: Duration = Duration::from_millis(420);
/// Próg ruchu rozpoczynający przeciąganie.
const DRAG_THRESHOLD: f64 = 6.0;
/// Fallback interval for directory rescans when `inotify` is unavailable.
const RESCAN_FALLBACK: Duration = Duration::from_secs(5);
/// Refresh cadence for desktop Lua widgets when at least one widget is active.
const PLUGIN_WIDGET_TICK: Duration = Duration::from_secs(15);

/// Pozycja menu kontekstowego.
struct Menu {
    at: Point,
    target: Option<usize>,
    /// Identyfikator wtyczki, gdy menu otwarto na widżecie pulpitu.
    widget: Option<String>,
    rows: Vec<MenuRow>,
}

struct MenuRow {
    label: String,
    action: MenuAction,
}

#[derive(Clone, Copy)]
enum MenuAction {
    Open,
    ShowInFiles,
    Trash,
    NewFolder,
    Refresh,
    RestoreHidden,
    OpenWidget,
    RemoveWidget,
    MoveWidgetTo(usize),
    MoveIconTo(usize),
}

/// Trwające wciśnięcie przycisku na ikonie.
struct Press {
    index: Option<usize>,
    start: Point,
    dragging: bool,
    shift: bool,
    exported: bool,
}

/// Trwające przeciąganie widgetu wtyczki na pulpicie.
struct WidgetDrag {
    plugin_id: String,
    offset: Point,
    current: Point,
    start_pointer: Point,
    moved: bool,
}

struct DesktopApp {
    /// Instancja tłumaczeń pulpitu.
    i18n: Rc<RefCell<LunaI18n>>,
    /// Indeks monitora tej instancji (z `LUNA_OUTPUT`); wybiera foldery i pozycje.
    ///
    /// Monitor index for this instance (from `LUNA_OUTPUT`); selects folders and positions.
    output: usize,
    settings: DesktopSettings,
    /// Położenie paska (góra/dół/lewo/prawo) — ikony nie mogą wchodziç pod panel.
    panel: PanelSettings,
    positions: desktop::DesktopPositions,
    /// Ikony ukryte tylko na tym monitorze (`hide:<ścieżka>` w pliku stanu).
    ///
    /// Entries hidden on this monitor only.
    hidden: BTreeSet<PathBuf>,
    entries: Vec<DesktopEntry>,
    next_scan: Instant,
    /// Ostatnia znana modyfikacja `desktop.conf` (zmiany z Ustawień).
    settings_stamp: Option<std::time::SystemTime>,
    /// Ostatnia znana modyfikacja pliku stanu tego monitora.
    state_stamp: Option<std::time::SystemTime>,
    /// Ostatni rozmiar powierzchni monitora.
    size: Size,
    scroll: f64,
    pointer: Option<Point>,

    hovered: Option<usize>,
    selected: Option<usize>,
    last_click: Option<(usize, Instant)>,
    press: Option<Press>,
    menu: Option<Menu>,
    /// Pliki przeciągane nad pulpit (podświetlenie miejsca docelowego).
    drop_hint: Option<Point>,
    /// Wtyczki Lua z widgetami pulpitu (`desktop`).
    plugin_host: PluginHost,
    widgets: Vec<RenderedWidget>,
    widget_rects: Vec<Rect>,
    widget_drag: Option<WidgetDrag>,
}

impl DesktopApp {
    /// Domyślny pulpit (testy) — angielska instancja i18n.
    fn new() -> Self {
        Self::new_with_i18n(Rc::new(RefCell::new(luna::i18n::new("en"))))
    }

    /// Pulpit z własną instancją i18n.
    fn new_with_i18n(i18n: Rc<RefCell<LunaI18n>>) -> Self {
        // Sesja uruchamia po jednej instancji pulpitu na monitor (`LUNA_OUTPUT`).
        //
        // The session launches one desktop instance per monitor (`LUNA_OUTPUT`).
        let output = std::env::var("LUNA_OUTPUT")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let settings = DesktopSettings::load();
        let state = desktop::load_state_for(output);
        Self {
            i18n,
            positions: state.positions,
            hidden: state.hidden,
            output,
            settings,
            panel: PanelSettings::load(),
            entries: Vec::new(),
            next_scan: Instant::now(),
            settings_stamp: settings_stamp(),
            state_stamp: desktop_state_stamp(output),
            size: Size::new(0.0, 0.0),
            scroll: 0.0,
            pointer: None,
            hovered: None,
            selected: None,
            last_click: None,
            press: None,
            menu: None,
            drop_hint: None,
            plugin_host: PluginHost::new(),
            widgets: Vec::new(),
            widget_rects: Vec::new(),
            widget_drag: None,
        }
    }

    /// Odświeża widgety wtyczek i ich prostokąty (z zapisanymi pozycjami).
    fn refresh_widgets(&mut self, size: Size) {
        self.plugin_host.reload_if_changed_now();
        let locale = self.i18n.borrow().language_code().to_owned();
        let mut widgets = self.plugin_host.render(Placement::Desktop, &locale);
        // Każdy widget pulpitu należy do jednego monitora (domyślnie głównego),
        // a zmiany z menu kontekstowego działają natychmiast, bez czekania na
        // przeliczenie w wątku roboczym.
        let primary = monitors::primary_index(&monitors::runtime());
        let prefs = self.plugin_host.manager().prefs().clone();
        widgets.retain(|widget| {
            let Some(plugin) = self.plugin_host.manager().plugin(&widget.plugin_id) else {
                return false;
            };
            prefs
                .preference(&widget.plugin_id)
                .allows_placement(Placement::Desktop, &plugin.manifest.placements)
                && prefs.desktop_output(&widget.plugin_id, primary) == self.output
        });
        // Na małym ekranie (np. 1024×768) karty automatycznie przechodzą w tryb
        // kompaktowy, żeby wszystkie zmieściły się w obszarze roboczym.
        let area =
            luna::plugins::desktop_work_area(size, self.panel.position == PanelPosition::Bottom);
        if area.height() < 820.0 || area.width() < 1280.0 {
            for widget in &mut widgets {
                widget.style.compact = true;
            }
        }
        self.widgets = widgets;
        self.recompute_widget_rects(size);
    }

    fn recompute_widget_rects(&mut self, size: Size) {
        let mut positions = std::collections::HashMap::new();
        for widget in &self.widgets {
            if let Some(position) = self
                .plugin_host
                .manager()
                .prefs()
                .desktop_position(self.output, &widget.plugin_id)
            {
                positions.insert(widget.plugin_id.clone(), position);
            }
        }
        let panel_on_bottom = self.panel.position == PanelPosition::Bottom;
        let dragging = self
            .widget_drag
            .as_ref()
            .map(|drag| (drag.plugin_id.as_str(), drag.current));
        self.widget_rects = luna::plugins::desktop_widget_rects(
            size,
            &self.widgets,
            panel_on_bottom,
            &positions,
            dragging,
        );
    }

    fn widget_at(&self, point: Point) -> Option<usize> {
        self.widget_rects
            .iter()
            .position(|rect| rect.contains(point))
    }

    fn finish_widget_drag(&mut self, size: Size, at: Option<Point>) {
        if let (Some(drag), Some(at)) = (self.widget_drag.as_mut(), at) {
            drag.current = Point::new(at.x - drag.offset.x, at.y - drag.offset.y);
            if distance(drag.start_pointer, at) > 3.0 {
                drag.moved = true;
            }
        }
        self.recompute_widget_rects(size);
        let Some(drag) = self.widget_drag.take() else {
            return;
        };
        if !drag.moved {
            // Kliknięcie bez przeciągania otwiera okno szczegółów wtyczki.
            let _ = std::process::Command::new("luna-plugin-view")
                .arg("--plugin")
                .arg(&drag.plugin_id)
                .spawn();
            return;
        }
        // Upuszczenie za krawędzią monitora przenosi widget na sąsiedni ekran.
        if let (Some(at), Some((fx, fy))) = (at, self.widget_fraction(&drag.plugin_id)) {
            let monitors = monitors::runtime();
            if let Some((target, direction)) =
                monitors::neighbor_at(&monitors, self.output, size.width, size.height, at.x, at.y)
            {
                let (fx, fy) = match direction {
                    Direction::Left => (1.0, fy),
                    Direction::Right => (0.0, fy),
                    Direction::Up => (fx, 1.0),
                    Direction::Down => (fx, 0.0),
                };
                self.move_widget_to_output(&drag.plugin_id, target, fx, fy);
                return;
            }
        }
        let Some((fx, fy)) = self.widget_fraction(&drag.plugin_id) else {
            return;
        };
        self.plugin_host
            .manager_mut()
            .prefs_mut()
            .set_desktop_position(self.output, &drag.plugin_id, fx, fy);
        let _ = self.plugin_host.manager().save_prefs();
    }

    /// Położenie widgetu jako ułamek (0..1) obszaru roboczego monitora.
    fn widget_fraction(&self, plugin_id: &str) -> Option<(f64, f64)> {
        let index = self
            .widgets
            .iter()
            .position(|widget| widget.plugin_id == plugin_id)?;
        let rect = *self.widget_rects.get(index)?;
        let widget = &self.widgets[index];
        let height = luna::plugins::widget_height_styled(&widget.view, widget.style.compact);
        let panel_on_bottom = self.panel.position == PanelPosition::Bottom;
        let area = luna::plugins::desktop_work_area(self.size, panel_on_bottom);
        let usable_x = (self.size.width - rect.width()).max(0.0);
        let usable_y = (area.bottom() - height - area.y()).max(0.0);
        let fx = if usable_x > 0.0 {
            (rect.x() / usable_x).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fy = if usable_y > 0.0 {
            ((rect.y() - area.y()) / usable_y).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some((fx, fy))
    }

    /// Przenosi widget wtyczki na monitor `output` i zapisuje preferencje.
    fn move_widget_to_output(&mut self, plugin_id: &str, output: usize, fx: f64, fy: f64) {
        {
            let prefs = self.plugin_host.manager_mut().prefs_mut();
            prefs.set_desktop_output(plugin_id, output);
            prefs.set_desktop_position(output, plugin_id, fx, fy);
            prefs.clear_desktop_position(self.output, plugin_id);
        }
        let _ = self.plugin_host.manager().save_prefs();
        self.plugin_host.apply_prefs_change();
        self.refresh_widgets(self.size);
    }

    /// Usuwa widget z pulpitu (wyłącza placement `desktop` wtyczki).
    fn remove_widget(&mut self, plugin_id: &str) {
        let Some(available) = self
            .plugin_host
            .manager()
            .plugin(plugin_id)
            .map(|plugin| plugin.manifest.placements.clone())
        else {
            return;
        };
        {
            let prefs = self.plugin_host.manager_mut().prefs_mut();
            prefs.set_placement(plugin_id, Placement::Desktop, &available, false);
            prefs.clear_desktop_position(self.output, plugin_id);
        }
        let _ = self.plugin_host.manager().save_prefs();
        self.plugin_host.apply_prefs_change();
        self.refresh_widgets(self.size);
    }

    /// Siatka docelowego monitora (kolumny, wiersze) — do klamrowania pozycji ikony.
    fn grid_for_monitor(&self, monitor: Option<&Monitor>) -> (i32, i32) {
        let size = monitor
            .map(|monitor| Size::new(monitor.width, monitor.height))
            .unwrap_or(self.size);
        let content = panel::content_rect(size, THICKNESS, self.panel.position);
        let area = Rect::from_xywh(
            content.x() + MARGIN,
            content.y() + MARGIN,
            (content.width() - 2.0 * MARGIN).max(1.0),
            (content.height() - 2.0 * MARGIN).max(1.0),
        );
        let grid = self.settings.grid.max(64.0) as f64;
        (
            view::columns(area, grid).max(1) as i32,
            view::rows(area, grid).max(1) as i32,
        )
    }

    /// Przenosi ikonę na monitor `target` (wspólny katalog = ukrycie na źródle).
    fn move_icon_to_monitor(&mut self, path: PathBuf, target: usize, col: i32, row: i32) {
        let monitors = monitors::runtime();
        let (cols, rows) = self.grid_for_monitor(monitors.get(target));
        let col = col.clamp(0, cols - 1);
        let row = row.clamp(0, rows - 1);
        let target_folders = self.settings.folders_for(target).to_vec();
        let shared = path
            .parent()
            .is_some_and(|parent| target_folders.iter().any(|folder| folder == parent));
        let dest = if shared {
            path.clone()
        } else {
            let Some(folder) = target_folders.first().cloned() else {
                return;
            };
            let Some(moved) = move_file_to_folder(&path, &folder) else {
                return;
            };
            moved
        };
        let mut target_state = desktop::load_state_for(target);
        target_state.hidden.remove(&dest);
        target_state.positions.insert(dest, (col, row));
        if desktop::save_state_for(target, &target_state).is_err() {
            return;
        }
        self.positions.remove(&path);
        if shared {
            self.hidden.insert(path);
        }
        self.save_positions();
        self.rescan();
    }

    /// Instancja tłumaczeń pulpitu.
    fn i18n(&self) -> &Rc<RefCell<LunaI18n>> {
        &self.i18n
    }

    /// Tłumaczy klucz w instancji i18n pulpitu.
    fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_owned()
    }

    /// Tłumaczy klucz z podstawieniem `{argumentów}`.
    #[allow(dead_code)]
    fn tr_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.borrow().tr_args(key, args)
    }

    /// Obszar siatki (obok paska Luny, z marginesami).
    fn area(&self, size: Size) -> Rect {
        let content = panel::content_rect(size, THICKNESS, self.panel.position);
        Rect::from_xywh(
            content.x() + MARGIN,
            content.y() + MARGIN,
            (content.width() - 2.0 * MARGIN).max(1.0),
            (content.height() - 2.0 * MARGIN).max(1.0),
        )
    }

    /// Obszar układania z uwzględnieniem przewijania i liczby wpisów.
    fn layout(&self, size: Size) -> (Vec<view::Placed>, Rect) {
        let area = self.area(size);
        let grid = self.settings.grid.max(64.0) as f64;
        let cols = view::columns(area, grid);
        let needed_rows = self.entries.len().div_ceil(cols.max(1));
        let content_h = (needed_rows as f64 * grid).max(area.height());
        let content = Rect::from_xywh(area.x(), area.y() - self.scroll, area.width(), content_h);
        let placed = view::layout(&self.entries, content, &self.settings, &self.positions);
        (placed, area)
    }

    fn max_scroll(&self, size: Size) -> f64 {
        let area = self.area(size);
        let grid = self.settings.grid.max(64.0) as f64;
        let cols = view::columns(area, grid);
        let needed_rows = self.entries.len().div_ceil(cols.max(1));
        (needed_rows as f64 * grid - area.height()).max(0.0)
    }

    /// Katalogi widoczne na tym monitorze (własne `folder@N` albo lista globalna).
    fn folders(&self) -> &[std::path::PathBuf] {
        self.settings.folders_for(self.output)
    }

    fn rescan(&mut self) {
        // Domyślny katalog pulpitu może jeszcze nie istnieć (świeże konto) —
        // tworzymy go, żeby „Dodaj do pulpitu” i upuszczanie plików miały cel.
        if let Some(first) = self.folders().first().cloned() {
            if !first.is_dir() {
                let _ = std::fs::create_dir_all(&first);
            }
        }
        let stamp = settings_stamp();
        let state_stamp = desktop_state_stamp(self.output);
        if stamp != self.settings_stamp || state_stamp != self.state_stamp {
            // Zmiana z Ustawień albo z drugiego monitora (np. przeniesienie ikony).
            self.settings = DesktopSettings::load();
            let state = desktop::load_state_for(self.output);
            self.positions = state.positions;
            self.hidden = state.hidden;
            self.settings_stamp = stamp;
            self.state_stamp = state_stamp;
        }
        // Położenie panelu może się zmienić bez restartu pulpitu.
        self.panel = PanelSettings::load();
        let folders = self.folders().to_vec();
        self.entries = desktop::scan(&folders)
            .into_iter()
            .filter(|entry| !self.hidden.contains(&entry.path))
            .collect();
        self.next_scan = Instant::now() + RESCAN_FALLBACK;
    }

    fn save_positions(&mut self) {
        // Osobny plik na monitor — instancje nie nadpisują sobie układu.
        //
        // A per-monitor file, so instances never clobber each other's layout.
        let state = desktop::DesktopState {
            positions: self.positions.clone(),
            hidden: self.hidden.clone(),
        };
        let _ = desktop::save_state_for(self.output, &state);
        self.state_stamp = desktop_state_stamp(self.output);
    }

    /// Czy ikona pochodzi z katalogu widocznego też na innym monitorze?
    ///
    /// Wtedy „usuń” chowa ją lokalnie, zamiast kasowaæ wspólny plik.
    ///
    /// True when this entry's folder is also shown on another monitor; deleting
    /// then hides it locally instead of trashing the shared file.
    fn is_shared(&self, item: &view::Placed) -> bool {
        let Some(parent) = item.entry.path.parent() else {
            return false;
        };
        let count = monitor_count();
        (0..count)
            .filter(|output| *output != self.output)
            .any(|output| {
                self.settings
                    .folders_for(output)
                    .iter()
                    .any(|folder| folder == parent)
            })
    }

    fn open_at(&self, index: Option<usize>, placed: &[view::Placed]) {
        if let Some(item) = index.and_then(|i| placed.get(i)) {
            view::open(&item.entry);
        }
    }

    fn menu_for(&self, target: Option<usize>, at: Point, placed: &[view::Placed]) -> Menu {
        let mut rows = Vec::new();
        match target.and_then(|i| placed.get(i)) {
            Some(item) => {
                rows.push(MenuRow {
                    label: self.tr("Open"),
                    action: MenuAction::Open,
                });
                if item.entry.kind != DesktopItemKind::Dir {
                    rows.push(MenuRow {
                        label: self.tr("Show in Files"),
                        action: MenuAction::ShowInFiles,
                    });
                }
                rows.push(MenuRow {
                    label: if self.is_shared(item) {
                        self.tr("Remove from This Desktop")
                    } else {
                        self.tr("Move to Trash")
                    },
                    action: MenuAction::Trash,
                });
                for (index, monitor) in monitors::runtime().iter().enumerate() {
                    if index == self.output {
                        continue;
                    }
                    rows.push(MenuRow {
                        label: self.tr_args("Move to {monitor}", &[("monitor", &monitor.name)]),
                        action: MenuAction::MoveIconTo(index),
                    });
                }
            }
            None => {
                rows.push(MenuRow {
                    label: self.tr("New Folder"),
                    action: MenuAction::NewFolder,
                });
                rows.push(MenuRow {
                    label: self.tr("Refresh"),
                    action: MenuAction::Refresh,
                });
                if !self.hidden.is_empty() {
                    rows.push(MenuRow {
                        label: self.tr("Restore Hidden Icons"),
                        action: MenuAction::RestoreHidden,
                    });
                }
            }
        }
        Menu {
            at,
            target,
            widget: None,
            rows,
        }
    }

    /// Menu kontekstowe widżetu wtyczki na pulpicie.
    fn widget_menu_for(&self, plugin_id: &str, at: Point) -> Menu {
        let mut rows = vec![MenuRow {
            label: self.tr("Open"),
            action: MenuAction::OpenWidget,
        }];
        let monitors = monitors::runtime();
        if monitors.len() > 1 {
            for (index, monitor) in monitors.iter().enumerate() {
                if index == self.output {
                    continue;
                }
                rows.push(MenuRow {
                    label: self.tr_args("Move to {monitor}", &[("monitor", &monitor.name)]),
                    action: MenuAction::MoveWidgetTo(index),
                });
            }
        }
        rows.push(MenuRow {
            label: self.tr("Remove Widget"),
            action: MenuAction::RemoveWidget,
        });
        Menu {
            at,
            target: None,
            widget: Some(plugin_id.to_owned()),
            rows,
        }
    }

    fn run_menu_action(&mut self, action: MenuAction, placed: &[view::Placed]) {
        let target = self.menu.as_ref().and_then(|menu| menu.target);
        let widget = self.menu.as_ref().and_then(|menu| menu.widget.clone());
        match action {
            MenuAction::Open => self.open_at(target, placed),
            MenuAction::ShowInFiles => {
                if let Some(item) = target.and_then(|i| placed.get(i)) {
                    let _ = std::process::Command::new("luna-files")
                        .arg(&item.entry.path)
                        .spawn();
                }
            }
            MenuAction::Trash => {
                if let Some(item) = target.and_then(|i| placed.get(i)) {
                    let path = item.entry.path.clone();
                    if self.is_shared(item) {
                        // Wspólny katalog: ukryj tylko na tym monitorze.
                        //
                        // Shared folder: hide on this monitor only.
                        self.hidden.insert(path);
                    } else {
                        let _ = view::trash(&path);
                        self.positions.remove(&path);
                        self.hidden.remove(&path);
                    }
                    self.save_positions();
                }
            }
            MenuAction::NewFolder => {
                if let Some(folder) = self.folders().first().cloned() {
                    let i18n = self.i18n();
                    let _ = view::new_folder(&folder, &i18n.borrow());
                }
            }
            MenuAction::Refresh => {}
            MenuAction::RestoreHidden => {
                self.hidden.clear();
                self.save_positions();
            }
            MenuAction::OpenWidget => {
                if let Some(id) = widget.as_deref() {
                    let _ = std::process::Command::new("luna-plugin-view")
                        .arg("--plugin")
                        .arg(id)
                        .spawn();
                }
            }
            MenuAction::RemoveWidget => {
                if let Some(id) = widget.as_deref() {
                    self.remove_widget(id);
                }
            }
            MenuAction::MoveWidgetTo(output) => {
                if let Some(id) = widget.as_deref() {
                    if let Some((fx, fy)) = self.widget_fraction(id) {
                        self.move_widget_to_output(id, output, fx, fy);
                    }
                }
            }
            MenuAction::MoveIconTo(output) => {
                if let Some(item) = target.and_then(|i| placed.get(i)) {
                    let path = item.entry.path.clone();
                    let (col, row) = (item.col, item.row);
                    self.move_icon_to_monitor(path, output, col, row);
                }
            }
        }
        self.menu = None;
        self.rescan();
    }

    fn handle(&mut self, frame: &mut Frame, placed: &[view::Placed]) {
        let size = frame.size;
        self.size = size;
        for event in frame.events {
            match event {
                Event::PointerMotion { position, .. } => {
                    self.pointer = Some(*position);
                    if self.widget_drag.is_some() {
                        if let Some(drag) = self.widget_drag.as_mut() {
                            if distance(drag.start_pointer, *position) > 3.0 {
                                drag.moved = true;
                            }
                            drag.current =
                                Point::new(position.x - drag.offset.x, position.y - drag.offset.y);
                        }
                        self.hovered = None;
                        self.recompute_widget_rects(size);
                        continue;
                    }
                    if let Some(press) = &mut self.press {
                        if !press.dragging && distance(press.start, *position) > DRAG_THRESHOLD {
                            press.dragging = true;
                        }
                        if press.dragging && press.shift && !press.exported {
                            if let Some(index) = press.index {
                                if let Some(item) = placed.get(index) {
                                    frame.start_file_drag(vec![item.entry.path.clone()]);
                                    press.exported = true;
                                }
                            }
                        }
                    } else {
                        self.hovered = view::hit_test(placed, *position);
                    }
                }
                Event::PointerLeave => {
                    self.pointer = None;
                    self.hovered = None;
                }
                Event::PointerButton(button) => {
                    if button.button != PointerButton::Left && button.button != PointerButton::Right
                    {
                        continue;
                    }
                    if button.state != ButtonState::Pressed {
                        if self.widget_drag.is_some() {
                            self.finish_widget_drag(size, Some(button.position));
                            continue;
                        }
                        self.release(frame, placed, button.position);
                        continue;
                    }
                    // Klik w otwarte menu: wykonaj pozycję albo zamknij.
                    if let Some(menu) = &self.menu {
                        let rect = menu_rect(menu, size, &frame.theme, frame.text);
                        if let Some(index) = menu_item_at(rect, &menu.rows, button.position) {
                            let action = menu.rows[index].action;
                            self.run_menu_action(action, placed);
                        } else {
                            self.menu = None;
                        }
                        continue;
                    }
                    if let Some(index) = self.widget_at(button.position) {
                        self.selected = None;
                        self.hovered = None;
                        self.last_click = None;
                        self.press = None;
                        if button.button == PointerButton::Left {
                            let rect = self.widget_rects[index];
                            if let Some(widget) = self.widgets.get(index) {
                                self.widget_drag = Some(WidgetDrag {
                                    plugin_id: widget.plugin_id.clone(),
                                    offset: Point::new(
                                        button.position.x - rect.x(),
                                        button.position.y - rect.y(),
                                    ),
                                    current: Point::new(rect.x(), rect.y()),
                                    start_pointer: button.position,
                                    moved: false,
                                });
                            }
                        } else if let Some(widget) = self.widgets.get(index) {
                            self.menu =
                                Some(self.widget_menu_for(&widget.plugin_id, button.position));
                        }
                        continue;
                    }
                    let hit = view::hit_test(placed, button.position);
                    if button.button == PointerButton::Right {
                        self.selected = hit;
                        self.menu = Some(self.menu_for(hit, button.position, placed));
                        continue;
                    }
                    self.selected = hit;
                    self.press = Some(Press {
                        index: hit,
                        start: button.position,
                        dragging: false,
                        shift: button.modifiers.shift,
                        exported: false,
                    });
                    if hit.is_none() {
                        self.last_click = None;
                    }
                }
                Event::Scroll(ScrollEvent { dy, .. }) => {
                    let max = self.max_scroll(size);
                    self.scroll = (self.scroll + dy).clamp(0.0, max);
                }
                Event::DragHover { position, .. } => self.drop_hint = Some(*position),
                Event::DragLeave => self.drop_hint = None,
                Event::Drop { paths, copy, .. } => {
                    self.drop_hint = None;
                    if let Some(folder) = self.folders().first().cloned() {
                        if view::drop_paths(paths, &folder, *copy) > 0 {
                            self.rescan();
                        }
                    }
                }
                _ => {}
            }
        }
        // Przewijanie mogło się zmniejszyć po usunięciu plików.
        let max = self.max_scroll(size);
        self.scroll = self.scroll.clamp(0.0, max);
    }

    fn release(&mut self, frame: &mut Frame, placed: &[view::Placed], at: Point) {
        let Some(press) = self.press.take() else {
            return;
        };
        if press.exported {
            return;
        }
        if press.dragging {
            // Przeciągnięcie w obrębie pulpitu: przenieś ikonę do komórki pod kursorem.
            if let Some(index) = press.index {
                if let Some(item) = placed.get(index) {
                    // Upuszczenie za krawędzią monitora przenosi ikonę na sąsiedni ekran.
                    let monitors = monitors::runtime();
                    if let Some((target, direction)) = monitors::neighbor_at(
                        &monitors,
                        self.output,
                        frame.size.width,
                        frame.size.height,
                        at.x,
                        at.y,
                    ) {
                        let (cols, rows) = self.grid_for_monitor(monitors.get(target));
                        let scaled_col =
                            ((at.x / frame.size.width.max(1.0)) * cols as f64).floor() as i32;
                        let scaled_row =
                            ((at.y / frame.size.height.max(1.0)) * rows as f64).floor() as i32;
                        let (col, row) = match direction {
                            Direction::Left => (cols - 1, scaled_row.clamp(0, rows - 1)),
                            Direction::Right => (0, scaled_row.clamp(0, rows - 1)),
                            Direction::Up => (scaled_col.clamp(0, cols - 1), rows - 1),
                            Direction::Down => (scaled_col.clamp(0, cols - 1), 0),
                        };
                        let path = item.entry.path.clone();
                        self.move_icon_to_monitor(path, target, col, row);
                        return;
                    }
                    let grid = self.settings.grid.max(64.0) as f64;
                    let area = self.area(frame.size);
                    let col = ((at.x - area.x()) / grid).floor() as i32;
                    let row = ((at.y + self.scroll - area.y()) / grid).floor() as i32;
                    if col >= 0 && row >= 0 {
                        self.positions.insert(item.entry.path.clone(), (col, row));
                        self.save_positions();
                    }
                }
            }
            return;
        }
        // Klik bez ruchu: zaznacz albo otwórz przy dwukliku.
        if let Some(index) = press.index {
            let now = Instant::now();
            let double = self
                .last_click
                .map(|(last, when)| last == index && now.duration_since(when) <= DOUBLE_CLICK)
                .unwrap_or(false);
            self.selected = Some(index);
            if double {
                self.open_at(Some(index), placed);
                self.last_click = None;
            } else {
                self.last_click = Some((index, now));
            }
        }
    }

    fn paint(&self, ctx: &mut PaintCtx, placed: &[view::Placed], size: Size) {
        view::paint(
            ctx,
            placed,
            &self.settings,
            self.hovered,
            self.selected,
            self.press
                .as_ref()
                .filter(|p| p.dragging && !p.exported)
                .and_then(|p| p.index)
                .zip(self.pointer),
        );
        if let Some(menu) = &self.menu {
            paint_menu(ctx, menu, size, &self.pointer);
        }
        if let Some(point) = self.drop_hint {
            // Delikatna ramka miejsca docelowego upuszczenia.
            let side = self.settings.grid.max(64.0) as f64;
            let cell = Rect::from_xywh(point.x - side / 2.0, point.y - side / 2.0, side, side);
            ctx.scene.stroke_rounded_rect(
                cell,
                ctx.theme.radius.medium,
                2.0,
                ctx.theme.colors.accent.with_alpha(0.8),
            );
        }
    }
}

fn settings_stamp() -> Option<std::time::SystemTime> {
    libluna_core::config::config_file("desktop.conf")
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

/// Modyfikacja pliku stanu pulpitu danego monitora (`desktop-positions-N.conf`).
fn desktop_state_stamp(output: usize) -> Option<std::time::SystemTime> {
    libluna_core::config::config_file(&format!("desktop-positions-{output}.conf"))
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

/// Przenosi plik/katalog do `target_dir`, nadając unikalną nazwę przy kolizji.
fn move_file_to_folder(source: &std::path::Path, target_dir: &std::path::Path) -> Option<PathBuf> {
    let name = source.file_name()?;
    let _ = std::fs::create_dir_all(target_dir);
    let mut target = target_dir.join(name);
    let mut n = 2;
    while target.exists() {
        let stem = name.to_string_lossy();
        let (base, ext) = match stem.rsplit_once('.') {
            Some((base, ext)) if !base.is_empty() => (base.to_owned(), format!(".{ext}")),
            _ => (stem.to_string(), String::new()),
        };
        target = target_dir.join(format!("{base}-{n}{ext}"));
        n += 1;
    }
    if std::fs::rename(source, &target).is_ok() {
        return Some(target);
    }
    let status = std::process::Command::new("cp")
        .arg("-a")
        .arg("--")
        .arg(source)
        .arg(&target)
        .status();
    if status.is_ok_and(|status| status.success()) {
        let _ = view::remove(source);
        Some(target)
    } else {
        None
    }
}

fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

/// Liczba monitorów zgłoszona przez Selene (`luna-outputs`); 1 gdy brak markera.
///
/// Monitor count from Selene's `luna-outputs` marker, falling back to 1.
fn monitor_count() -> usize {
    let dir = std::env::var_os("SELENE_MARKER_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from));
    dir.and_then(|dir| std::fs::read_to_string(dir.join("luna-outputs")).ok())
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or(1)
}

fn menu_rect(menu: &Menu, size: Size, theme: &Theme, text: &dyn TextLayout) -> Rect {
    const MIN_W: f64 = 200.0;
    const ROW_H: f64 = 32.0;
    const PAD: f64 = 6.0;
    let h = PAD * 2.0 + menu.rows.len() as f64 * ROW_H;
    // Szerokość z najdłuższej etykiety — tłumaczenia bywają dłuższe niż angielski.
    let label_w = menu
        .rows
        .iter()
        .map(|row| {
            text.measure(
                &row.label,
                theme.typography.body.size,
                libluna_core::style::weight::NORMAL,
            )
            .width
        })
        .fold(0.0, f64::max);
    let w = (label_w + 2.0 * 10.0 + 14.0).max(MIN_W);
    let x = menu.at.x.clamp(4.0, (size.width - w - 4.0).max(4.0));
    let y = menu.at.y.clamp(4.0, (size.height - h - 4.0).max(4.0));
    Rect::from_xywh(x, y, w, h)
}

fn menu_item_at(rect: Rect, rows: &[MenuRow], p: Point) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    const ROW_H: f64 = 32.0;
    const PAD: f64 = 6.0;
    let local = p.y - rect.y() - PAD;
    if local < 0.0 {
        return None;
    }
    let index = (local / ROW_H).floor() as usize;
    (index < rows.len()).then_some(index)
}

fn paint_menu(ctx: &mut PaintCtx, menu: &Menu, size: Size, pointer: &Option<Point>) {
    let t = ctx.theme;
    let rect = menu_rect(menu, size, t, ctx.text);
    ctx.scene
        .fill_rounded_rect(rect, t.radius.medium, t.colors.card_bg);
    ctx.scene
        .stroke_rounded_rect(rect, t.radius.medium, 1.0, t.colors.border);
    const ROW_H: f64 = 32.0;
    const PAD: f64 = 6.0;
    let hovered = pointer.and_then(|p| menu_item_at(rect, &menu.rows, p));
    for (i, row) in menu.rows.iter().enumerate() {
        let r = Rect::from_xywh(
            rect.x() + PAD,
            rect.y() + PAD + i as f64 * ROW_H,
            rect.width() - 2.0 * PAD,
            ROW_H,
        );
        if hovered == Some(i) {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let color = if matches!(row.action, MenuAction::Trash | MenuAction::RemoveWidget) {
            t.colors.error
        } else {
            t.colors.text
        };
        ctx.label_left(
            r.x() + 10.0,
            r.center().y,
            &row.label,
            t.typography.body.size,
            libluna_core::style::weight::NORMAL,
            color,
        );
    }
}

/// Watches desktop folders, Luna config dir and plugins dir via `inotify` so
/// `luna-desktop` sleeps with 0 wakeups instead of scanning `~/Desktop` every second.
fn spawn_desktop_watcher(dirs: Vec<PathBuf>, dirty: Arc<AtomicBool>, wake: WakeHandle) -> bool {
    let raw_fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if raw_fd < 0 {
        return false;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mask = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_MOVED_FROM
        | libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_DELETE_SELF;
    let mut watched = 0usize;
    for dir in dirs {
        let _ = std::fs::create_dir_all(&dir);
        let Ok(c_path) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
            continue;
        };
        let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c_path.as_ptr(), mask) };
        if wd >= 0 {
            watched += 1;
        }
    }
    if watched == 0 {
        return false;
    }
    let spawned = std::thread::Builder::new()
        .name("luna-desktop-watch".to_owned())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe {
                    libc::read(
                        fd.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
                dirty.store(true, Ordering::Release);
                wake.wake();
            }
        });
    spawned.is_ok()
}

fn watch_dirs_for(app: &DesktopApp) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = app.folders().to_vec();
    // Katalog konfiguracji Luny: `desktop.conf`, stan pulpitu monitora i prefs wtyczek.
    if let Some(dir) = libluna_core::config::config_dir() {
        dirs.push(dir);
    }
    dirs.push(app.plugin_host.manager().config_dir().to_path_buf());
    dirs.push(app.plugin_host.manager().plugins_dir().to_path_buf());
    dirs.sort();
    dirs.dedup();
    dirs
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Wielojęzyczność: własna instancja i18n pulpitu (język z Ustawień lub środowiska).
    let i18n = Rc::new(RefCell::new(luna::i18n::from_config()));
    let title = i18n.borrow().tr("Desktop").to_owned();
    let poll_i18n = Rc::clone(&i18n);

    let mut app = DesktopApp::new_with_i18n(i18n);
    let rescan_dirty = Arc::new(AtomicBool::new(true));
    let mut watcher_started = false;
    let mut has_inotify = false;
    let mut widgets_loaded = false;
    let mut last_size = Size::new(0.0, 0.0);
    let mut next_widget_refresh = Instant::now();
    let config = AppConfig::new(title)
        .poll(move || poll_i18n.borrow_mut().poll_config())
        .app_id("eu.paganlinux.Luna.Desktop")
        .layer(LayerConfig::background("luna-desktop"))
        .transparent(true)
        .initial_size(1, 1);
    run(config, move |frame| {
        if !watcher_started {
            watcher_started = true;
            let plugin_wake = frame.waker();
            app.plugin_host.set_waker(move || plugin_wake.wake());
            has_inotify = spawn_desktop_watcher(
                watch_dirs_for(&app),
                Arc::clone(&rescan_dirty),
                frame.waker(),
            );
        }
        let now = Instant::now();
        let dirty = rescan_dirty.swap(false, Ordering::AcqRel);
        if dirty || (!has_inotify && now >= app.next_scan) {
            app.rescan();
        }
        let size_changed = frame.size != last_size;
        last_size = frame.size;
        let (placed, _area) = app.layout(frame.size);
        let plugins_ready = app.plugin_host.take_ready();
        let refresh_due = !widgets_loaded
            || dirty
            || plugins_ready
            || size_changed
            || (!app.widgets.is_empty() && now >= next_widget_refresh);
        if refresh_due {
            app.refresh_widgets(frame.size);
            widgets_loaded = true;
            next_widget_refresh = now + PLUGIN_WIDGET_TICK;
        }
        app.handle(frame, &placed);
        // Cała powierzchnia przyjmuje kliknięcia — pulpit jest najniższą warstwą,
        // więc nie odbiera ich oknom (one mają wyższe `z`).
        frame.set_input_region(InputRegion::Rects(vec![Rect::from_xywh(
            0.0,
            0.0,
            frame.size.width.max(1.0),
            frame.size.height.max(1.0),
        )]));
        app.paint_in_frame(frame, &placed);
        // Podświetlenie ikony pod kursorem i podgląd przeciągania wymagają
        // klatki na ruch wskaźnika tylko wtedy, gdy na pulpicie są ikony/widgety/menu.
        let interactive = !placed.is_empty()
            || !app.widgets.is_empty()
            || app.menu.is_some()
            || app.press.is_some()
            || app.widget_drag.is_some();
        frame.set_motion_redraw(interactive);
        if !has_inotify {
            frame.request_frame_after(RESCAN_FALLBACK);
        } else if !app.widgets.is_empty() {
            frame.request_frame_after(PLUGIN_WIDGET_TICK);
        }
    })
}

impl DesktopApp {
    /// Rysuje klatkę, pożyczając scenę, motyw i silnik tekstu z `Frame`.
    fn paint_in_frame(&mut self, frame: &mut Frame, placed: &[view::Placed]) {
        let size = frame.size;
        self.size = size;
        self.recompute_widget_rects(size);
        let mut ctx = PaintCtx::new(&mut *frame.scene, &frame.theme, frame.text);
        self.paint(&mut ctx, placed, size);
        luna::plugins::paint_desktop_widgets(&mut ctx, &self.widgets, &self.widget_rects);
    }
}
