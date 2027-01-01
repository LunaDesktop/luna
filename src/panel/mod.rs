//! Panel górny i launcher środowiska Luna.
//!
//! Warstwa rysowania jest oddzielona od źródła danych ([`PanelState`], [`App`]), więc
//! panel można renderować headless (podglądy) oraz „na żywo” w sesji Selene.
//!
//! Panel ma po lewej **sam przycisk burger** (bez etykiety) — kliknięcie otwiera launcher.
//! Launcher to paleta w stylu spotlight: pole wyszukiwania, chipy kategorii,
//! lista aplikacji, ostatnie pliki oraz szybkie akcje (kalkulator, URL, sieć).

use libluna_core::holidays::{self, Holiday};
use libluna_core::style::weight;
use libluna_core::{Color, IconTheme, Point, Rect, Size, Theme};
use libluna_i18n::LunaI18n;
use libluna_render::{ImageData, TextEngine, TextLayout};
use libluna_widgets::{
    frosted_bg, glass, paint_icon_themed, paint_named_icon, paint_panel_edge, paint_panel_shadow,
    Hover, IconName, PaintCtx, Surface,
};

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::calendar::CalendarEvent;
use crate::network::WifiNetwork;
use crate::notifications::Notification;
use crate::power::PowerAction;
use crate::toplevels::Task;
use crate::tray::{TrayIcon, TrayItem, TrayMenuRow, TrayStatus};

pub mod dock;
pub mod global_menu;
pub mod launcher;
pub mod quick;

pub use dock::*;
pub use global_menu::*;
pub use launcher::*;
pub use quick::*;

/// Wysokość panelu (piksele logiczne).
pub const THICKNESS: f64 = 40.0;
/// Bok przycisku zasilania w pasku.
pub const POWER_BTN: f64 = 24.0;
/// Szerokość rozwijanego menu zasilania.
pub const POWER_MENU_W: f64 = 176.0;
/// Wysokość pozycji menu zasilania.
pub const POWER_ITEM_H: f64 = 34.0;

const GRID_CELL_H: f64 = 84.0;
const LIST_ROW_H: f64 = 56.0;
const CARD_W: f64 = 168.0;
const CARD_H: f64 = 200.0;

/// Akcja przełącznika w pasku (kliknięcie).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToggleAction {
    #[default]
    None,
    Wifi,
    Volume,
    /// Jasność ekranu (klik cyklicznie zmienia poziom).
    Brightness,
}

/// Przełącznik szybkiego dostępu (Wi-Fi, dźwięk, bateria…).
#[derive(Debug, Clone)]
pub struct Toggle {
    /// Pełna nazwa przełącznika (tytuł w popupie, np. SSID albo „Dźwięk”).
    /// **Nie** jest rysowana na pasku — pasek pokazuje same ikony.
    pub label: String,
    /// Krótka wartość obok ikony na pasku (np. „82%”); `None` = sama ikona.
    pub value: Option<String>,
    /// Ikona z pakietu Luny.
    pub icon: IconName,
    pub active: bool,
    /// Co robi klik (jeśli cokolwiek).
    pub action: ToggleAction,
}

/// Domyślna instancja tłumaczeń dla testów i podglądów (angielski).
fn default_i18n() -> Rc<RefCell<LunaI18n>> {
    Rc::new(RefCell::new(crate::i18n::new("en")))
}

/// Stan panelu — czyste dane, bez logiki okna (łatwe do testów i podglądów).
#[derive(Debug, Clone)]
pub struct PanelState {
    /// Instancja tłumaczeń należąca do panelu (nie do biblioteki).
    i18n: Rc<RefCell<LunaI18n>>,
    /// Tytuł aktywnego okna lub nazwa przestrzeni.
    pub title: String,
    /// Godzina, np. „14:32”.
    pub clock: String,
    /// Data, np. „pon, 10 paź”.
    pub date: String,
    /// Liczba przestrzeni roboczych.
    pub workspaces: usize,
    /// Indeks bieżącej przestrzeni roboczej.
    pub current_ws: usize,
    /// Przełączniki szybkiego dostępu.
    pub toggles: Vec<Toggle>,
    /// Nazwa zalogowanego użytkownika.
    pub user: String,
    /// Zdjęcie profilowe użytkownika (AccountsService / `~/.face`).
    pub avatar: Option<Arc<ImageData>>,
    /// Okna z kompozytora (`zwlr_foreign_toplevel`) — taskbar na pasku.
    pub tasks: Vec<Task>,
    /// Liczba powiadomień w historii (wysokość centrum powiadomień).
    pub notifications: usize,
    /// Liczba powiadomień, których użytkownik jeszcze nie widział w centrum
    /// (kropka przy zegarze znika po otwarciu centrum).
    pub unseen: usize,
    /// Pozycje system traya (StatusNotifierItem).
    pub tray: Vec<TrayItem>,
    /// Czy przy ikonach traya rysować też nazwy (`panel.conf: tray = labels`).
    pub tray_labels: bool,
    /// Wskaźniki bezpieczeństwa (mikrofon/kamera/sieć).
    pub security: SecurityIndicators,
    /// Wskaźnik, którego panel jest aktualnie otwarty (podświetlenie akcentem).
    pub active_indicator: Option<IndicatorKind>,
    /// Aktywne Global Menu wyświetlane po lewej stronie górnego paska (`None` = taskbar).
    pub global_menu: Option<libluna_core::GlobalMenu>,
    /// Aktualnie otwarta pozycja Global Menu (do podświetlenia na pasku).
    pub global_menu_open: Option<GlobalMenuBarHit>,
}

/// Cache zdjęcia profilowego — odświeżany co ~2 s, bez dekodowania PNG na każdą klatkę.
#[derive(Debug, Default)]
pub struct AvatarCache {
    path: Option<std::path::PathBuf>,
    modified: Option<std::time::SystemTime>,
    image: Option<Arc<ImageData>>,
}

impl AvatarCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ładuje zdjęcie, jeśli zmienił się plik (lub jeszcze go nie wczytano).
    pub fn refresh(&mut self, login: &str) {
        let path = libluna_services::accounts::avatar_path(login);
        let modified = path
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .and_then(|meta| meta.modified().ok());
        if self.path == path && self.modified == modified {
            return;
        }
        self.path = path.clone();
        self.modified = modified;
        self.image = path
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| libluna_render::wallpaper::decode_png(&bytes))
            .map(Arc::new);
    }

    pub fn image(&self) -> Option<Arc<ImageData>> {
        self.image.clone()
    }
}

/// Aktywne wskaźniki prywatności rysowane na pasku.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SecurityIndicators {
    pub microphone: bool,
    pub camera: bool,
    /// Sieć pokazujemy tylko gdy jest alert (prośba/odmowa), nie przy każdym dozwolonym połączeniu.
    pub network: bool,
    pub alert: bool,
}

impl SecurityIndicators {
    pub fn any(self) -> bool {
        self.microphone || self.camera || self.network
    }
}

/// Akcja w modalu zgody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityChoice {
    Allow,
    Deny,
}

/// Rozmieszczenie modala „Luna Security”.
#[derive(Debug, Clone, Copy)]
pub struct SecurityDialogLayout {
    pub card: Rect,
    pub allow: Rect,
    pub deny: Rect,
}

/// Modal jest wyśrodkowany pod paskiem; przy wąskim ekranie kurczy się do marginesów.
pub fn security_dialog_layout(size: Size, theme: &Theme) -> SecurityDialogLayout {
    let w = 560.0_f64.min((size.width - 64.0).max(360.0));
    let h = 222.0;
    let card = Rect::from_xywh(((size.width - w) / 2.0).max(16.0), THICKNESS + 72.0, w, h);
    let bw = 148.0;
    let bh = 36.0;
    let pad = theme.spacing.lg;
    let allow = Rect::from_xywh(card.right() - pad - bw, card.bottom() - pad - bh, bw, bh);
    let deny = Rect::from_xywh(allow.x() - 8.0 - bw, allow.y(), bw, bh);
    SecurityDialogLayout { card, allow, deny }
}

/// Trafienie w przycisk modala.
pub fn security_dialog_hit(layout: SecurityDialogLayout, p: Point) -> Option<SecurityChoice> {
    if layout.allow.contains(p) {
        Some(SecurityChoice::Allow)
    } else if layout.deny.contains(p) {
        Some(SecurityChoice::Deny)
    } else {
        None
    }
}

/// Rozmieszczenie okna szczegółów „Luna Security” (lista aktywnych uprawnień).
pub struct SecurityDetailsLayout {
    pub card: Rect,
    pub rows: Vec<Rect>,
    pub close: Rect,
}

impl SecurityDetailsLayout {
    /// Czy punkt zamyka okno (przycisk albo kliknięcie poza kartą).
    pub fn closes_at(&self, p: Point) -> bool {
        self.close.contains(p) || !self.card.contains(p)
    }
}

/// Okno szczegółów jest wyśrodkowane pod paskiem, jak modal zgody.
pub fn security_details_layout(size: Size, theme: &Theme, rows: usize) -> SecurityDetailsLayout {
    let w = 560.0_f64.min((size.width - 64.0).max(360.0));
    let pad = theme.spacing.lg;
    let header_h = 58.0;
    let row_h = 46.0;
    let footer_h = 58.0;
    let shown = rows.max(1) as f64;
    let h = header_h + shown * row_h + footer_h;
    let card = Rect::from_xywh(((size.width - w) / 2.0).max(16.0), THICKNESS + 40.0, w, h);
    let mut row_rects = Vec::with_capacity(rows.max(1));
    let mut y = card.y() + header_h;
    for _ in 0..rows.max(1) {
        row_rects.push(Rect::from_xywh(card.x() + pad, y, w - 2.0 * pad, row_h));
        y += row_h;
    }
    let bw = 132.0;
    let bh = 34.0;
    let close = Rect::from_xywh(card.right() - pad - bw, card.bottom() - pad - bh, bw, bh);
    SecurityDetailsLayout {
        card,
        rows: row_rects,
        close,
    }
}

/// Wiersz listy szczegółów (teksty już przetłumaczone).
pub struct SecurityDetailRow<'a> {
    pub icon: IconName,
    pub app: &'a str,
    pub capability: &'a str,
    pub remote: Option<&'a str>,
    pub status: &'a str,
    pub color: Color,
}

impl PanelState {
    /// Przykładowy stan (podglądy, testy) z domyślnym angielskim.
    pub fn sample() -> Self {
        Self::sample_with_i18n(default_i18n())
    }

    /// Przykładowy stan z własną instancją i18n — panel decyduje o języku.
    pub fn sample_with_i18n(i18n: Rc<RefCell<LunaI18n>>) -> Self {
        let (title, sound, battery, terminal) = {
            let t = i18n.borrow();
            (
                format!("{} — {}", t.tr("Files"), t.tr("Documents")),
                t.tr("Sound").to_owned(),
                t.tr("Battery").to_owned(),
                t.tr("Terminal").to_owned(),
            )
        };
        Self {
            i18n,
            title: title.clone(),
            clock: "14:32".to_owned(),
            date: "pon, 10 paź".to_owned(),
            workspaces: 4,
            current_ws: 1,
            toggles: vec![
                Toggle {
                    label: "Wi-Fi".to_owned(),
                    value: None,
                    icon: IconName::Wifi,
                    active: true,
                    action: ToggleAction::Wifi,
                },
                Toggle {
                    label: sound,
                    value: None,
                    icon: IconName::Volume,
                    active: true,
                    action: ToggleAction::Volume,
                },
                Toggle {
                    label: battery,
                    value: Some("82%".to_owned()),
                    icon: IconName::Battery,
                    active: false,
                    action: ToggleAction::None,
                },
            ],
            user: "patryks".to_owned(),
            avatar: None,
            tasks: vec![
                Task {
                    title: title.clone(),
                    app_id: "files".to_owned(),
                    active: true,
                    minimized: false,
                    maximized: false,
                },
                Task {
                    title: terminal,
                    app_id: "terminal".to_owned(),
                    active: false,
                    minimized: false,
                    maximized: false,
                },
            ],
            notifications: 0,
            unseen: 0,
            tray: Vec::new(),
            tray_labels: false,
            security: SecurityIndicators::default(),
            active_indicator: None,
            global_menu: None,
            global_menu_open: None,
        }
    }

    /// Instancja tłumaczeń tej powierzchni.
    pub fn i18n(&self) -> &Rc<RefCell<LunaI18n>> {
        &self.i18n
    }

    /// Tłumaczy klucz w instancji i18n panelu.
    pub fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_owned()
    }

    /// Tłumaczy klucz z podstawieniem `{argumentów}`.
    pub fn tr_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.borrow().tr_args(key, args)
    }
}

/// Pozycja w launcherze.
#[derive(Debug, Clone)]
pub struct App {
    /// Instancja tłumaczeń wspólna z panelem (nie do biblioteki).
    pub i18n: Rc<RefCell<LunaI18n>>,
    /// Ikona z pakietu Luny.
    pub icon: IconName,
    /// Nazwa ikony z pliku `.desktop` (np. `firefox`) — używana przez zestaw zewnętrzny.
    pub theme_icon: Option<String>,
    pub name: String,
    /// `Comment` z pliku `.desktop` — podtytuł w spotlightowym launcherze.
    pub description: Option<String>,
    /// Krótki opis/kategoria (widok listy).
    pub category: String,
    /// Pełne kategorie freedesktop z pliku `.desktop` (np. `AudioVideo`, `WebBrowser`).
    pub categories: Vec<String>,
    /// Polecenie uruchamiające (dla prawdziwych aplikacji z plików `.desktop`).
    pub exec: Option<String>,
    /// Czy aplikacja wymaga uruchomienia w terminalu.
    pub terminal: bool,
    /// Plik `.desktop` — uruchamiamy przez `gio launch`, gdy jest dostępny.
    pub desktop_path: Option<std::path::PathBuf>,
}

impl App {
    /// Stabilny klucz aplikacji do zapisu w konfiguracji launchera.
    ///
    /// Preferujemy nazwę pliku `.desktop` (nie zależy od języka ani od nazwy
    /// wyświetlanej); dla wpisów przykładowych zostaje nazwa z prefiksem.
    pub fn key(&self) -> String {
        if let Some(path) = &self.desktop_path {
            if let Some(stem) = path.file_stem() {
                let stem = stem.to_string_lossy();
                if !stem.is_empty() {
                    return stem.into_owned();
                }
            }
        }
        format!("name:{}", self.name)
    }

    /// Przykładowy zestaw ikon (podglądy, gdy brak `.desktop`) z domyślnym angielskim.
    pub fn sample() -> Vec<App> {
        Self::sample_with_i18n(default_i18n())
    }

    /// Przykładowy zestaw ikon z własną instancją i18n.
    pub fn sample_with_i18n(i18n: Rc<RefCell<LunaI18n>>) -> Vec<App> {
        const APPS: [(IconName, &str, &str); 12] = [
            (IconName::Files, "Files", "System"),
            (IconName::Settings, "Settings", "System"),
            (IconName::Edit, "Editor", "Accessories"),
            (IconName::Music, "Player", "Multimedia"),
            (IconName::Star, "Favorites", "System"),
            (IconName::Clock, "Clock", "Accessories"),
            (IconName::Terminal, "Terminal", "System"),
            (IconName::Store, "Store", "System"),
            (IconName::Wifi, "Network", "System"),
            (IconName::Home, "Home", "System"),
            (IconName::User, "Accounts", "System"),
            (IconName::Info, "Help", "System"),
        ];
        let t = i18n.borrow();
        APPS.iter()
            .map(|(i, n, c)| App {
                i18n: Rc::clone(&i18n),
                icon: *i,
                theme_icon: None,
                name: t.tr(n).to_owned(),
                description: None,
                category: t.tr(c).to_owned(),
                categories: vec![(*c).to_owned()],
                exec: None,
                terminal: *n == "Terminal",
                desktop_path: None,
            })
            .collect()
    }

    /// Buduje pozycje launchera z wykrytych aplikacji (plików `.desktop`).
    pub fn from_desktop(list: &[crate::apps::DesktopApp]) -> Vec<App> {
        Self::from_desktop_with_i18n(list, default_i18n())
    }

    /// Buduje pozycje launchera z wykrytych aplikacji z własną instancją i18n.
    pub fn from_desktop_with_i18n(
        list: &[crate::apps::DesktopApp],
        i18n: Rc<RefCell<LunaI18n>>,
    ) -> Vec<App> {
        list.iter()
            .map(|d| App {
                i18n: Rc::clone(&i18n),
                icon: crate::apps::icon_for(d),
                theme_icon: d.icon.clone(),
                name: d.name.clone(),
                description: d.comment.clone(),
                category: d.categories.first().cloned().unwrap_or_default(),
                categories: d.categories.clone(),
                exec: Some(d.exec.clone()),
                terminal: d.terminal,
                desktop_path: d.desktop_path.clone(),
            })
            .collect()
    }

    /// Instancja tłumaczeń tej aplikacji.
    pub fn i18n(&self) -> &Rc<RefCell<LunaI18n>> {
        &self.i18n
    }

    /// Tłumaczy klucz w instancji i18n tej aplikacji.
    pub fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_owned()
    }

    /// Tłumaczy klucz z podstawieniem `{argumentów}`.
    pub fn tr_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.borrow().tr_args(key, args)
    }
}

/// Prostokąt przycisku burgera na panelu.
pub fn burger_rect(panel: Rect, theme: &Theme) -> Rect {
    let cy = panel.center().y;
    Rect::from_xywh(panel.x() + theme.spacing.md, cy - 14.0, 28.0, 28.0)
}

/// Prostokąt przycisku zasilania (skrajna prawa strona paska).
pub fn power_rect(bar: Rect, theme: &Theme) -> Rect {
    let cy = bar.center().y;
    let pad = theme.spacing.md;
    Rect::from_xywh(
        bar.right() - pad - POWER_BTN,
        cy - POWER_BTN / 2.0,
        POWER_BTN,
        POWER_BTN,
    )
}

/// Wskaźnik na prawym końcu paska — każdy otwiera własny panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorKind {
    /// Głośność + wybór źródła wyjścia.
    Volume,
    /// Sieć / Wi-Fi.
    Network,
    /// Centrum powiadomień.
    Notifications,
    /// Awatar użytkownika — otwiera główny Quick Panel.
    User,
}

impl IndicatorKind {
    /// Kolejność od lewej do prawej.
    pub const ALL: [IndicatorKind; 4] = [
        IndicatorKind::Volume,
        IndicatorKind::Network,
        IndicatorKind::Notifications,
        IndicatorKind::User,
    ];

    /// Ikona wskaźnika (awatar użytkownika rysujemy osobno).
    pub fn icon(self) -> Option<IconName> {
        match self {
            IndicatorKind::Volume => Some(IconName::Volume),
            IndicatorKind::Network => Some(IconName::Wifi),
            IndicatorKind::Notifications => Some(IconName::Bell),
            IndicatorKind::User => None,
        }
    }
}

/// Bok przycisku wskaźnika.
pub const INDICATOR_SIZE: f64 = 28.0;

/// Prostokąty wskaźników (kolejność [`IndicatorKind::ALL`]).
///
/// Układane od prawej: awatar, powiadomienia, sieć, głośność. Kropki
/// przestrzeni i tray leżą na lewo od tej grupy.
pub fn indicator_rects(bar: Rect, theme: &Theme) -> [Rect; 4] {
    let cy = bar.center().y;
    let pad = theme.spacing.md;
    let gap = theme.spacing.xs;
    let mut rects = [Rect::ZERO; 4];
    let mut right = bar.right() - pad;
    for index in (0..IndicatorKind::ALL.len()).rev() {
        rects[index] = Rect::from_xywh(
            right - INDICATOR_SIZE,
            cy - INDICATOR_SIZE / 2.0,
            INDICATOR_SIZE,
            INDICATOR_SIZE,
        );
        right = rects[index].x() - gap;
    }
    rects
}

/// Wskaźnik pod punktem `p`.
pub fn indicator_at(bar: Rect, theme: &Theme, p: Point) -> Option<IndicatorKind> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    indicator_rects(bar, theme)
        .iter()
        .position(|r| r.contains(p))
        .map(|i| IndicatorKind::ALL[i])
}

/// Prostokąt wskaźnika o danym rodzaju.
pub fn indicator_rect(bar: Rect, theme: &Theme, kind: IndicatorKind) -> Rect {
    let index = IndicatorKind::ALL
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(0);
    indicator_rects(bar, theme)[index]
}

/// Prostokąty pigułek przełączników (spójne z `paint_panel`), w kolejności `state.toggles`.
pub fn toggle_rects(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    let t = theme;
    let cy = bar.center().y;
    let cap = t.typography.caption.size;
    let pad = t.spacing.md;
    // Cały klaster statusu kończy się przy prawej krawędzi paska.
    let mut right = bar.right() - pad;
    let mut rects = vec![Rect::ZERO; state.toggles.len()];
    for (i, toggle) in state.toggles.iter().enumerate().rev() {
        // Kompaktowy klaster: sama ikona (bez pigułki) i ciasne odstępy.
        let icon = 15.0;
        let vw = toggle
            .value
            .as_deref()
            .map(|v| t.spacing.xs + text.measure(v, cap, weight::MEDIUM).width)
            .unwrap_or(0.0);
        let w = 2.0 * t.spacing.xs + icon + vw;
        let pill = Rect::from_xywh(right - w, cy - 11.0, w, 22.0);
        rects[i] = pill;
        right = pill.x() - t.spacing.xs;
    }
    rects
}

/// Indeks przełącznika pod punktem `p`.
pub fn toggle_at(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    toggle_rects(bar, theme, text, state)
        .iter()
        .position(|r| p.x >= r.x() - 4.0 && p.x <= r.right() + 4.0)
}

/// Prostokąty kropek przestrzeni roboczych (spójne z `paint_panel`), w kolejności `state.workspaces`.
pub fn workspace_rects(
    bar: Rect,
    theme: &Theme,
    _text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    let t = theme;
    let cy = bar.center().y;
    let d = 7.0;
    // Kropki leżą **na lewo** od grupy wskaźników (głośność, sieć, powiadomienia, awatar).
    let mut right = indicator_rects(bar, t)[0].x() - t.spacing.sm;
    let mut rects = vec![Rect::ZERO; state.workspaces];
    for i in (0..state.workspaces).rev() {
        let dot = Rect::from_xywh(right - d, cy - d / 2.0, d, d);
        rects[i] = dot;
        right = dot.x() - t.spacing.xs;
    }
    rects
}

/// Indeks kropki przestrzeni roboczej pod punktem `p`.
pub fn workspace_at(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    workspace_rects(bar, theme, text, state)
        .iter()
        .position(|r| p.x >= r.x() - 4.0 && p.x <= r.right() + 4.0)
}

/// Aktywny popup lub menu na panelu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivePopup {
    #[default]
    None,
    Launcher,
    /// Lista sieci Wi-Fi — jedyne miejsce wyboru sieci (otwierane z paska).
    Wifi,
    /// Panel głośności z wyborem źródła wyjścia.
    Volume,
    /// Centrum powiadomień (dzwonek na pasku).
    Notifications,
    Calendar,
    /// Menu kontekstowe przycisku okna w taskbarze (PPM).
    TaskMenu,
    /// Wspólny panel sterowania: przełączniki, dźwięk, jasność, media i sesja.
    Quick,
    /// Lista ukrytych ikon system traya (overflow).
    Tray,
    /// Menu kontekstowe pozycji tray’a (DBusMenu).
    TrayContext,
    /// Rozwijane menu z górnego paska Global Menu.
    GlobalMenu,
}

/// Prostokąt sekcji zegara na środku paska.
pub fn clock_rect(bar: Rect, theme: &Theme, text: &dyn TextLayout, state: &PanelState) -> Rect {
    let body = theme.typography.body.size;
    let clock = format!("{}   ·   {}", state.clock, state.date);
    let cw = text.measure(&clock, body, weight::MEDIUM).width;
    let pad = theme.spacing.md;
    Rect::from_xywh(
        bar.center().x - cw / 2.0 - pad,
        bar.center().y - 14.0,
        cw + 2.0 * pad,
        28.0,
    )
}

/// Prostokąt etykiety użytkownika na pasku.
pub fn user_rect(bar: Rect, theme: &Theme, text: &dyn TextLayout, state: &PanelState) -> Rect {
    let power = power_rect(bar, theme);
    let uw = text
        .measure(&state.user, theme.typography.body.size, weight::NORMAL)
        .width;
    let right = power.x() - theme.spacing.sm;
    Rect::from_xywh(
        right - uw - theme.spacing.md,
        bar.center().y - 14.0,
        uw + theme.spacing.md,
        28.0,
    )
}

/// Prostokąt rozwijanego menu zasilania (pod przyciskiem, wyrównany do prawej).
pub fn power_menu_rect(bar: Rect, theme: &Theme, items: usize) -> Rect {
    let p = power_rect(bar, theme);
    let pad = 6.0;
    let h = items as f64 * POWER_ITEM_H + 2.0 * pad;
    Rect::from_xywh(
        p.right() - POWER_MENU_W,
        bar.bottom() + pad,
        POWER_MENU_W,
        h,
    )
}

/// Indeks pozycji menu zasilania pod punktem `p`.
pub fn power_item_at(bar: Rect, theme: &Theme, items: usize, p: Point) -> Option<usize> {
    let menu = power_menu_rect(bar, theme, items);
    let inner = Rect::from_xywh(
        menu.x() + 6.0,
        menu.y() + 6.0,
        menu.width() - 12.0,
        items as f64 * POWER_ITEM_H,
    );
    if !inner.contains(p) {
        return None;
    }
    let i = ((p.y - inner.y()) / POWER_ITEM_H).floor() as usize;
    (i < items).then_some(i)
}

/// Rysuje menu zasilania z podanymi etykietami (spójne z [`power_item_at`]).
pub fn paint_power_menu(ctx: &mut PaintCtx, bar: Rect, labels: &[&str]) {
    let t = ctx.theme;
    let menu = power_menu_rect(bar, t, labels.len());
    paint_popup_surface(ctx, menu, t.radius.medium);
    let x = menu.x() + 6.0;
    let y = menu.y() + 6.0;
    let w = menu.width() - 12.0;
    for (i, label) in labels.iter().enumerate() {
        let row = Rect::from_xywh(x, y + i as f64 * POWER_ITEM_H, w, POWER_ITEM_H);
        ctx.label_left(
            row.x() + 10.0,
            row.center().y,
            label,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
        );
    }
}

/// Prostokąt rozwijanego menu sesji (pod przyciskiem zasilania i użytkownikiem).
pub fn session_menu_rect(bar: Rect, theme: &Theme) -> Rect {
    let p = power_rect(bar, theme);
    let pad = 6.0;
    let w = 210.0;
    let h = crate::power::ITEM_COUNT as f64 * POWER_ITEM_H + 2.0 * pad;
    Rect::from_xywh(p.right() - w, bar.bottom() + pad, w, h)
}

/// Wykrywa kliknięcie w pozycję menu sesji.
pub fn session_item_at(bar: Rect, theme: &Theme, p: Point) -> Option<PowerAction> {
    let actions = crate::power::ACTIONS;
    let menu = session_menu_rect(bar, theme);
    let inner = Rect::from_xywh(
        menu.x() + 6.0,
        menu.y() + 6.0,
        menu.width() - 12.0,
        actions.len() as f64 * POWER_ITEM_H,
    );
    if !inner.contains(p) {
        return None;
    }
    let i = ((p.y - inner.y()) / POWER_ITEM_H).floor() as usize;
    actions.get(i).copied()
}

/// Rysuje menu sesji (zablokuj, wyloguj, restart, wyłącz).
pub fn paint_session_menu(
    ctx: &mut PaintCtx,
    bar: Rect,
    items: &[crate::power::PowerItem],
    hover: &Hover,
) {
    let t = ctx.theme;
    let menu = session_menu_rect(bar, t);
    paint_popup_surface(ctx, menu, t.radius.medium);
    let x = menu.x() + 6.0;
    let y = menu.y() + 6.0;
    let w = menu.width() - 12.0;
    for (i, item) in items.iter().enumerate() {
        let row = Rect::from_xywh(x, y + i as f64 * POWER_ITEM_H, w, POWER_ITEM_H);
        if hover.is_hovered(row) {
            ctx.scene
                .fill_rounded_rect(row, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let icon_name = match item.action {
            PowerAction::Settings => IconName::Settings,
            PowerAction::Lock => IconName::Star,
            PowerAction::Logout => IconName::User,
            PowerAction::Reboot => IconName::Clock,
            PowerAction::PowerOff => IconName::Power,
        };
        let isz = 18.0;
        let icon_rect = Rect::from_xywh(row.x() + 8.0, row.center().y - isz / 2.0, isz, isz);
        panel_icon(ctx, icon_name, icon_rect, t.colors.text);

        ctx.label_left(
            icon_rect.right() + 10.0,
            row.center().y,
            &item.label,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
        );
    }
}

/// ── Quick Panel (motyw + Wi-Fi + dźwięk + jasność) ──

/// Bok ikony statusu/paska (spójny dla burgera, Quick Panelu i przełączników).
pub const PANEL_ICON: f64 = 16.0;

/// Ikony paska są **monochromatyczne** (kolor z motywu).
///
/// Pastelowe ilustracje i zewnętrzne zestawy PNG ignorują kolor, więc w jasnym
/// motywie giną na jasnym tle — a status ma być czytelny w obu trybach. Ikony
/// aplikacji (taskbar, launcher) zostają kolorowe, bo identyfikują program.
fn panel_icon(ctx: &mut PaintCtx, name: IconName, rect: Rect, color: libluna_core::Color) {
    paint_icon_themed(ctx, name, rect, color, libluna_core::IconTheme::Monochrome);
}

// ── System tray (StatusNotifierItem) ──

/// Bok ikony tray’a.
pub const TRAY_ICON: f64 = 22.0;
/// Odstęp między ikonami tray’a.
const TRAY_GAP: f64 = 4.0;
/// Ile ikon tray’a mieści się przed przyciskiem Quick, zanim pojawi się overflow.
pub const TRAY_VISIBLE_MAX: usize = 4;
/// Maksimum ikon, gdy obok ikony rysujemy też nazwę (szersze pozycje).
pub const TRAY_VISIBLE_MAX_LABELS: usize = 2;
/// Wysokość wiersza w menu overflow.
const TRAY_ROW_H: f64 = 34.0;

/// Rozmieszczenie widocznych ikon tray’a i przycisku overflow.
pub struct TrayLayout {
    /// `(prostokąt, indeks w `PanelState::tray`)`, od lewej do prawej.
    pub icons: Vec<(Rect, usize)>,
    /// Przycisk „więcej” — tylko gdy pozycji jest więcej niż [`TRAY_VISIBLE_MAX`].
    pub overflow: Option<Rect>,
    /// Indeks pierwszej pozycji ukrytej w overflow.
    pub hidden_from: usize,
}

fn tray_hidden_from(total: usize, labels: bool) -> usize {
    let max = if labels {
        TRAY_VISIBLE_MAX_LABELS
    } else {
        TRAY_VISIBLE_MAX
    };
    if total > max {
        max - 1
    } else {
        total
    }
}

/// Ikony tray’a leżą bezpośrednio na lewo od grupy wskaźników.
///
/// Gdy `PanelState::tray_labels` jest włączone, każda pozycja dostaje też
/// nazwę aplikacji (przyciętą, by nie wypychać zegara i wskaźników).
///
/// Tray **nigdy** nie wchodzi na zegar ani na chip wskaźników prywatności:
/// lewa granica jest wyliczana z `clock_rect`/`security_chip_rect`, a gdy ikony
/// się nie mieszczą, nadmiar trafia do przycisku overflow (zamiast nachodzić
/// na środek paska).
pub fn tray_layout(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> TrayLayout {
    let t = theme;
    // Prawa granica: na lewo od kropek przestrzeni (albo wskaźników).
    let right = workspace_rects(bar, t, text, state)
        .first()
        .map(|r| r.x())
        .unwrap_or_else(|| indicator_rects(bar, t)[0].x())
        - t.spacing.md;
    // Lewa granica: zegar i (jeśli widoczny) chip mikrofon/kamera/sieć.
    let clock = clock_rect(bar, t, text, state);
    let mut left_limit = clock.right() + t.spacing.md;
    if let Some(chip) = security_chip_rect(bar, clock, t, text, state) {
        left_limit = left_limit.max(chip.right() + t.spacing.md);
    }
    let available = (right - left_limit).max(0.0);

    let total = state.tray.len();
    let labels = state.tray_labels;
    let label_width = |index: usize| -> f64 {
        if !labels {
            return 0.0;
        }
        let Some(item) = state.tray.get(index) else {
            return 0.0;
        };
        let caption = theme.typography.caption.size;
        let width = text
            .measure(item.label(), caption, weight::NORMAL)
            .width
            .min(96.0);
        (width + theme.spacing.xs).max(0.0)
    };

    // Tyle pozycji pokazujemy domyślnie (z rezerwacją slotu na overflow).
    let mut visible = tray_hidden_from(total, labels);
    while visible > 0 {
        let needs_overflow = visible < total;
        let icons_width: f64 = (0..visible).map(|i| TRAY_ICON + label_width(i)).sum();
        let gaps = (visible.saturating_sub(1)) as f64 * TRAY_GAP;
        let overflow_width = if needs_overflow {
            TRAY_ICON + TRAY_GAP
        } else {
            0.0
        };
        if icons_width + gaps + overflow_width <= available {
            break;
        }
        visible -= 1;
    }
    // Overflow tylko wtedy, gdy naprawdę coś ukrywamy i jest choć trochę miejsca.
    // Na bardzo wąskim pasku przycisk zwęża się, żeby nie wszedł na zegar.
    let overflow = visible < total && available > 0.0;
    let overflow_w = TRAY_ICON.min(available.max(0.0));

    let cy = bar.center().y;
    let mut icons = Vec::with_capacity(visible);
    let mut x = right;
    let overflow_rect = if overflow {
        let r = Rect::from_xywh(
            right - overflow_w,
            cy - TRAY_ICON / 2.0,
            overflow_w,
            TRAY_ICON,
        );
        x = r.x() - TRAY_GAP;
        Some(r)
    } else {
        None
    };
    for i in (0..visible).rev() {
        let width = TRAY_ICON + label_width(i);
        let r = Rect::from_xywh(x - width, cy - TRAY_ICON / 2.0, width, TRAY_ICON);
        icons.push((r, i));
        x = r.x() - TRAY_GAP;
    }
    icons.sort_by(|a, b| a.0.x().total_cmp(&b.0.x()));
    TrayLayout {
        icons,
        overflow: overflow_rect,
        hidden_from: visible,
    }
}

/// Trafienie w tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayHit {
    /// Widoczna ikona o indeksie w `PanelState::tray`.
    Icon(usize),
    /// Przycisk rozwinięcia ukrytych ikon.
    Overflow,
}

pub fn tray_at(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<TrayHit> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    let l = tray_layout(bar, theme, text, state);
    if let Some(r) = l.overflow {
        if r.contains(p) {
            return Some(TrayHit::Overflow);
        }
    }
    l.icons
        .iter()
        .find(|(r, _)| r.contains(p))
        .map(|(_, i)| TrayHit::Icon(*i))
}

/// Prostokąt menu overflow (lista ukrytych ikon).
pub fn tray_menu_rect(bar: Rect, theme: &Theme, text: &dyn TextLayout, state: &PanelState) -> Rect {
    let l = tray_layout(bar, theme, text, state);
    let Some(anchor) = l.overflow.or_else(|| l.icons.last().map(|(r, _)| *r)) else {
        return Rect::ZERO;
    };
    let hidden = state.tray.len().saturating_sub(l.hidden_from);
    let rows = hidden.min(8) as f64;
    let w = 260.0;
    let h = 12.0 + rows * TRAY_ROW_H;
    Rect::from_xywh(
        (anchor.right() - w).max(bar.x() + 8.0),
        bar.bottom() + 6.0,
        w,
        h,
    )
}

/// Indeks pozycji tray’a pod punktem w menu overflow.
pub fn tray_menu_hit(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    let rect = tray_menu_rect(bar, theme, text, state);
    if !rect.contains(p) {
        return None;
    }
    let hidden_from = tray_hidden_from(state.tray.len(), state.tray_labels);
    let hidden = state.tray.len().saturating_sub(hidden_from).min(8);
    let inner = Rect::from_xywh(
        rect.x() + 6.0,
        rect.y() + 6.0,
        rect.width() - 12.0,
        hidden as f64 * TRAY_ROW_H,
    );
    if !inner.contains(p) {
        return None;
    }
    let row = ((p.y - inner.y()) / TRAY_ROW_H).floor() as usize;
    (row < hidden).then_some(hidden_from + row)
}

/// Rysuje ikonę tray’a (nazwana z motywu, pikselowa albo zapasowa).
fn paint_tray_icon(ctx: &mut PaintCtx, icon: &TrayIcon, rect: Rect) {
    match icon {
        TrayIcon::Named(name) => {
            if !paint_named_icon(ctx, Some(name), rect) {
                panel_icon(ctx, IconName::Info, rect, ctx.theme.colors.text);
            }
        }
        TrayIcon::Pixmap(image) => {
            ctx.scene.image(rect, image.clone());
        }
        TrayIcon::None => panel_icon(ctx, IconName::Info, rect, ctx.theme.colors.text),
    }
}

fn paint_tray_item(
    ctx: &mut PaintCtx,
    item: &TrayItem,
    rect: Rect,
    hovered: bool,
    label: Option<&str>,
) {
    let t = ctx.theme;
    if hovered {
        ctx.scene
            .fill_rounded_rect(rect, t.radius.small, libluna_widgets::hover_fill(t));
    }
    // Przy etykiecie ikona siedzi przy prawej krawędzi pozycji, a nazwa po lewej.
    let icon_rect = if label.is_some() {
        Rect::from_xywh(rect.right() - TRAY_ICON, rect.y(), TRAY_ICON, rect.height())
    } else {
        rect
    };
    let inner = Rect::from_xywh(
        icon_rect.x() + 2.0,
        icon_rect.y() + 2.0,
        (icon_rect.width() - 4.0).max(1.0),
        (icon_rect.height() - 4.0).max(1.0),
    );
    paint_tray_icon(ctx, &item.icon, inner);
    if let Some(label) = label {
        let caption = t.typography.caption.size;
        let max = (rect.width() - TRAY_ICON - t.spacing.xs).max(0.0);
        let text = ellipsize(label, max, caption, weight::NORMAL, ctx.text);
        ctx.label_left(
            rect.x() + 2.0,
            rect.center().y,
            &text,
            caption,
            weight::NORMAL,
            t.colors.text,
        );
    }
    if item.status == TrayStatus::NeedsAttention {
        let dot = Rect::from_xywh(icon_rect.right() - 6.0, icon_rect.bottom() - 6.0, 5.0, 5.0);
        ctx.scene
            .fill_rounded_rect(dot, 2.5, ctx.theme.colors.accent);
    }
}

/// Rysuje menu overflow z ukrytymi ikonami.
pub fn paint_tray_menu(ctx: &mut PaintCtx, rect: Rect, state: &PanelState, hover: Option<usize>) {
    let t = ctx.theme;
    Surface::card().paint(ctx, rect);
    let hidden_from = tray_hidden_from(state.tray.len(), state.tray_labels);
    let x = rect.x() + 6.0;
    let y = rect.y() + 6.0;
    let w = rect.width() - 12.0;
    for (row, item) in state.tray.iter().skip(hidden_from).take(8).enumerate() {
        let r = Rect::from_xywh(x, y + row as f64 * TRAY_ROW_H, w, TRAY_ROW_H);
        if hover == Some(hidden_from + row) {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let icon = Rect::from_xywh(r.x() + 4.0, r.center().y - 9.0, 18.0, 18.0);
        paint_tray_icon(ctx, &item.icon, icon);
        let label = ellipsize(
            item.label(),
            r.width() - 44.0,
            t.typography.body.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            icon.right() + 10.0,
            r.center().y,
            &label,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
        );
        if item.status == TrayStatus::NeedsAttention {
            let dot = Rect::from_xywh(r.right() - 10.0, r.center().y - 2.5, 5.0, 5.0);
            ctx.scene.fill_rounded_rect(dot, 2.5, t.colors.accent);
        }
    }
}

// ── Menu kontekstowe tray’a (DBusMenu) ──

const TRAY_MENU_ROW_H: f64 = 30.0;
const TRAY_MENU_SEPARATOR_H: f64 = 9.0;
const TRAY_MENU_W: f64 = 250.0;

fn tray_menu_row_h(row: &TrayMenuRow) -> f64 {
    if row.separator {
        TRAY_MENU_SEPARATOR_H
    } else {
        TRAY_MENU_ROW_H
    }
}

/// Prostokąt menu kontekstowego pozycji tray’a.
pub fn tray_context_rect(anchor: Rect, rows: &[TrayMenuRow], theme: &Theme) -> Rect {
    let pad = theme.spacing.sm;
    let h = 2.0 * pad + rows.iter().map(tray_menu_row_h).sum::<f64>();
    Rect::from_xywh(
        (anchor.right() - TRAY_MENU_W).max(8.0),
        anchor.bottom() + 6.0,
        TRAY_MENU_W,
        h,
    )
}

/// Indeks wiersza menu kontekstowego pod punktem `p`.
pub fn tray_context_hit(rect: Rect, rows: &[TrayMenuRow], p: Point) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    let mut y = rect.y() + 6.0;
    for (i, row) in rows.iter().enumerate() {
        let h = tray_menu_row_h(row);
        let r = Rect::from_xywh(rect.x() + 6.0, y, rect.width() - 12.0, h);
        if r.contains(p) {
            return (row.enabled && !row.separator).then_some(i);
        }
        y += h;
    }
    None
}

/// Rysuje menu kontekstowe tray’a.
pub fn paint_tray_context_menu(
    ctx: &mut PaintCtx,
    rect: Rect,
    rows: &[TrayMenuRow],
    hover: Option<usize>,
) {
    let t = ctx.theme;
    paint_popup_surface(ctx, rect, t.radius.medium);
    let mut y = rect.y() + 6.0;
    for (i, row) in rows.iter().enumerate() {
        let h = tray_menu_row_h(row);
        let r = Rect::from_xywh(rect.x() + 6.0, y, rect.width() - 12.0, h);
        if row.separator {
            ctx.scene.fill_rect(
                Rect::from_xywh(r.x() + 8.0, r.center().y, r.width() - 16.0, 1.0),
                t.colors.border,
            );
            y += h;
            continue;
        }
        if hover == Some(i) {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let indent = 10.0 + row.depth as f64 * 14.0;
        let color = if row.enabled {
            t.colors.text
        } else {
            t.colors.dim_text
        };
        let label_w = r.width() - indent - 26.0;
        let label = ellipsize(
            &row.label,
            label_w,
            t.typography.body.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            r.x() + indent,
            r.center().y,
            &label,
            t.typography.body.size,
            weight::NORMAL,
            color,
        );
        if row.submenu {
            panel_icon(
                ctx,
                IconName::ChevronRight,
                Rect::from_xywh(r.right() - 20.0, r.center().y - 7.0, 14.0, 14.0),
                t.colors.dim_text,
            );
        }
        y += h;
    }
}


// ── Popup Dźwięk / Głośność ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeAction {
    SetLevel(u8),
    StepDown,
    StepUp,
    ToggleMute,
    /// Wybór źródła wyjścia (indeks na liście `hardware_sinks`).
    SelectSource(usize),
}

/// Prostokąt panelu dźwięku — pod wskaźnikiem głośności.
///
/// `sources` to liczba dostępnych wyjść; każde dostaje własny wiersz, więc panel
/// rośnie razem z listą urządzeń.
pub fn volume_popup_rect(bar: Rect, theme: &Theme, sources: usize) -> Rect {
    let w = 300.0;
    let h = 170.0 + sources as f64 * VOLUME_SOURCE_ROW_H;
    let pad = 6.0;
    let right = indicator_rect(bar, theme, IndicatorKind::Volume).right();
    let x = (right - w).clamp(10.0, (bar.right() - w - 10.0).max(10.0));
    Rect::from_xywh(x, bar.bottom() + pad, w, h)
}

/// Wysokość wiersza wyjścia audio w panelu dźwięku.
const VOLUME_SOURCE_ROW_H: f64 = 36.0;

/// Prostokąty listy wyjść audio (pod przyciskami głośności).
pub fn volume_source_rects(rect: Rect, theme: &Theme, count: usize) -> Vec<Rect> {
    let pad = theme.spacing.lg;
    let top = rect.bottom() - theme.spacing.md - count as f64 * VOLUME_SOURCE_ROW_H;
    (0..count)
        .map(|i| {
            Rect::from_xywh(
                rect.x() + pad,
                top + i as f64 * VOLUME_SOURCE_ROW_H,
                (rect.width() - 2.0 * pad).max(0.0),
                30.0,
            )
        })
        .collect()
}

pub fn paint_volume_popup(
    ctx: &mut PaintCtx,
    rect: Rect,
    pct: u8,
    muted: bool,
    sources: &[String],
    active_source: Option<usize>,
    hover: &Hover,
    i18n: &LunaI18n,
) {
    let t = ctx.theme;
    let hit = hover
        .position()
        .and_then(|p| volume_popup_hit(rect, t, p, sources.len()));
    Surface::card().paint(ctx, rect);

    let pad = t.spacing.lg;
    let icon_sz = 18.0;
    let icon_rect = Rect::from_xywh(rect.x() + pad, rect.y() + pad, icon_sz, icon_sz);
    panel_icon(
        ctx,
        IconName::Volume,
        icon_rect,
        if muted {
            t.colors.dim_text
        } else {
            t.colors.accent
        },
    );

    let sound_label = i18n.tr("Sound and volume").to_owned();
    ctx.label_left(
        icon_rect.right() + t.spacing.sm,
        icon_rect.center().y,
        &sound_label,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let status_str = if muted {
        i18n.tr_args("{n}% (muted)", &[("n", &pct.to_string())])
    } else {
        format!("{pct}%")
    };
    ctx.label_right(
        rect.right() - pad,
        icon_rect.center().y,
        &status_str,
        t.typography.caption.size,
        weight::MEDIUM,
        if muted {
            t.colors.dim_text
        } else {
            t.colors.text
        },
    );

    let slider_y = icon_rect.bottom() + t.spacing.lg;
    let slider_track = Rect::from_xywh(rect.x() + pad, slider_y, rect.width() - 2.0 * pad, 12.0);
    ctx.scene
        .fill_rounded_rect(slider_track, 6.0, t.colors.view_bg);
    ctx.scene
        .stroke_rounded_rect(slider_track, 6.0, 1.0, t.colors.border);
    if matches!(hit, Some(VolumeAction::SetLevel(_))) {
        ctx.scene
            .stroke_rounded_rect(slider_track, 6.0, 1.5, t.colors.accent);
    }

    let fill_w = (slider_track.width() * (pct as f64 / 100.0)).clamp(0.0, slider_track.width());
    if fill_w > 0.0 {
        let fill_rect = Rect::from_xywh(
            slider_track.x(),
            slider_track.y(),
            fill_w,
            slider_track.height(),
        );
        let fill_col = if muted {
            t.colors.dim_text
        } else {
            t.colors.accent
        };
        ctx.scene.fill_rounded_rect(fill_rect, 6.0, fill_col);
    }

    // Suwak na pasku głośności (thumb)
    let lo = slider_track.x() + 8.0;
    let hi = (slider_track.right() - 8.0).max(lo);
    let thumb_x = (slider_track.x() + fill_w).clamp(lo, hi);
    let thumb_rect = Rect::from_xywh(thumb_x - 8.0, slider_track.center().y - 8.0, 16.0, 16.0);
    ctx.scene.fill_rounded_rect(thumb_rect, 8.0, Color::WHITE);
    ctx.scene
        .stroke_rounded_rect(thumb_rect, 8.0, 1.5, t.colors.border);

    let btn_y = slider_track.bottom() + t.spacing.lg;
    let btn_h = 32.0;

    let minus_rect = Rect::from_xywh(rect.x() + pad, btn_y, 44.0, btn_h);
    ctx.scene.fill_rounded_rect(
        minus_rect,
        t.radius.small,
        if hit == Some(VolumeAction::StepDown) {
            libluna_widgets::hover_fill(t)
        } else {
            t.colors.view_bg
        },
    );
    ctx.scene
        .stroke_rounded_rect(minus_rect, t.radius.small, 1.0, t.colors.border);
    ctx.label_center(
        minus_rect.center().x,
        minus_rect.center().y,
        "−",
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let plus_rect = Rect::from_xywh(minus_rect.right() + t.spacing.sm, btn_y, 44.0, btn_h);
    ctx.scene.fill_rounded_rect(
        plus_rect,
        t.radius.small,
        if hit == Some(VolumeAction::StepUp) {
            libluna_widgets::hover_fill(t)
        } else {
            t.colors.view_bg
        },
    );
    ctx.scene
        .stroke_rounded_rect(plus_rect, t.radius.small, 1.0, t.colors.border);
    ctx.label_center(
        plus_rect.center().x,
        plus_rect.center().y,
        "+",
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let mute_w = rect.right() - pad - (plus_rect.right() + t.spacing.md);
    let mute_rect = Rect::from_xywh(plus_rect.right() + t.spacing.md, btn_y, mute_w, btn_h);
    let (mbg, mfg, mlabel) = if muted {
        (
            t.colors.accent,
            t.colors.accent_fg,
            i18n.tr("Unmute").to_owned(),
        )
    } else if hit == Some(VolumeAction::ToggleMute) {
        (
            libluna_widgets::hover_fill(t),
            t.colors.text,
            i18n.tr("Mute").to_owned(),
        )
    } else {
        (t.colors.view_bg, t.colors.text, i18n.tr("Mute").to_owned())
    };
    ctx.scene.fill_rounded_rect(mute_rect, t.radius.small, mbg);
    if !muted {
        ctx.scene
            .stroke_rounded_rect(mute_rect, t.radius.small, 1.0, t.colors.border);
    }
    ctx.label_center(
        mute_rect.center().x,
        mute_rect.center().y,
        &mlabel,
        t.typography.caption.size,
        weight::MEDIUM,
        mfg,
    );

    // Lista wyjść audio — pozwala przełączyć źródło bez otwierania Ustawień.
    if !sources.is_empty() {
        let rows = volume_source_rects(rect, t, sources.len());
        if let Some(first) = rows.first() {
            let output_label = i18n.tr("Output").to_owned();
            ctx.label_left(
                first.x(),
                first.y() - t.spacing.md,
                &output_label,
                t.typography.caption.size,
                weight::MEDIUM,
                t.colors.dim_text,
            );
        }
        for (i, (row, name)) in rows.iter().zip(sources.iter()).enumerate() {
            let active = active_source == Some(i);
            ctx.scene.fill_rounded_rect(
                *row,
                t.radius.small,
                if active {
                    t.colors.accent
                } else {
                    t.colors.view_bg
                },
            );
            if hover.is_hovered(*row) && !active {
                ctx.scene
                    .fill_rounded_rect(*row, t.radius.small, libluna_widgets::hover_fill(t));
            }
            let fg = if active {
                t.colors.accent_fg
            } else {
                t.colors.text
            };
            let label = ellipsize(
                name,
                (row.width() - 3.0 * t.spacing.md).max(0.0),
                t.typography.caption.size,
                weight::MEDIUM,
                ctx.text,
            );
            ctx.label_left(
                row.x() + t.spacing.md,
                row.center().y,
                &label,
                t.typography.caption.size,
                weight::MEDIUM,
                fg,
            );
            if active {
                let check = Rect::from_xywh(row.right() - 24.0, row.center().y - 7.0, 14.0, 14.0);
                panel_icon(ctx, IconName::Check, check, fg);
            }
        }
    }
}

pub fn volume_popup_hit(
    rect: Rect,
    theme: &Theme,
    p: Point,
    sources: usize,
) -> Option<VolumeAction> {
    if !rect.contains(p) {
        return None;
    }
    let pad = theme.spacing.lg;
    let icon_sz = 18.0;
    let slider_y = rect.y() + pad + icon_sz + theme.spacing.lg;
    let slider_hit = volume_popup_slider_rect(rect, theme);
    if slider_hit.contains(p) {
        let frac = ((p.x - slider_hit.x()) / slider_hit.width()).clamp(0.0, 1.0);
        return Some(VolumeAction::SetLevel((frac * 100.0).round() as u8));
    }

    let btn_y = slider_y + 12.0 + theme.spacing.lg;
    let btn_h = 32.0;
    let minus_rect = Rect::from_xywh(rect.x() + pad, btn_y, 44.0, btn_h);
    if minus_rect.contains(p) {
        return Some(VolumeAction::StepDown);
    }

    let plus_rect = Rect::from_xywh(minus_rect.right() + theme.spacing.sm, btn_y, 44.0, btn_h);
    if plus_rect.contains(p) {
        return Some(VolumeAction::StepUp);
    }

    let mute_w = rect.right() - pad - (plus_rect.right() + theme.spacing.md);
    let mute_rect = Rect::from_xywh(plus_rect.right() + theme.spacing.md, btn_y, mute_w, btn_h);
    if mute_rect.contains(p) {
        return Some(VolumeAction::ToggleMute);
    }

    if let Some(index) = volume_source_rects(rect, theme, sources)
        .iter()
        .position(|r| r.contains(p))
    {
        return Some(VolumeAction::SelectSource(index));
    }

    None
}

// ── Popup Sieć / Wi-Fi ──

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiAction {
    TogglePower,
    SelectNetwork(String),
}

pub fn wifi_popup_rect(
    bar: Rect,
    theme: &Theme,
    _text: &dyn TextLayout,
    _state: &PanelState,
) -> Rect {
    let w = 290.0;
    let h = 270.0;
    let pad = 6.0;
    let right = indicator_rect(bar, theme, IndicatorKind::Network).right();
    let x = (right - w).clamp(10.0, (bar.right() - w - 10.0).max(10.0));
    Rect::from_xywh(x, bar.bottom() + pad, w, h)
}

pub fn paint_wifi_popup(
    ctx: &mut PaintCtx,
    rect: Rect,
    wifi_enabled: bool,
    connected_ssid: Option<&str>,
    networks: &[WifiNetwork],
    hover: &Hover,
    i18n: &LunaI18n,
) {
    let t = ctx.theme;
    let hit = hover
        .position()
        .and_then(|p| wifi_popup_hit(rect, t, p, connected_ssid, networks));
    Surface::card().paint(ctx, rect);

    let pad = t.spacing.lg;
    let icon_sz = 18.0;
    let icon_rect = Rect::from_xywh(rect.x() + pad, rect.y() + pad, icon_sz, icon_sz);
    panel_icon(
        ctx,
        IconName::Wifi,
        icon_rect,
        if wifi_enabled {
            t.colors.accent
        } else {
            t.colors.dim_text
        },
    );

    let sw_w = 78.0;
    let sw_h = 24.0;
    let sw_rect = Rect::from_xywh(
        rect.right() - pad - sw_w,
        icon_rect.center().y - sw_h / 2.0,
        sw_w,
        sw_h,
    );
    // Nagłówek kończy się przed przełącznikiem; w długich tłumaczeniach
    // („WLAN-Netzwerk”, „Sieć bezprzewodowa”) inaczej wchodzi pod pigułkę.
    //
    // The heading stops before the switch; long translations would otherwise
    // run into the pill.
    let title_x = icon_rect.right() + t.spacing.sm;
    let title_max = (sw_rect.x() - title_x - t.spacing.sm).max(0.0);
    let title = i18n.tr("Wi-Fi network").to_owned();
    ctx.label_left_fit(
        title_x,
        icon_rect.center().y,
        &title,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
        title_max,
    );
    let (sw_bg, sw_fg, sw_lbl) = if wifi_enabled {
        (
            t.colors.accent,
            t.colors.accent_fg,
            i18n.tr("On").to_owned(),
        )
    } else if hit == Some(WifiAction::TogglePower) {
        (
            libluna_widgets::hover_fill(t),
            t.colors.text,
            i18n.tr("Off").to_owned(),
        )
    } else {
        (t.colors.shade, t.colors.dim_text, i18n.tr("Off").to_owned())
    };
    ctx.scene.fill_rounded_rect(sw_rect, sw_h / 2.0, sw_bg);
    if !wifi_enabled {
        ctx.scene
            .stroke_rounded_rect(sw_rect, sw_h / 2.0, 1.0, t.colors.border);
    }
    ctx.label_center(
        sw_rect.center().x,
        sw_rect.center().y,
        &sw_lbl,
        t.typography.caption.size,
        weight::MEDIUM,
        sw_fg,
    );

    let sep_y = icon_rect.bottom() + t.spacing.md;
    ctx.scene.fill_rect(
        Rect::from_xywh(rect.x() + pad, sep_y, rect.width() - 2.0 * pad, 1.0),
        t.colors.border,
    );

    let list_y = sep_y + t.spacing.md;
    if !wifi_enabled {
        let disabled = i18n.tr("Wi-Fi is disabled").to_owned();
        ctx.label_center(
            rect.center().x,
            list_y + 40.0,
            &disabled,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
        return;
    }

    if let Some(ssid) = connected_ssid {
        let conn_rect = Rect::from_xywh(rect.x() + pad, list_y, rect.width() - 2.0 * pad, 36.0);
        ctx.scene
            .fill_rounded_rect(conn_rect, t.radius.small, t.colors.accent.scale_alpha(0.12));
        ctx.scene
            .stroke_rounded_rect(conn_rect, t.radius.small, 1.0, t.colors.accent);
        // Status jest dosunięty do prawej; SSID dostaje tylko miejsce, które
        // zostaje, i jest skracany wielokropkiem. Bez tego długi SSID wjeżdżał
        // pod „Połączono” i oba napisy zlewały się w nieczytelne glify.
        //
        // The status hugs the right edge; the SSID gets only the remaining room
        // and is ellipsized. Otherwise a long SSID ran under “Connected” and the
        // two labels merged into unreadable glyphs.
        let status = i18n.tr("Connected").to_owned();
        let status_w = ctx.measure(&status, t.typography.caption.size, weight::NORMAL);
        ctx.label_right(
            conn_rect.right() - 10.0,
            conn_rect.center().y,
            &status,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.accent,
        );
        let ssid_max = (conn_rect.width() - 20.0 - status_w - 8.0).max(0.0);
        ctx.label_left_fit(
            conn_rect.x() + 10.0,
            conn_rect.center().y,
            &format!("✓ {ssid}"),
            t.typography.body.size,
            weight::MEDIUM,
            t.colors.accent,
            ssid_max,
        );
    }

    let items_start_y = if connected_ssid.is_some() {
        list_y + 44.0
    } else {
        list_y
    };

    if networks.is_empty() && connected_ssid.is_none() {
        let empty = i18n.tr("No Wi-Fi networks found").to_owned();
        ctx.label_center(
            rect.center().x,
            items_start_y + 30.0,
            &empty,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
        return;
    }

    let item_h = 32.0;
    let mut rendered = 0;
    for net in networks.iter() {
        if connected_ssid == Some(net.ssid.as_str()) {
            continue;
        }
        if rendered >= 4 {
            break;
        }
        let row = Rect::from_xywh(
            rect.x() + pad,
            items_start_y + rendered as f64 * item_h,
            rect.width() - 2.0 * pad,
            item_h,
        );
        let hovered = matches!(&hit, Some(WifiAction::SelectNetwork(ssid)) if ssid == &net.ssid);
        ctx.scene.fill_rounded_rect(
            row,
            t.radius.small,
            if hovered {
                libluna_widgets::hover_fill(t)
            } else {
                t.colors.view_bg
            },
        );
        let sig_str = format!("{}%", net.signal);
        let sig_w = ctx.measure(&sig_str, t.typography.caption.size, weight::NORMAL);
        // Jak w wierszu aktywnej sieci: SSID nie może wchodzić pod procenty.
        //
        // As in the connected row: the SSID must not run under the percentage.
        let ssid_max = (row.width() - 20.0 - sig_w - 8.0).max(0.0);
        ctx.label_left_fit(
            row.x() + 10.0,
            row.center().y,
            &net.ssid,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
            ssid_max,
        );
        ctx.label_right(
            row.right() - 10.0,
            row.center().y,
            &sig_str,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
        rendered += 1;
    }
}

pub fn wifi_popup_hit(
    rect: Rect,
    theme: &Theme,
    p: Point,
    connected_ssid: Option<&str>,
    networks: &[WifiNetwork],
) -> Option<WifiAction> {
    if !rect.contains(p) {
        return None;
    }
    let pad = theme.spacing.lg;
    let icon_sz = 18.0;
    let sw_w = 78.0;
    let sw_h = 24.0;
    let sw_rect = Rect::from_xywh(
        rect.right() - pad - sw_w,
        rect.y() + pad + icon_sz / 2.0 - sw_h / 2.0,
        sw_w,
        sw_h,
    );
    if sw_rect.contains(p) {
        return Some(WifiAction::TogglePower);
    }

    let sep_y = rect.y() + pad + icon_sz + theme.spacing.md;
    let list_y = sep_y + theme.spacing.md;
    let items_start_y = if connected_ssid.is_some() {
        list_y + 44.0
    } else {
        list_y
    };
    let item_h = 32.0;
    let mut rendered = 0;
    for net in networks.iter() {
        if connected_ssid == Some(net.ssid.as_str()) {
            continue;
        }
        if rendered >= 4 {
            break;
        }
        let row = Rect::from_xywh(
            rect.x() + pad,
            items_start_y + rendered as f64 * item_h,
            rect.width() - 2.0 * pad,
            item_h,
        );
        if row.contains(p) {
            return Some(WifiAction::SelectNetwork(net.ssid.clone()));
        }
        rendered += 1;
    }

    None
}

// ── Popup Kalendarz i Zegar ──

/// Szerokość karty kalendarza.
const CALENDAR_W: f64 = 320.0;
/// Wysokość karty kalendarza (siatka, najbliższe wydarzenia i przycisk).
const CALENDAR_H: f64 = 492.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarAction {
    PrevMonth,
    NextMonth,
    SelectDay(u32),
    /// Otwórz pełną aplikację `luna-clock` na wybranym dniu.
    OpenApp,
}

/// Wpis w sekcji „Nadchodzące wydarzenia” pod siatką kalendarza.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CalendarUpcoming {
    day: u32,
    time: Option<u32>,
    holiday: bool,
    label: String,
}

/// Zbiera święta i wydarzenia z wyświetlanego miesiąca, od dziś w górę
/// (dla innych miesięcy — od pierwszego dnia).
fn calendar_upcoming(
    month_holidays: &[Holiday],
    view_year: i64,
    view_month: u32,
    today_year: i64,
    today_month: u32,
    today_day: u32,
    events: &[CalendarEvent],
) -> Vec<CalendarUpcoming> {
    let start_day = if view_year == today_year && view_month == today_month {
        today_day
    } else {
        1
    };
    let mut items: Vec<CalendarUpcoming> = month_holidays
        .iter()
        .filter(|holiday| {
            holiday.date.year as i64 == view_year
                && holiday.date.month == view_month
                && holiday.date.day >= start_day
        })
        .map(|holiday| CalendarUpcoming {
            day: holiday.date.day,
            time: None,
            holiday: true,
            label: holiday.name.to_owned(),
        })
        .collect();
    for event in events {
        let mut parts = event.date.split('-');
        let (Some(year), Some(month), Some(day)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(year), Ok(month), Ok(day)) = (
            year.parse::<i64>(),
            month.parse::<u32>(),
            day.parse::<u32>(),
        ) else {
            continue;
        };
        if year == view_year && month == view_month && day >= start_day {
            items.push(CalendarUpcoming {
                day,
                time: event.start_minute,
                holiday: false,
                label: event.title.clone(),
            });
        }
    }
    items.sort_by_key(|item| {
        (
            item.day,
            item.time.unwrap_or(0),
            if item.holiday { 0 } else { 1 },
        )
    });
    items
}

pub fn calendar_popup_rect(bar: Rect, _theme: &Theme) -> Rect {
    let pad = 6.0;
    let x = (bar.center().x - CALENDAR_W / 2.0)
        .clamp(10.0, (bar.right() - CALENDAR_W - 10.0).max(10.0));
    Rect::from_xywh(x, bar.bottom() + pad, CALENDAR_W, CALENDAR_H)
}

/// Nazwa miesiąca w języku interfejsu (1 = styczeń).
pub fn month_name(month: u32, i18n: &LunaI18n) -> String {
    let key = match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    };
    i18n.tr(key).to_owned()
}

pub fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub fn first_weekday_of_month(year: i64, month: u32) -> usize {
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let m = month as usize;
    let d = 1;
    let w = (y + y / 4 - y / 100 + y / 400 + t[m - 1] + d) % 7;
    if w == 0 {
        6
    } else {
        (w - 1) as usize
    }
}

/// Prostokąt przycisku „Otwórz kalendarz” (spójny dla rysowania i trafień).
pub fn calendar_open_button_rect(rect: Rect, theme: &Theme) -> Rect {
    let pad = theme.spacing.lg;
    Rect::from_xywh(
        rect.x() + pad,
        rect.bottom() - pad - 30.0,
        (rect.width() - 2.0 * pad).max(0.0),
        30.0,
    )
}

/// Rysuje kalendarz panelu wraz z planem wybranego dnia.
pub fn paint_calendar_popup(
    ctx: &mut PaintCtx,
    rect: Rect,
    clock_str: &str,
    date_str: &str,
    view_year: i64,
    view_month: u32,
    today_year: i64,
    today_month: u32,
    today_day: u32,
    selected_day: Option<u32>,
    i18n: &LunaI18n,
) {
    paint_calendar_popup_with_events(
        ctx,
        rect,
        clock_str,
        date_str,
        view_year,
        view_month,
        today_year,
        today_month,
        today_day,
        selected_day,
        &[],
        "",
        true,
        i18n,
    );
}

/// Wariant z wydarzeniami i świętami (kropki i plan dnia).
pub fn paint_calendar_popup_with_events(
    ctx: &mut PaintCtx,
    rect: Rect,
    clock_str: &str,
    date_str: &str,
    view_year: i64,
    view_month: u32,
    today_year: i64,
    today_month: u32,
    today_day: u32,
    selected_day: Option<u32>,
    events: &[CalendarEvent],
    holiday_country: &str,
    use_24h: bool,
    i18n: &LunaI18n,
) {
    let t = ctx.theme;
    Surface::card().paint(ctx, rect);

    let pad = t.spacing.lg;
    ctx.label_center(
        rect.center().x,
        rect.y() + pad + 14.0,
        clock_str,
        24.0,
        weight::BOLD,
        t.colors.text,
    );
    ctx.label_center(
        rect.center().x,
        rect.y() + pad + 38.0,
        date_str,
        t.typography.caption.size,
        weight::NORMAL,
        t.colors.dim_text,
    );

    let sep_y = rect.y() + pad + 54.0;
    ctx.scene.fill_rect(
        Rect::from_xywh(rect.x() + pad, sep_y, rect.width() - 2.0 * pad, 1.0),
        t.colors.border,
    );

    let nav_y = sep_y + t.spacing.md;
    let arrow_btn_sz = 26.0;

    let prev_btn = Rect::from_xywh(rect.x() + pad, nav_y, arrow_btn_sz, arrow_btn_sz);
    ctx.scene
        .fill_rounded_rect(prev_btn, t.radius.small, t.colors.shade);
    ctx.label_center(
        prev_btn.center().x,
        prev_btn.center().y,
        "‹",
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let next_btn = Rect::from_xywh(
        rect.right() - pad - arrow_btn_sz,
        nav_y,
        arrow_btn_sz,
        arrow_btn_sz,
    );
    ctx.scene
        .fill_rounded_rect(next_btn, t.radius.small, t.colors.shade);
    ctx.label_center(
        next_btn.center().x,
        next_btn.center().y,
        "›",
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let month_idx = view_month.clamp(1, 12);
    let title = format!("{} {}", month_name(month_idx, i18n), view_year);
    ctx.label_center(
        rect.center().x,
        nav_y + arrow_btn_sz / 2.0,
        &title,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    let grid_x = rect.x() + pad;
    let grid_w = rect.width() - 2.0 * pad;
    let cell_w = grid_w / 7.0;
    let weekdays = [
        i18n.tr("Mon"),
        i18n.tr("Tue"),
        i18n.tr("Wed"),
        i18n.tr("Thu"),
        i18n.tr("Fri"),
        i18n.tr("Sat"),
        i18n.tr("Sun"),
    ];
    let day_names_y = nav_y + arrow_btn_sz + t.spacing.md;

    for (col, wname) in weekdays.iter().enumerate() {
        let cx = grid_x + col as f64 * cell_w + cell_w / 2.0;
        ctx.label_center(
            cx,
            day_names_y + 8.0,
            wname,
            t.typography.caption.size,
            weight::BOLD,
            t.colors.dim_text,
        );
    }

    let grid_start_y = day_names_y + 24.0;
    let cell_h = 28.0;
    let first_weekday = first_weekday_of_month(view_year, view_month);
    let total_days = days_in_month(view_year, view_month);
    let month_holidays: Vec<Holiday> = if holiday_country.is_empty() {
        Vec::new()
    } else {
        holidays::year_holidays(holiday_country, view_year as i32)
            .into_iter()
            .filter(|holiday| holiday.date.month == view_month)
            .collect()
    };

    for day in 1..=total_days {
        let cell_idx = first_weekday + (day - 1) as usize;
        let col = cell_idx % 7;
        let row = cell_idx / 7;
        let cx = grid_x + col as f64 * cell_w + cell_w / 2.0;
        let cy = grid_start_y + row as f64 * cell_h + cell_h / 2.0;
        let cell_rect = Rect::from_xywh(cx - 13.0, cy - 13.0, 26.0, 26.0);

        let is_today = view_year == today_year && view_month == today_month && day == today_day;
        let is_selected = selected_day == Some(day);
        let day_key = format!("{view_year:04}-{view_month:02}-{day:02}");
        let has_event = events.iter().any(|event| event.date == day_key);
        let has_holiday = month_holidays.iter().any(|holiday| holiday.date.day == day);

        if is_today {
            ctx.scene
                .fill_rounded_rect(cell_rect, 13.0, t.colors.accent);
            ctx.label_center(
                cx,
                cy,
                &day.to_string(),
                t.typography.caption.size,
                weight::BOLD,
                t.colors.accent_fg,
            );
        } else if is_selected {
            ctx.scene.fill_rounded_rect(cell_rect, 13.0, t.colors.shade);
            ctx.scene
                .stroke_rounded_rect(cell_rect, 13.0, 1.5, t.colors.accent);
            ctx.label_center(
                cx,
                cy,
                &day.to_string(),
                t.typography.caption.size,
                weight::BOLD,
                t.colors.text,
            );
        } else {
            ctx.label_center(
                cx,
                cy,
                &day.to_string(),
                t.typography.caption.size,
                if has_holiday {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                },
                if has_holiday {
                    t.colors.warning
                } else {
                    t.colors.text
                },
            );
        }
        if has_event {
            ctx.scene.fill_circle(
                Point::new(cx - if has_holiday { 3.0 } else { 0.0 }, cy + 9.0),
                2.0,
                if is_today {
                    t.colors.accent_fg
                } else {
                    t.colors.accent
                },
            );
        }
        if has_holiday {
            ctx.scene.fill_circle(
                Point::new(cx + if has_event { 3.0 } else { 0.0 }, cy + 9.0),
                2.0,
                t.colors.warning,
            );
        }
    }

    // Nadchodzące święta i wydarzenia + skrót do pełnego kalendarza.
    let list_top = grid_start_y + 6.0 * cell_h + 4.0;
    let open = calendar_open_button_rect(rect, t);
    let list_bottom = open.y() - 8.0;
    let header_y = list_top + 8.0;
    let upcoming_label = i18n.tr("Upcoming events").to_owned();
    ctx.label_left(
        rect.x() + pad,
        header_y,
        &upcoming_label,
        t.typography.caption.size - 1.0,
        weight::BOLD,
        t.colors.dim_text,
    );
    let upcoming = calendar_upcoming(
        &month_holidays,
        view_year,
        view_month,
        today_year,
        today_month,
        today_day,
        events,
    );
    let rows_top = header_y + 16.0;
    let row_h = 30.0;
    let row_gap = 4.0;
    let available = (list_bottom - rows_top).max(0.0);
    let max_rows = (((available + row_gap) / (row_h + row_gap)).floor() as usize).clamp(1, 2);
    if upcoming.is_empty() {
        let no_events = i18n.tr("No events").to_owned();
        ctx.label_left(
            rect.x() + pad,
            rows_top + 10.0,
            &no_events,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
    } else {
        for (i, item) in upcoming.iter().take(max_rows).enumerate() {
            let row = Rect::from_xywh(
                rect.x() + pad,
                rows_top + i as f64 * (row_h + row_gap),
                grid_w,
                row_h,
            );
            paint_inner_surface(ctx, row, t.radius.small);
            let color = if item.holiday {
                t.colors.warning
            } else {
                t.colors.accent
            };
            panel_icon(
                ctx,
                IconName::Clock,
                Rect::from_xywh(row.x() + 10.0, row.center().y - 8.0, 16.0, 16.0),
                color,
            );
            let date_label = format!("{:02}.{:02}", view_month, item.day);
            ctx.label_left(
                row.x() + 34.0,
                row.center().y,
                &date_label,
                t.typography.caption.size,
                weight::MEDIUM,
                t.colors.text,
            );
            let label = if item.holiday {
                i18n.tr(&item.label).to_owned()
            } else {
                let time = match item.time {
                    Some(minute) => format_calendar_time(minute, use_24h),
                    None => i18n.tr("All day").to_owned(),
                };
                format!("{time} · {}", item.label)
            };
            let label_x = row.x() + 74.0;
            let label_w = (row.right() - 10.0 - label_x).max(0.0);
            let size = t.typography.caption.size - 1.0;
            let label = ellipsize(&label, label_w, size, weight::NORMAL, ctx.text);
            ctx.label_left(
                label_x,
                row.center().y,
                &label,
                size,
                weight::NORMAL,
                t.colors.text,
            );
        }
    }

    paint_inner_surface(ctx, open, t.radius.small);
    ctx.scene
        .fill_rounded_rect(open, t.radius.small, t.colors.accent);
    let open_label = i18n.tr("Open calendar").to_owned();
    ctx.label_center(
        open.center().x,
        open.center().y,
        &open_label,
        t.typography.caption.size,
        weight::BOLD,
        t.colors.accent_fg,
    );
}

fn format_calendar_time(minute: u32, use_24h: bool) -> String {
    if use_24h {
        format!("{:02}:{:02}", minute / 60, minute % 60)
    } else {
        let suffix = if minute / 60 < 12 { "AM" } else { "PM" };
        let hour = match (minute / 60) % 12 {
            0 => 12,
            hour => hour,
        };
        format!("{hour}:{:02} {suffix}", minute % 60)
    }
}

pub fn calendar_popup_hit(
    rect: Rect,
    theme: &Theme,
    p: Point,
    view_year: i64,
    view_month: u32,
) -> Option<CalendarAction> {
    if !rect.contains(p) {
        return None;
    }
    let pad = theme.spacing.lg;
    let sep_y = rect.y() + pad + 54.0;
    let nav_y = sep_y + theme.spacing.md;
    let arrow_btn_sz = 26.0;

    let prev_btn = Rect::from_xywh(rect.x() + pad, nav_y, arrow_btn_sz, arrow_btn_sz);
    if prev_btn.contains(p) {
        return Some(CalendarAction::PrevMonth);
    }

    let next_btn = Rect::from_xywh(
        rect.right() - pad - arrow_btn_sz,
        nav_y,
        arrow_btn_sz,
        arrow_btn_sz,
    );
    if next_btn.contains(p) {
        return Some(CalendarAction::NextMonth);
    }

    if calendar_open_button_rect(rect, theme).contains(p) {
        return Some(CalendarAction::OpenApp);
    }

    let day_names_y = nav_y + arrow_btn_sz + theme.spacing.md;
    let grid_start_y = day_names_y + 24.0;
    let grid_x = rect.x() + pad;
    let grid_w = rect.width() - 2.0 * pad;
    let cell_w = grid_w / 7.0;
    let cell_h = 28.0;

    let first_weekday = first_weekday_of_month(view_year, view_month);
    let total_days = days_in_month(view_year, view_month);

    for day in 1..=total_days {
        let cell_idx = first_weekday + (day - 1) as usize;
        let col = cell_idx % 7;
        let row = cell_idx / 7;
        let cx = grid_x + col as f64 * cell_w + cell_w / 2.0;
        let cy = grid_start_y + row as f64 * cell_h + cell_h / 2.0;
        let cell_rect = Rect::from_xywh(cx - 13.0, cy - 13.0, 26.0, 26.0);
        if cell_rect.contains(p) {
            return Some(CalendarAction::SelectDay(day));
        }
    }

    None
}

// ── Centrum powiadomień (obok kalendarza, otwierane kliknięciem w zegar) ──

/// Szerokość karty centrum powiadomień.
pub const NOTIFICATIONS_W: f64 = 360.0;
/// Maksymalna wysokość karty centrum powiadomień.
pub const NOTIFICATIONS_H: f64 = 440.0;
/// Minimalna (pusta) wysokość karty — stan „brak powiadomień”.
const NOTIFICATIONS_MIN_H: f64 = 180.0;
/// Wysokość nagłówka (od góry karty do pierwszego wiersza).
const NOTIFY_HEADER_H: f64 = 44.0;
/// Wysokość wiersza powiadomienia.
const NOTIFY_ROW_H: f64 = 56.0;
/// Szerokość przycisku „Wyczyść”.
const NOTIFY_CLEAR_W: f64 = 74.0;

/// Prostokąt centrum powiadomień — **po lewej** stronie kalendarza.
///
/// Karta rośnie z liczbą powiadomień (do [`NOTIFICATIONS_H`]), więc pusty stan
/// nie zajmuje pół ekranu. Gdy po lewej brakuje miejsca (wąski ekran), karta
/// przeskakuje na prawo, żeby nie wyjechać za krawędź.
/// Prostokąt centrum powiadomień — pod dzwonkiem na pasku.
///
/// Karta rośnie z liczbą powiadomień (do [`NOTIFICATIONS_H`]), więc pusty stan
/// nie zajmuje pół ekranu. Jest niezależna od kalendarza — kalendarz otwiera zegar.
pub fn notification_center_rect(bar: Rect, theme: &Theme, count: usize) -> Rect {
    let bell = indicator_rect(bar, theme, IndicatorKind::Notifications);
    let x = (bell.right() - NOTIFICATIONS_W)
        .clamp(10.0, (bar.right() - NOTIFICATIONS_W - 10.0).max(10.0));
    let max_rows = ((NOTIFICATIONS_H - NOTIFY_HEADER_H - theme.spacing.md) / NOTIFY_ROW_H)
        .floor()
        .max(0.0) as usize;
    let visible = count.min(max_rows);
    let h = (NOTIFY_HEADER_H + visible as f64 * NOTIFY_ROW_H + theme.spacing.md)
        .clamp(NOTIFICATIONS_MIN_H, NOTIFICATIONS_H);
    Rect::from_xywh(x, bar.bottom() + 6.0, NOTIFICATIONS_W, h)
}

/// Rozmieszczenie elementów centrum powiadomień.
pub struct NotificationLayout {
    pub header: Rect,
    pub clear: Rect,
    /// Widoczne wiersze, od najnowszego.
    pub rows: Vec<Rect>,
}

/// Liczy układ centrum dla `count` powiadomień (spójny dla rysowania i trafień).
pub fn notification_layout(rect: Rect, theme: &Theme, count: usize) -> NotificationLayout {
    let pad = theme.spacing.md;
    let header = Rect::from_xywh(
        rect.x() + pad,
        rect.y() + pad + 2.0,
        (rect.width() - 2.0 * pad - NOTIFY_CLEAR_W - 8.0).max(0.0),
        22.0,
    );
    let clear = Rect::from_xywh(
        rect.right() - pad - NOTIFY_CLEAR_W,
        rect.y() + pad,
        NOTIFY_CLEAR_W,
        26.0,
    );
    let max_rows = ((rect.height() - NOTIFY_HEADER_H - pad) / NOTIFY_ROW_H)
        .floor()
        .max(0.0) as usize;
    let rows = (0..count.min(max_rows))
        .map(|i| {
            Rect::from_xywh(
                rect.x() + pad,
                rect.y() + NOTIFY_HEADER_H + i as f64 * NOTIFY_ROW_H,
                rect.width() - 2.0 * pad,
                NOTIFY_ROW_H - 4.0,
            )
        })
        .collect();
    NotificationLayout {
        header,
        clear,
        rows,
    }
}

/// Trafienie w centrum powiadomień.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationHit {
    /// Przycisk „Wyczyść” (czyści całą historię).
    ClearAll,
    /// Wiersz liczony od najnowszego (0 = najnowsze powiadomienie).
    Row(usize),
}

/// Co znajduje się pod punktem `p` w centrum powiadomień.
pub fn notification_center_hit(
    rect: Rect,
    theme: &Theme,
    count: usize,
    p: Point,
) -> Option<NotificationHit> {
    if !rect.contains(p) {
        return None;
    }
    let l = notification_layout(rect, theme, count);
    if count > 0 && l.clear.contains(p) {
        return Some(NotificationHit::ClearAll);
    }
    l.rows
        .iter()
        .position(|r| r.contains(p))
        .map(NotificationHit::Row)
}

/// Rysuje centrum powiadomień z historią (najnowsze na górze).
pub fn paint_notification_center(
    ctx: &mut PaintCtx,
    rect: Rect,
    history: &[Notification],
    dnd: bool,
    hover: Option<usize>,
    i18n: &LunaI18n,
) {
    let t = ctx.theme;
    let l = notification_layout(rect, t, history.len());
    paint_popup_surface(ctx, rect, t.radius.large);

    let notifications_label = i18n.tr("Notifications").to_owned();
    ctx.label_left(
        l.header.x(),
        l.header.center().y,
        &notifications_label,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );

    if !history.is_empty() {
        ctx.scene
            .fill_rounded_rect(l.clear, t.radius.small, t.colors.shade);
        let clear_label = i18n.tr("Clear").to_owned();
        ctx.label_center(
            l.clear.center().x,
            l.clear.center().y,
            &clear_label,
            t.typography.caption.size,
            weight::MEDIUM,
            t.colors.text,
        );
    }

    if history.is_empty() {
        let cy = rect.center().y;
        let icon = Rect::from_xywh(rect.center().x - 16.0, cy - 44.0, 32.0, 32.0);
        panel_icon(ctx, IconName::Info, icon, t.colors.dim_text);
        let empty_label = i18n.tr("No notifications").to_owned();
        ctx.label_center(
            rect.center().x,
            cy + 4.0,
            &empty_label,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
        if dnd {
            let dnd_label = i18n.tr("Do Not Disturb").to_owned();
            ctx.label_center(
                rect.center().x,
                cy + 26.0,
                &dnd_label,
                t.typography.caption.size,
                weight::NORMAL,
                t.colors.accent,
            );
        }
        return;
    }

    let body = t.typography.body.size;
    let cap = t.typography.caption.size;
    for (row, r) in l.rows.iter().enumerate() {
        let idx = history.len() - 1 - row;
        let n = &history[idx];
        if hover == Some(row) {
            ctx.scene
                .fill_rounded_rect(*r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let icon = Rect::from_xywh(r.x() + 4.0, r.center().y - 14.0, 28.0, 28.0);
        ctx.scene
            .fill_rounded_rect(icon, t.radius.small, t.colors.accent.scale_alpha(0.18));
        panel_icon(
            ctx,
            n.icon,
            Rect::from_xywh(icon.x() + 6.0, icon.y() + 6.0, 16.0, 16.0),
            t.colors.accent,
        );

        let app_w = ctx.text.measure(&n.app, cap, weight::NORMAL).width;
        let text_x = icon.right() + 10.0;
        let title_w = (r.right() - 4.0 - text_x - app_w - 8.0).max(0.0);
        let title = ellipsize(&n.title, title_w, body, weight::MEDIUM, ctx.text);
        ctx.label_left(
            text_x,
            r.y() + 16.0,
            &title,
            body,
            weight::MEDIUM,
            t.colors.text,
        );
        ctx.label_right(
            r.right() - 4.0,
            r.y() + 16.0,
            &n.app,
            cap,
            weight::NORMAL,
            t.colors.dim_text,
        );

        let body_text = ellipsize(
            &n.body,
            r.right() - 4.0 - text_x,
            cap,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            text_x,
            r.y() + 36.0,
            &body_text,
            cap,
            weight::NORMAL,
            t.colors.dim_text,
        );
        ctx.scene.fill_rect(
            Rect::from_xywh(r.x() + 2.0, r.bottom(), r.width() - 4.0, 1.0),
            t.colors.border.scale_alpha(0.5),
        );
    }

    let more = history.len().saturating_sub(l.rows.len());
    if more > 0 {
        let more_label = i18n.tr_args("+{n} more", &[("n", &more.to_string())]);
        ctx.label_center(
            rect.center().x,
            rect.bottom() - 10.0,
            &more_label,
            cap,
            weight::NORMAL,
            t.colors.dim_text,
        );
    }
}

/// Zwraca prostokąt aktywnego popupu (do testowania kliknięć poza nim).
pub fn popup_bounding_rect(
    popup: ActivePopup,
    bar: Rect,
    larea: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Option<Rect> {
    match popup {
        ActivePopup::None => None,
        ActivePopup::Launcher => Some(larea),
        ActivePopup::Wifi => Some(wifi_popup_rect(bar, theme, text, state)),
        ActivePopup::Volume => Some(volume_popup_rect(bar, theme, 0)),
        ActivePopup::Notifications => {
            Some(notification_center_rect(bar, theme, state.notifications))
        }
        ActivePopup::Calendar => Some(calendar_popup_rect(bar, theme)),
        ActivePopup::TaskMenu => None,
        ActivePopup::Quick => Some(quick_panel_rect(bar, theme)),
        ActivePopup::Tray => Some(tray_menu_rect(bar, theme, text, state)),
        // Menu kontekstowe tray’a ma prostokąt zależny od klikniętej ikony.
        ActivePopup::TrayContext | ActivePopup::GlobalMenu => None,
    }
}

/// Prostokąt przycisku otwierającego dany popup na pasku.
pub fn popup_trigger_rect(
    popup: ActivePopup,
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Option<Rect> {
    match popup {
        ActivePopup::None => None,
        ActivePopup::Launcher => Some(burger_rect(bar, theme)),
        ActivePopup::Wifi => Some(indicator_rect(bar, theme, IndicatorKind::Network)),
        ActivePopup::Volume => Some(indicator_rect(bar, theme, IndicatorKind::Volume)),
        ActivePopup::Notifications => {
            Some(indicator_rect(bar, theme, IndicatorKind::Notifications))
        }
        ActivePopup::Calendar => Some(clock_rect(bar, theme, text, state)),
        // Menu taskbara ma własny prostokąt (zależny od klikniętego przycisku).
        ActivePopup::TaskMenu => None,
        ActivePopup::Quick => Some(indicator_rect(bar, theme, IndicatorKind::User)),
        ActivePopup::Tray => tray_layout(bar, theme, text, state).overflow.or_else(|| {
            tray_layout(bar, theme, text, state)
                .icons
                .last()
                .map(|(r, _)| *r)
        }),
        ActivePopup::TrayContext | ActivePopup::GlobalMenu => None,
    }
}

/// Ikona dla okna w taskbarze (heurystyka po `app_id` i tytule).
///
/// Protokół `zwlr_foreign_toplevel` nie przekazuje ikony aplikacji, więc dobieramy
/// ją z naszego zestawu — tak jak launcher dopasowuje wpisy `.desktop`.
pub fn task_icon(task: &Task) -> IconName {
    crate::apps::icon_for_hint(&task.app_id, &task.title, None, &[], "")
}

/// Grupa okien jednej aplikacji — stack na pasku zadań z plakietką liczby okien.
#[derive(Debug, Clone)]
pub struct TaskGroup {
    /// Indeksy okien w [`PanelState::tasks`] (w kolejności pojawienia się).
    pub indices: Vec<usize>,
    /// Okno reprezentujące grupę: aktywne, inaczej ostatnie.
    pub primary: usize,
    /// Ikona aplikacji (z reprezentanta).
    pub icon: IconName,
    /// Etykieta: tytuł jednego okna albo nazwa aplikacji dla stacku.
    pub label: String,
    /// Czy któryś wariant okna jest aktywny.
    pub active: bool,
    /// Wszystkie okna w grupie są zminimalizowane.
    pub minimized: bool,
    pub maximized: bool,
    /// Klucz grupowania (`app_id`; puste `app_id` nie łączy różnych okien).
    key: String,
}

impl TaskGroup {
    /// Liczba okien w stacku.
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Grupa jednoelementowa — używana na pionowym pasku, gdzie nie stosujemy stacków.
    fn solo(index: usize, task: &Task) -> Self {
        Self {
            indices: vec![index],
            primary: index,
            icon: task_icon(task),
            label: task_label(task),
            active: task.active,
            minimized: task.minimized,
            maximized: task.maximized,
            key: format!("__vert{index}"),
        }
    }
}

/// Grupuje okna po `app_id`, zachowując kolejność pierwszego wystąpienia.
///
/// Okna bez `app_id` dostają unikalny klucz — nie chcemy sklejać przypadkowych
/// aplikacji tylko dlatego, że kompozytor nie podał identyfikatora.
pub fn task_groups(tasks: &[Task]) -> Vec<TaskGroup> {
    let mut groups: Vec<TaskGroup> = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let key = if task.app_id.trim().is_empty() {
            format!("__task{index}")
        } else {
            task.app_id.clone()
        };
        if let Some(group) = groups.iter_mut().find(|g| g.key == key) {
            group.indices.push(index);
        } else {
            groups.push(TaskGroup {
                indices: vec![index],
                primary: index,
                icon: task_icon(task),
                label: String::new(),
                active: false,
                minimized: false,
                maximized: false,
                key,
            });
        }
    }
    for group in &mut groups {
        group.active = group.indices.iter().any(|&i| tasks[i].active);
        group.minimized = group.indices.iter().all(|&i| tasks[i].minimized);
        group.primary = group
            .indices
            .iter()
            .copied()
            .find(|&i| tasks[i].active)
            .or_else(|| group.indices.last().copied())
            .unwrap_or(0);
        let primary = &tasks[group.primary];
        group.icon = task_icon(primary);
        group.maximized = primary.maximized;
        // Dla stacku pokazujemy nazwę aplikacji, a nie tytuł jednego z okien
        // (tytuły mogą się różnić, np. karty przeglądarki).
        group.label = if group.indices.len() == 1 {
            task_label(primary)
        } else {
            crate::apps::name_for_app_id(&primary.app_id)
                .or_else(|| {
                    // Tytuły okien często mają formę „Aplikacja — dokument”.
                    [" — ", " - ", " – ", ": "]
                        .iter()
                        .find_map(|sep| {
                            primary
                                .title
                                .split_once(sep)
                                .map(|(head, _)| head.trim().to_owned())
                        })
                        .filter(|head| !head.is_empty())
                })
                .unwrap_or_else(|| task_label(primary))
        };
    }
    groups
}

/// Szerokość plakietki z liczbą okien.
const TASK_BADGE_W: f64 = 20.0;

/// Rozmieszczenie **grup** okien (stacków) w pasku.
///
/// Najpierw próbujemy wariantu z ikoną i nazwą. Gdy grup jest dużo i nie mieszczą się
/// przed zegarem, przechodzimy na **same ikony** (kwadratowe przyciski).
///
/// `clock` to prostokąt zegara/daty: taskbar kończy się przed jego **lewą** krawędzią
/// (plus [`Theme::spacing`]`::lg`), a nie tylko przed środkiem paska.
pub fn task_group_layout(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    groups: &[TaskGroup],
    clock: Rect,
) -> (Vec<Rect>, bool) {
    let t = theme;
    let cy = bar.center().y;
    let cap = t.typography.caption.size;
    let icon = 20.0;
    let start = burger_rect(bar, t).right() + t.spacing.md + 1.0 + t.spacing.md;
    // Zostawiamy świadomy oddech przed centralnym zegarem, nawet gdy panel
    // ma kilka grup okien. Dzięki temu taskbar nie skleja się z datą.
    let limit = clock.x() - t.spacing.xl - t.spacing.sm;
    let badge = |group: &TaskGroup| {
        if group.len() > 1 {
            TASK_BADGE_W
        } else {
            0.0
        }
    };

    let layout = |icon_only: bool| {
        let mut x = start;
        let mut rects = Vec::new();
        for group in groups {
            let w = if icon_only {
                2.0 * t.spacing.sm + icon
            } else {
                (text.measure(&group.label, cap, weight::MEDIUM).width
                    + icon
                    + t.spacing.sm
                    + 2.0 * t.spacing.md
                    + badge(group))
                .min(220.0)
            };
            if x + w > limit {
                break;
            }
            rects.push(Rect::from_xywh(x, cy - 13.0, w, 26.0));
            x += w + t.spacing.md;
        }
        rects
    };

    let labeled = layout(false);
    if labeled.len() == groups.len() {
        (labeled, false)
    } else {
        (layout(true), true)
    }
}

/// Rozmieszczenie przycisków okien (po jednym prostokącie na okno, ale okna
/// jednej aplikacji dzielą prostokąt swojej grupy).
pub fn task_layout(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    tasks: &[Task],
    clock: Rect,
) -> (Vec<Rect>, bool) {
    let groups = task_groups(tasks);
    let (group_rects, icon_only) = task_group_layout(bar, theme, text, &groups, clock);
    let mut rects = vec![Rect::ZERO; tasks.len()];
    for (group, rect) in groups.iter().zip(group_rects) {
        for &index in &group.indices {
            rects[index] = rect;
        }
    }
    (rects, icon_only)
}

/// Rozmieszczenie przycisków okien (bez informacji o trybie ikon).
pub fn task_rects(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    tasks: &[Task],
    clock: Rect,
) -> Vec<Rect> {
    task_layout(bar, theme, text, tasks, clock).0
}

/// Akcje menu kontekstowego przycisku okna (PPM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMenuAction {
    /// Pokaż zminimalizowane okno.
    Show,
    /// Zrzut aktywnego ekranu (menu zrzutów).
    ScreenshotActive,
    /// Zrzut wszystkich wykrytych ekranów.
    ScreenshotAll,
    /// Zrzut konkretnego wyjścia (indeks w liście wyjść menu).
    ScreenshotOutput(usize),
    /// Interaktywne zaznaczenie wycinka.
    ScreenshotRegion,
    /// Nagraj aktywny ekran (bez audio).
    RecordStart,
    /// Nagraj aktywny ekran razem z audio.
    RecordStartAudio,
    /// Interaktywne zaznaczenie obszaru do nagrania.
    RecordRegion,
    /// Interaktywne zaznaczenie obszaru do nagrania z dźwiękiem.
    RecordRegionAudio,
    /// Zatrzymaj trwające nagrywanie.
    RecordStop,
    /// Schowaj (zminimalizuj) widoczne okno.
    Minimize,
    /// Zmaksymalizuj widoczne okno.
    Maximize,
    /// Przywróć zmaksymalizowane okno.
    Restore,
    /// Zamknij program.
    Close,
    MoveTo(usize),
}

/// Wysokość pozycji menu taskbara.
pub const TASK_MENU_ITEM_H: f64 = 30.0;

/// Prostokąt menu kontekstowego pod przyciskiem okna.
pub fn task_menu_rect(anchor: Rect, bar: Rect, items: usize, _theme: &Theme) -> Rect {
    let pad = 6.0;
    let w = 240.0;
    let h = items as f64 * TASK_MENU_ITEM_H + 2.0 * pad;
    let min_x = bar.x() + 4.0;
    let max_x = (bar.right() - w - 4.0).max(min_x);
    let x = (anchor.center().x - w / 2.0).clamp(min_x, max_x);
    Rect::from_xywh(x, bar.bottom() + 4.0, w, h)
}

/// Prostokąt karty podglądu okna pod przyciskiem taskbara.
///
/// Rect of the window-preview card anchored to a taskbar button.
pub fn task_preview_rect_at(
    anchor: Rect,
    bar: Rect,
    position: PanelPosition,
    width: f64,
    height: f64,
) -> Rect {
    place_popup(bar, position, anchor, width, height, 6.0)
}

/// Rysuje kartę podglądu okna: miniaturę i tytuł. Zwraca prostokąt karty.
///
/// Draws a window-preview card: thumbnail plus title. Returns the card rect.
pub fn paint_task_preview(
    ctx: &mut PaintCtx,
    image: Arc<ImageData>,
    title: &str,
    anchor: Rect,
    bar: Rect,
    position: PanelPosition,
) -> Rect {
    let t = ctx.theme;
    let max_w = 360.0;
    let max_h = 240.0;
    let iw = image.width.max(1) as f64;
    let ih = image.height.max(1) as f64;
    let scale = (max_w / iw).min(max_h / ih).min(1.0);
    let dw = (iw * scale).round().max(1.0);
    let dh = (ih * scale).round().max(1.0);
    let pad = 8.0;
    let title_h = 26.0;
    let card = task_preview_rect_at(
        anchor,
        bar,
        position,
        dw + 2.0 * pad,
        dh + 2.0 * pad + title_h,
    );
    paint_popup_surface(ctx, card, t.radius.medium);
    let image_rect = Rect::from_xywh(card.x() + pad, card.y() + pad, dw, dh);
    ctx.scene.image(image_rect, image);
    ctx.scene
        .stroke_rounded_rect(image_rect, t.radius.small, 1.0, t.colors.border);
    let body = t.typography.body.size;
    let label = ellipsize(
        title,
        card.width() - 2.0 * pad,
        body,
        weight::MEDIUM,
        ctx.text,
    );
    ctx.label_left(
        image_rect.x(),
        image_rect.bottom() + (pad + title_h) / 2.0,
        &label,
        body,
        weight::MEDIUM,
        t.colors.text,
    );
    card
}

/// Indeks pozycji menu pod punktem `p`.
pub fn task_menu_item_at(rect: Rect, items: usize, p: Point) -> Option<usize> {
    let pad = 6.0;
    let inner = Rect::from_xywh(
        rect.x() + pad,
        rect.y() + pad,
        rect.width() - 2.0 * pad,
        items as f64 * TASK_MENU_ITEM_H,
    );
    if !inner.contains(p) {
        return None;
    }
    let i = ((p.y - inner.y()) / TASK_MENU_ITEM_H).floor() as usize;
    (i < items).then_some(i)
}

/// Rysuje menu kontekstowe taskbara.
pub fn paint_task_menu(
    ctx: &mut PaintCtx,
    rect: Rect,
    labels: &[String],
    actions: &[TaskMenuAction],
    hovered: Option<usize>,
) {
    let t = ctx.theme;
    paint_popup_surface(ctx, rect, t.radius.medium);
    let pad = 6.0;
    let inner = Rect::from_xywh(
        rect.x() + pad,
        rect.y() + pad,
        rect.width() - 2.0 * pad,
        labels.len() as f64 * TASK_MENU_ITEM_H,
    );
    for (i, label) in labels.iter().enumerate() {
        let row = Rect::from_xywh(
            inner.x(),
            inner.y() + i as f64 * TASK_MENU_ITEM_H,
            inner.width(),
            TASK_MENU_ITEM_H,
        );
        if hovered == Some(i) {
            ctx.scene
                .fill_rounded_rect(row, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let icon = match actions.get(i) {
            Some(TaskMenuAction::Show) => IconName::App,
            Some(TaskMenuAction::ScreenshotActive) => IconName::Screenshot,
            Some(TaskMenuAction::ScreenshotAll) | Some(TaskMenuAction::ScreenshotOutput(_)) => {
                IconName::Monitor
            }
            Some(TaskMenuAction::ScreenshotRegion) => IconName::Maximize,
            Some(TaskMenuAction::RecordStop) => IconName::Pause,
            Some(TaskMenuAction::RecordStart)
            | Some(TaskMenuAction::RecordStartAudio)
            | Some(TaskMenuAction::RecordRegion)
            | Some(TaskMenuAction::RecordRegionAudio) => IconName::Record,
            Some(TaskMenuAction::Minimize) => IconName::Minimize,
            Some(TaskMenuAction::Maximize) => IconName::Maximize,
            Some(TaskMenuAction::Restore) => IconName::Minimize,
            Some(TaskMenuAction::Close) => IconName::Close,
            Some(TaskMenuAction::MoveTo(_)) => IconName::Grid,
            None => IconName::App,
        };
        let isz = 18.0;
        let icon_rect = Rect::from_xywh(row.x() + 8.0, row.center().y - isz / 2.0, isz, isz);
        panel_icon(ctx, icon, icon_rect, t.colors.text);
        let text_x = icon_rect.right() + 10.0;
        let avail = (row.right() - 8.0 - text_x).max(0.0);
        let label = ellipsize(
            label,
            avail,
            t.typography.body.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            text_x,
            row.center().y,
            &label,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
        );
    }
}

// ── Menu zrzutów ekranu (karta akcji) ──

/// Szerokość karty zrzutów.
const SHOT_CARD_W: f64 = 520.0;
/// Wewnętrzny margines karty.
const SHOT_CARD_PAD: f64 = 12.0;
/// Wysokość nagłówka karty.
const SHOT_HEADER_H: f64 = 36.0;
/// Wysokość głównego kafelka „Aktywny ekran”.
const SHOT_PRIMARY_H: f64 = 58.0;
/// Wysokość pozostałych kafelków.
const SHOT_TILE_H: f64 = 44.0;
/// Odstęp między elementami karty.
const SHOT_GAP: f64 = 8.0;
/// Bok ikony w kafelku.
const SHOT_ICON: f64 = 18.0;

fn screenshot_icon(action: Option<&TaskMenuAction>) -> IconName {
    match action {
        Some(TaskMenuAction::ScreenshotActive) => IconName::Screenshot,
        Some(TaskMenuAction::ScreenshotAll) => IconName::Grid,
        Some(TaskMenuAction::ScreenshotRegion) => IconName::Maximize,
        Some(TaskMenuAction::RecordStop) => IconName::Pause,
        Some(TaskMenuAction::RecordStart)
        | Some(TaskMenuAction::RecordStartAudio)
        | Some(TaskMenuAction::RecordRegion)
        | Some(TaskMenuAction::RecordRegionAudio) => IconName::Record,
        Some(TaskMenuAction::ScreenshotOutput(_)) | None => IconName::Monitor,
        _ => IconName::Screenshot,
    }
}

fn screenshot_secondary_rows(count: usize) -> usize {
    let secondary = count.saturating_sub(1);
    (secondary + 1) / 2
}

fn screenshot_card_height(count: usize) -> f64 {
    let rows = screenshot_secondary_rows(count);
    let secondary = if rows == 0 {
        0.0
    } else {
        SHOT_GAP + rows as f64 * SHOT_TILE_H + rows.saturating_sub(1) as f64 * SHOT_GAP
    };
    SHOT_CARD_PAD * 2.0 + SHOT_HEADER_H + SHOT_GAP + SHOT_PRIMARY_H + secondary
}

fn screenshot_chip_width(label: &str, theme: &Theme, text: &dyn TextLayout) -> f64 {
    let size = theme.typography.body.size;
    let width = text.measure(label, size, weight::MEDIUM).width;
    (SHOT_CARD_PAD * 2.0 + SHOT_ICON + SHOT_GAP + width).max(SHOT_TILE_H)
}

/// Prostokąt karty zrzutów wyśrodkowanej przy pasku.
///
/// Rect of the screenshot card centered under the bar.
pub fn screenshot_pill_rect_at(
    bar: Rect,
    position: PanelPosition,
    labels: &[String],
    theme: &Theme,
    _text: &dyn TextLayout,
) -> Rect {
    let height = screenshot_card_height(labels.len());
    let width = SHOT_CARD_W.max(
        screenshot_chip_width(
            labels.first().map(String::as_str).unwrap_or(""),
            theme,
            _text,
        ) + SHOT_CARD_PAD * 2.0,
    );
    let anchor = Rect::from_xywh(bar.center().x, bar.y(), 1.0, bar.height());
    place_popup(bar, position, anchor, width, height, 6.0)
}

/// Prostokąty kafelków wewnątrz karty (ta sama geometria w rysowaniu i trafieniach).
///
/// Tile rects inside the card (the same geometry for painting and hit-testing).
pub fn screenshot_chip_rects(
    pill: Rect,
    labels: &[String],
    _theme: &Theme,
    _text: &dyn TextLayout,
) -> Vec<Rect> {
    if labels.is_empty() {
        return Vec::new();
    }
    let inner_x = pill.x() + SHOT_CARD_PAD;
    let inner_w = (pill.width() - SHOT_CARD_PAD * 2.0).max(0.0);
    let primary_y = pill.y() + SHOT_CARD_PAD + SHOT_HEADER_H + SHOT_GAP;
    let mut rects = vec![Rect::from_xywh(inner_x, primary_y, inner_w, SHOT_PRIMARY_H)];

    let secondary = labels.len() - 1;
    let rows = screenshot_secondary_rows(labels.len());
    let col_w = ((inner_w - SHOT_GAP) / 2.0).max(0.0);
    let start_y = primary_y + SHOT_PRIMARY_H + SHOT_GAP;
    for index in 0..secondary {
        let row = index / 2;
        let col = index % 2;
        let last_odd = rows > 0 && index + 1 == secondary && secondary % 2 == 1;
        let width = if last_odd { inner_w } else { col_w };
        let x = if last_odd {
            inner_x
        } else {
            inner_x + col as f64 * (col_w + SHOT_GAP)
        };
        let y = start_y + row as f64 * (SHOT_TILE_H + SHOT_GAP);
        rects.push(Rect::from_xywh(x, y, width, SHOT_TILE_H));
    }
    rects
}

/// Indeks kafelka karty pod punktem `p`.
///
/// Index of the card tile under `p`.
pub fn screenshot_chip_at(
    pill: Rect,
    labels: &[String],
    theme: &Theme,
    text: &dyn TextLayout,
    p: Point,
) -> Option<usize> {
    screenshot_chip_rects(pill, labels, theme, text)
        .iter()
        .position(|rect| rect.contains(p))
}

/// Rysuje kartę zrzutów: nagłówek, duży kafelek aktywnego ekranu i siatkę akcji.
///
/// Draws the screenshot card: header, a large active-screen tile and an action grid.
pub fn paint_screenshot_menu(
    ctx: &mut PaintCtx,
    pill: Rect,
    labels: &[String],
    actions: &[TaskMenuAction],
    hovered: Option<usize>,
    i18n: &LunaI18n,
) {
    let t = *ctx.theme;
    let colors = t.colors;
    paint_popup_surface(ctx, pill, t.radius.large);

    // Nagłówek: ikona, tytuł i podpowiedź skrótu.
    let header_y = pill.y() + SHOT_CARD_PAD;
    let icon_rect = Rect::from_xywh(
        pill.x() + SHOT_CARD_PAD,
        header_y + (SHOT_HEADER_H - SHOT_ICON) / 2.0,
        SHOT_ICON,
        SHOT_ICON,
    );
    panel_icon(ctx, IconName::Screenshot, icon_rect, colors.text);
    let screenshot_label = i18n.tr("Screenshot").to_owned();
    ctx.label_left(
        icon_rect.right() + SHOT_GAP,
        header_y + SHOT_HEADER_H / 2.0,
        &screenshot_label,
        t.typography.body.size,
        weight::BOLD,
        colors.text,
    );
    ctx.label_right(
        pill.right() - SHOT_CARD_PAD,
        header_y + SHOT_HEADER_H / 2.0,
        "Print",
        t.typography.caption.size,
        weight::NORMAL,
        colors.dim_text,
    );

    for (i, (chip, label)) in screenshot_chip_rects(pill, labels, &t, ctx.text)
        .iter()
        .zip(labels)
        .enumerate()
    {
        let primary = i == 0;
        let hovered = hovered == Some(i);
        let stopping = matches!(actions.get(i), Some(TaskMenuAction::RecordStop));
        let (fill, border) = if primary {
            (
                colors.accent.scale_alpha(0.18),
                colors.accent.scale_alpha(0.55),
            )
        } else if stopping {
            (
                colors.error.scale_alpha(0.16),
                colors.error.scale_alpha(0.60),
            )
        } else if hovered {
            (libluna_widgets::hover_fill(&t), colors.accent)
        } else {
            (colors.view_bg, colors.border)
        };
        let radius = if primary {
            t.radius.medium
        } else {
            t.radius.small
        };
        ctx.scene.fill_rounded_rect(*chip, radius, fill);
        ctx.scene.stroke_rounded_rect(*chip, radius, 1.0, border);

        let icon_rect = Rect::from_xywh(
            chip.x() + SHOT_CARD_PAD,
            chip.center().y - SHOT_ICON / 2.0,
            SHOT_ICON,
            SHOT_ICON,
        );
        let icon = if primary {
            IconName::Monitor
        } else {
            screenshot_icon(actions.get(i))
        };
        let icon_color = if primary {
            colors.accent
        } else if stopping {
            colors.error
        } else {
            colors.text
        };
        panel_icon(ctx, icon, icon_rect, icon_color);
        let text_x = icon_rect.right() + SHOT_GAP;
        ctx.label_left(
            text_x,
            chip.center().y,
            label,
            t.typography.body.size,
            if primary {
                weight::BOLD
            } else {
                weight::MEDIUM
            },
            colors.text,
        );
    }
}

// ── Menu kontekstowe aplikacji w launcherze (PPM) ──

/// Akcje menu kontekstowego aplikacji w launcherze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMenuAction {
    /// Uruchom aplikację.
    Launch,
    /// Dodaj do ulubionych / usuń z ulubionych.
    ToggleFavorite,
    /// Umieść skrót `.desktop` na pulpicie.
    AddToDesktop,
    /// Uruchom z uprawnieniami administratora (`pkexec` → agent polkit Luny).
    OpenAsAdmin,
    /// Skopiuj polecenie uruchamiające do schowka.
    CopyCommand,
    /// Otwórz Sklep na pakiecie, żeby móc go odinstalować.
    Uninstall,
}

/// Jedna pozycja menu kontekstowego aplikacji.
///
/// `action == None` oznacza separator — nie da się go kliknąć.
#[derive(Debug, Clone)]
pub struct AppMenuRow {
    pub label: String,
    pub action: Option<AppMenuAction>,
    pub enabled: bool,
    /// Pozycja niebezpieczna (np. odinstalowanie) — rysowana kolorem błędu.
    pub danger: bool,
}

impl AppMenuRow {
    /// Pozioma linia rozdzielająca grupy akcji.
    pub fn separator() -> Self {
        Self {
            label: String::new(),
            action: None,
            enabled: false,
            danger: false,
        }
    }
}

/// Wysokość pozycji menu aplikacji.
pub const APP_MENU_ROW_H: f64 = 32.0;
/// Wysokość separatora w menu aplikacji.
pub const APP_MENU_SEPARATOR_H: f64 = 9.0;
/// Szerokość menu aplikacji.
pub const APP_MENU_W: f64 = 244.0;

fn app_menu_row_h(row: &AppMenuRow) -> f64 {
    if row.action.is_none() {
        APP_MENU_SEPARATOR_H
    } else {
        APP_MENU_ROW_H
    }
}

/// Prostokąt menu kontekstowego obok kafla `anchor`.
///
/// Menu otwiera się po prawej stronie kafla; gdy brakuje miejsca — po lewej.
/// Całość jest przycinana do `bounds` (powierzchni powłoki), żeby nie wyszła
/// poza ekran przy kafelkach na dole listy.
pub fn app_menu_rect(anchor: Rect, rows: &[AppMenuRow], bounds: Rect, theme: &Theme) -> Rect {
    let pad = theme.spacing.sm;
    let h = 2.0 * pad + rows.iter().map(app_menu_row_h).sum::<f64>();
    let gap = 8.0;
    let min_x = bounds.x() + gap;
    let max_x = (bounds.right() - APP_MENU_W - gap).max(min_x);
    let mut x = anchor.right() + gap;
    if x > max_x {
        x = anchor.x() - APP_MENU_W - gap;
    }
    let x = x.clamp(min_x, max_x);
    let min_y = bounds.y() + gap;
    let max_y = (bounds.bottom() - h - gap).max(min_y);
    let y = anchor.y().clamp(min_y, max_y);
    Rect::from_xywh(x, y, APP_MENU_W, h)
}

/// Indeks klikniętej pozycji menu aplikacji (pomija separatory i wyłączone wpisy).
pub fn app_menu_item_at(rect: Rect, rows: &[AppMenuRow], p: Point) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    let mut y = rect.y() + 6.0;
    for (i, row) in rows.iter().enumerate() {
        let h = app_menu_row_h(row);
        let r = Rect::from_xywh(rect.x() + 6.0, y, rect.width() - 12.0, h);
        if r.contains(p) {
            return (row.enabled && row.action.is_some()).then_some(i);
        }
        y += h;
    }
    None
}

/// Rysuje menu kontekstowe aplikacji.
pub fn paint_app_menu(ctx: &mut PaintCtx, rect: Rect, rows: &[AppMenuRow], hovered: Option<usize>) {
    let t = ctx.theme;
    paint_popup_surface(ctx, rect, t.radius.medium);
    let mut y = rect.y() + 6.0;
    for (i, row) in rows.iter().enumerate() {
        let h = app_menu_row_h(row);
        let r = Rect::from_xywh(rect.x() + 6.0, y, rect.width() - 12.0, h);
        let Some(action) = row.action else {
            ctx.scene.fill_rect(
                Rect::from_xywh(r.x() + 8.0, r.center().y, r.width() - 16.0, 1.0),
                t.colors.border,
            );
            y += h;
            continue;
        };
        if hovered == Some(i) && row.enabled {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let color = if !row.enabled {
            t.colors.dim_text
        } else if row.danger {
            t.colors.error
        } else {
            t.colors.text
        };
        let icon = match action {
            AppMenuAction::Launch => IconName::Play,
            AppMenuAction::ToggleFavorite => IconName::Star,
            AppMenuAction::AddToDesktop => IconName::Plus,
            AppMenuAction::OpenAsAdmin => IconName::User,
            AppMenuAction::CopyCommand => IconName::Edit,
            AppMenuAction::Uninstall => IconName::Close,
        };
        let isz = 18.0;
        let icon_rect = Rect::from_xywh(r.x() + 8.0, r.center().y - isz / 2.0, isz, isz);
        panel_icon(ctx, icon, icon_rect, color);
        let text_x = icon_rect.right() + 10.0;
        let avail = (r.right() - 8.0 - text_x).max(0.0);
        let label = ellipsize(
            &row.label,
            avail,
            t.typography.body.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            text_x,
            r.center().y,
            &label,
            t.typography.body.size,
            weight::NORMAL,
            color,
        );
        y += h;
    }
}

/// Indeks okna (przycisku) pod punktem `p`.
pub fn task_at(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    tasks: &[Task],
    clock: Rect,
    p: Point,
) -> Option<usize> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    let groups = task_groups(tasks);
    let (rects, _) = task_group_layout(bar, theme, text, &groups, clock);
    rects
        .iter()
        .position(|r| p.x >= r.x() - 2.0 && p.x <= r.right() + 2.0)
        .and_then(|group| groups.get(group))
        .map(|group| group.primary)
}

/// Indeks **grupy** (stacku) pod punktem `p`.
pub fn task_group_at(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    tasks: &[Task],
    clock: Rect,
    p: Point,
) -> Option<usize> {
    if p.y < bar.y() || p.y > bar.bottom() {
        return None;
    }
    let groups = task_groups(tasks);
    let (rects, _) = task_group_layout(bar, theme, text, &groups, clock);
    rects
        .iter()
        .position(|r| p.x >= r.x() - 2.0 && p.x <= r.right() + 2.0)
}

/// Prostokąty grup (stacków) w poziomym pasku.
pub fn task_group_rects(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    tasks: &[Task],
    clock: Rect,
) -> Vec<Rect> {
    let groups = task_groups(tasks);
    task_group_layout(bar, theme, text, &groups, clock).0
}

/// Grupa pod punktem dla dowolnej krawędzi paska (pionowy pasek nie grupuje).
pub fn task_group_at_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    if position.is_vertical() {
        return None;
    }
    let clock = clock_rect(bar, theme, text, state);
    task_group_at(bar, theme, text, &state.tasks, clock, p)
}

/// Prostokąty grup dla dowolnej krawędzi paska.
pub fn task_group_rects_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    if position.is_vertical() {
        return Vec::new();
    }
    let clock = clock_rect(bar, theme, text, state);
    task_group_rects(bar, theme, text, &state.tasks, clock)
}

/// Wysokość wiersza listy okien w stacku.
pub const TASK_STACK_ROW_H: f64 = 30.0;

/// Prostokąt listy okien stacku (pod/nad przyciskiem, zależnie od krawędzi paska).
pub fn task_stack_rect_at(anchor: Rect, bar: Rect, position: PanelPosition, rows: usize) -> Rect {
    let h = rows as f64 * TASK_STACK_ROW_H + 12.0;
    place_popup(bar, position, anchor, 300.0, h, 6.0)
}

/// Wiersz listy okien pod punktem `p`.
pub fn task_stack_row_at(rect: Rect, rows: usize, p: Point) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    let inner = Rect::from_xywh(
        rect.x() + 6.0,
        rect.y() + 6.0,
        (rect.width() - 12.0).max(0.0),
        (rect.height() - 12.0).max(0.0),
    );
    if !inner.contains(p) {
        return None;
    }
    let row = ((p.y - inner.y()) / TASK_STACK_ROW_H).floor() as usize;
    (row < rows).then_some(row)
}

/// Rysuje listę okien stacku: każdy wiersz to jedno okno aplikacji.
pub fn paint_task_stack(
    ctx: &mut PaintCtx,
    rect: Rect,
    tasks: &[Task],
    members: &[usize],
    hover: Option<usize>,
) {
    let t = ctx.theme;
    let pad = 6.0;
    ctx.scene
        .fill_rounded_rect(rect, t.radius.medium, t.colors.card_bg);
    ctx.scene
        .stroke_rounded_rect(rect, t.radius.medium, 1.0, t.colors.border);
    let inner = Rect::from_xywh(
        rect.x() + pad,
        rect.y() + pad,
        (rect.width() - 2.0 * pad).max(0.0),
        (rect.height() - 2.0 * pad).max(0.0),
    );
    let cap = t.typography.body.size;
    for (row, index) in members.iter().enumerate() {
        let Some(task) = tasks.get(*index) else {
            continue;
        };
        let r = Rect::from_xywh(
            inner.x(),
            inner.y() + row as f64 * TASK_STACK_ROW_H,
            inner.width(),
            TASK_STACK_ROW_H,
        );
        if hover == Some(row) {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        if task.active {
            ctx.scene.fill_rounded_rect(
                Rect::from_xywh(r.x() + 1.0, r.y() + 5.0, 2.5, r.height() - 10.0),
                1.25,
                t.colors.accent,
            );
        }
        let icon = Rect::from_xywh(r.x() + 8.0, r.center().y - 10.0, 20.0, 20.0);
        paint_task_icon(
            ctx,
            task,
            icon,
            if task.active {
                t.colors.accent
            } else if task.minimized {
                t.colors.dim_text
            } else {
                t.colors.text
            },
        );
        let text_x = icon.right() + 8.0;
        let avail = (r.right() - 8.0 - text_x).max(0.0);
        let title = ellipsize(&task_label(task), avail, cap, weight::MEDIUM, ctx.text);
        ctx.label_left(
            text_x,
            r.center().y,
            &title,
            cap,
            weight::MEDIUM,
            if task.minimized {
                t.colors.dim_text
            } else {
                t.colors.text
            },
        );
    }
}

#[cfg(test)]
mod taskbar_tests {
    use super::*;

    #[test]
    fn long_task_label_is_ellipsized_to_button_width() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let cap = theme.typography.caption.size;
        let long = "Bardzo długa nazwa okna — dokument bez tytułu 2026";
        let out = ellipsize(long, 90.0, cap, libluna_core::style::weight::MEDIUM, &text);
        assert!(out.ends_with('…'), "brak wielokropka: {out:?}");
        assert!(out.chars().count() < long.chars().count());
        assert!(
            text.measure(&out, cap, libluna_core::style::weight::MEDIUM)
                .width
                <= 90.5,
            "nazwa nadal wystaje: {out:?}"
        );
    }

    #[test]
    fn many_tasks_switch_to_icons() {
        let theme = Theme::light();
        let text = TextEngine::system();
        // Pełna szerokość Full HD — 12 okien musi się zmieścić jako ikony.
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let tasks: Vec<Task> = (0..12)
            .map(|i| Task {
                title: format!("Bardzo długa nazwa okna numer {i}"),
                app_id: format!("app{i}"),
                active: false,
                minimized: false,
                maximized: false,
            })
            .collect();
        let clock = Rect::from_xywh(bar.center().x - 120.0, 6.0, 240.0, 28.0);
        let (rects, icon_only) = task_layout(bar, &theme, &text, &tasks, clock);
        assert!(icon_only, "przy 12 oknach taskbar powinien użyć ikon");
        assert_eq!(rects.len(), tasks.len());
        assert!((rects[0].width() - 32.0).abs() < 0.1);
        assert!(
            rects.last().unwrap().right() <= clock.x() - theme.spacing.lg + 0.01,
            "taskbar wszedł pod zegar"
        );
    }

    #[test]
    fn tasks_stop_before_clock_on_narrow_bar() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let clock = Rect::from_xywh(bar.center().x - 120.0, 6.0, 240.0, 28.0);
        let tasks: Vec<Task> = (0..20)
            .map(|i| Task {
                title: format!("Okno numer {i}"),
                app_id: format!("app{i}"),
                active: false,
                minimized: false,
                maximized: false,
            })
            .collect();
        let (rects, icon_only) = task_layout(bar, &theme, &text, &tasks, clock);
        assert!(icon_only);
        let visible: Vec<Rect> = rects.iter().copied().filter(|r| r.width() > 0.0).collect();
        assert!(
            !visible.is_empty(),
            "przy wąskim pasku powinny zostać ikony"
        );
        // Nadmiar okien nie może wejść pod zegar — nawet w trybie ikon.
        for r in &visible {
            assert!(r.right() <= clock.x() - theme.spacing.lg + 0.01);
        }
        assert!(visible.len() < tasks.len());
    }

    #[test]
    fn task_menu_hit_test_matches_rows() {
        let theme = Theme::light();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let anchor = Rect::from_xywh(50.0, 8.0, 100.0, 24.0);
        let menu = task_menu_rect(anchor, bar, 6, &theme);
        assert!(menu.x() >= bar.x());
        assert!(menu.right() <= bar.right());
        for i in 0..6 {
            let y = menu.y() + 6.0 + (i as f64 + 0.5) * TASK_MENU_ITEM_H;
            assert_eq!(
                task_menu_item_at(menu, 6, Point::new(menu.center().x, y)),
                Some(i)
            );
        }
        assert_eq!(
            task_menu_item_at(menu, 6, Point::new(menu.center().x, menu.bottom() + 20.0)),
            None
        );
    }

    #[test]
    fn task_icons_follow_app_id() {
        assert_eq!(
            task_icon(&Task {
                title: "patryks — Thunar".into(),
                app_id: "thunar".into(),
                active: false,
                minimized: false,
                maximized: false,
            }),
            IconName::Files
        );
        assert_eq!(
            task_icon(&Task {
                title: "Terminal".into(),
                app_id: "xfce4-terminal".into(),
                active: false,
                minimized: false,
                maximized: false,
            }),
            IconName::Terminal
        );
        assert_eq!(
            task_icon(&Task {
                title: "cokolwiek".into(),
                app_id: "nieznana".into(),
                active: false,
                minimized: false,
                maximized: false,
            }),
            IconName::App
        );
    }

    #[test]
    fn screenshot_pill_chips_do_not_overlap() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let labels = vec![
            "Active screen".to_owned(),
            "DP-1 (1920x1080)".to_owned(),
            "HDMI-A-1 (1600x900)".to_owned(),
            "All screens".to_owned(),
            "Region".to_owned(),
        ];
        let pill = screenshot_pill_rect_at(bar, PanelPosition::Top, &labels, &theme, &text);
        let chips = screenshot_chip_rects(pill, &labels, &theme, &text);
        assert_eq!(chips.len(), labels.len());
        for (i, a) in chips.iter().enumerate() {
            for b in chips.iter().skip(i + 1) {
                assert!(!a.intersects(b), "kafelki nie mogą na siebie nachodzić");
            }
        }
        assert!(
            chips[0].width() > chips[1].width(),
            "aktywny ekran jest głównym, większym kafelkiem"
        );
        for chip in &chips {
            assert!(chip.x() >= pill.x() && chip.right() <= pill.right());
            assert!(chip.y() >= pill.y() && chip.bottom() <= pill.bottom());
        }
        assert!(pill.y() >= bar.bottom(), "karta jest pod górnym panelem");
        assert_eq!(
            screenshot_chip_at(pill, &labels, &theme, &text, chips[0].center()),
            Some(0)
        );
        assert_eq!(
            screenshot_chip_at(pill, &labels, &theme, &text, chips[2].center()),
            Some(2)
        );
        assert_eq!(
            screenshot_chip_at(pill, &labels, &theme, &text, Point::new(0.0, 0.0)),
            None
        );
    }

    #[test]
    fn screenshot_card_last_odd_tile_spans_the_row() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let labels = vec![
            "Active screen".to_owned(),
            "DP-1 (1920x1080)".to_owned(),
            "All screens".to_owned(),
            "Region".to_owned(),
        ];
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let pill = screenshot_pill_rect_at(bar, PanelPosition::Top, &labels, &theme, &text);
        let chips = screenshot_chip_rects(pill, &labels, &theme, &text);
        assert_eq!(chips.len(), 4);
        assert!(chips[3].width() > chips[1].width());
        assert!(chips[3].bottom() <= pill.bottom());
    }

    #[test]
    fn screenshot_card_fits_the_record_tiles() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let labels = vec![
            "Active screen".to_owned(),
            "DP-1 (1920x1080)".to_owned(),
            "HDMI-A-1 (1600x900)".to_owned(),
            "All screens".to_owned(),
            "Region".to_owned(),
            "Record screen".to_owned(),
            "Record with audio".to_owned(),
            "Record region".to_owned(),
            "Record region with audio".to_owned(),
        ];
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let pill = screenshot_pill_rect_at(bar, PanelPosition::Top, &labels, &theme, &text);
        let chips = screenshot_chip_rects(pill, &labels, &theme, &text);
        assert_eq!(chips.len(), labels.len());
        for (i, a) in chips.iter().enumerate() {
            assert!(a.bottom() <= pill.bottom());
            for b in chips.iter().skip(i + 1) {
                assert!(!a.intersects(b), "kafelki nie mogą na siebie nachodzić");
            }
        }
    }

    #[test]
    fn same_app_windows_stack_with_badge_geometry() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let clock = Rect::from_xywh(bar.center().x - 120.0, 6.0, 240.0, 28.0);
        let tasks = vec![
            Task {
                title: "Firefox — A".into(),
                app_id: "firefox".into(),
                active: false,
                minimized: false,
                maximized: false,
            },
            Task {
                title: "Terminal".into(),
                app_id: "term".into(),
                active: false,
                minimized: false,
                maximized: false,
            },
            Task {
                title: "Firefox — B".into(),
                app_id: "firefox".into(),
                active: true,
                minimized: false,
                maximized: false,
            },
        ];
        let groups = task_groups(&tasks);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].indices, vec![0, 2]);
        assert_eq!(groups[0].len(), 2);
        // Reprezentantem stacku jest aktywne okno.
        assert_eq!(groups[0].primary, 2);

        let (rects, icon_only) = task_group_layout(bar, &theme, &text, &groups, clock);
        assert_eq!(rects.len(), 2);
        assert!(!icon_only);
        assert!(rects[0].right() < rects[1].x());

        // Oba okna Firefoksa dzielą prostokąt grupy.
        let per_task = task_rects(bar, &theme, &text, &tasks, clock);
        assert_eq!(per_task[0], rects[0]);
        assert_eq!(per_task[2], rects[0]);
        assert_eq!(per_task[1], rects[1]);

        // Klik w stack trafia w reprezentanta, a grupa ma indeks 0.
        assert_eq!(
            task_at(bar, &theme, &text, &tasks, clock, rects[0].center()),
            Some(2)
        );
        assert_eq!(
            task_group_at(bar, &theme, &text, &tasks, clock, rects[0].center()),
            Some(0)
        );
    }

    #[test]
    fn stack_rows_hit_test() {
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let anchor = Rect::from_xywh(100.0, 4.0, 120.0, 26.0);
        let rect = task_stack_rect_at(anchor, bar, PanelPosition::Top, 3);
        for row in 0..3 {
            let y = rect.y() + 6.0 + (row as f64 + 0.5) * TASK_STACK_ROW_H;
            assert_eq!(
                task_stack_row_at(rect, 3, Point::new(rect.center().x, y)),
                Some(row)
            );
        }
        assert_eq!(
            task_stack_row_at(rect, 3, Point::new(rect.center().x, rect.bottom() + 20.0)),
            None
        );
    }

    #[test]
    fn task_buttons_layout_and_hit_test() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let tasks = vec![
            Task {
                title: "Pliki".into(),
                app_id: "files".into(),
                active: true,
                minimized: false,
                maximized: false,
            },
            Task {
                title: "Terminal".into(),
                app_id: "term".into(),
                active: false,
                minimized: false,
                maximized: false,
            },
        ];
        let clock = Rect::from_xywh(bar.center().x - 120.0, 6.0, 240.0, 28.0);
        let rects = task_rects(bar, &theme, &text, &tasks, clock);
        assert_eq!(rects.len(), 2);
        assert!(rects[1].x() > rects[0].right());
        assert!(rects[1].right() <= clock.x() - theme.spacing.lg + 0.01);
        assert_eq!(
            task_at(bar, &theme, &text, &tasks, clock, rects[1].center()),
            Some(1)
        );
        assert_eq!(
            task_at(bar, &theme, &text, &tasks, clock, Point::new(2.0, 2.0)),
            None
        );
    }
}

/// Krótka etykieta okna (tytuł, a gdy pusty — czytelna nazwa aplikacji),
/// przycięta do ~28 znaków.
fn task_label(task: &Task) -> String {
    let s = if !task.title.is_empty() {
        task.title.clone()
    } else {
        // `app_id` bywa identyfikatorem (`eu.luna.Settings`) — pokazujemy nazwę
        // wpisu `.desktop` („Ustawienia”), a dopiero gdy go nie ma, samo `app_id`.
        crate::apps::name_for_app_id(&task.app_id).unwrap_or_else(|| task.app_id.clone())
    };
    let max = 28;
    if s.chars().count() > max {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    } else {
        s
    }
}

/// Skraca tekst tak, żeby **w pikselach** zmieścił się w `max_w` (z „…” na końcu).
///
/// Wcześniej nazwa była ucinana po liczbie znaków, ale przy szerokich literach
/// (albo wąskiej pigułce) i tak wystawała poza przycisk taskbara.
pub(crate) fn ellipsize(
    text: &str,
    max_w: f64,
    size: f64,
    weight: u16,
    engine: &dyn TextLayout,
) -> String {
    if max_w <= 0.0 || engine.measure(text, size, weight).width <= max_w {
        return text.to_owned();
    }
    let dots = "…";
    let dots_w = engine.measure(dots, size, weight).width;
    let mut out = String::new();
    for ch in text.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        if engine.measure(&probe, size, weight).width + dots_w > max_w {
            break;
        }
        out = probe;
    }
    out.push('…');
    out
}

/// Skraca tekst od **lewej**, żeby koniec (tam, gdzie jest kursor) był widoczny.
///
/// Używane w polu wyszukiwania: przy długiej frazie widać jej końcówkę z „…”
/// na początku, a nie początek ucięty pod przyciskiem „×”.
fn ellipsize_left(
    text: &str,
    max_w: f64,
    size: f64,
    weight: u16,
    engine: &dyn TextLayout,
) -> String {
    if max_w <= 0.0 || engine.measure(text, size, weight).width <= max_w {
        return text.to_owned();
    }
    let dots = "…";
    let dots_w = engine.measure(dots, size, weight).width;
    let mut tail = String::new();
    for ch in text.chars().rev() {
        let mut probe = ch.to_string();
        probe.push_str(&tail);
        if engine.measure(&probe, size, weight).width + dots_w > max_w {
            break;
        }
        tail = probe;
    }
    format!("{dots}{tail}")
}

/// Wspólne rysowanie ikony aplikacji (taskbar, dock, launcher): najpierw
/// oryginalna ikona `.desktop` z aktywnego zestawu (poza trybem monochromatycznym),
/// a potem spójna wektorowa ikona Luny.
pub(super) fn paint_app_icon(
    ctx: &mut PaintCtx,
    theme_icon: Option<&str>,
    fallback: IconName,
    rect: Rect,
    color: Color,
    icon_theme: IconTheme,
) {
    if !icon_theme.is_monochrome() && paint_named_icon(ctx, theme_icon, rect) {
        return;
    }
    paint_icon_themed(ctx, fallback, rect, color, icon_theme);
}

/// Rozwiązuje nazwę ikony z pliku `.desktop` dla `app_id` okna (taskbar i dock).
pub(super) fn task_theme_icon(app_id: &str) -> Option<String> {
    crate::apps::icon_name_for_app_id(app_id)
        .or_else(|| (!app_id.trim().is_empty()).then(|| app_id.to_owned()))
}

/// Ikona okna w taskbarze: najpierw oryginalna ikona aplikacji, potem wektorowa.
///
/// `app_id` z kompozytora nie zawsze jest nazwą ikony, dlatego próbujemy
/// dopasować wpis `.desktop` (`Icon=gparted`, `Icon=net.lutris.Lutris`…).
fn paint_task_icon(ctx: &mut PaintCtx, task: &Task, rect: Rect, color: Color) {
    let theme_icon = task_theme_icon(&task.app_id);
    paint_app_icon(
        ctx,
        theme_icon.as_deref(),
        task_icon(task),
        rect,
        color,
        libluna_core::icons::active_icon_theme(),
    );
}

/// Rysuje przycisk okna w taskbarze — **płasko**: bez wypełnienia i obwódki,
/// aktywne okno ma tylko akcentową kreskę pod spodem, a tło pojawia się przy hoverze.
fn paint_task_button(
    ctx: &mut PaintCtx,
    rect: Rect,
    task: &Task,
    group: &TaskGroup,
    icon_only: bool,
    hovered: bool,
) {
    let t = *ctx.theme;
    let cap = t.typography.caption.size;
    let fg = if group.active {
        t.colors.accent
    } else {
        t.colors.text
    };
    if group.active {
        ctx.scene
            .fill_rounded_rect(rect, t.radius.small, t.colors.accent.scale_alpha(0.10));
    }
    if hovered {
        ctx.scene
            .fill_rounded_rect(rect, t.radius.small, libluna_widgets::hover_fill(&t));
    }
    if group.active {
        let underline = Rect::from_xywh(
            rect.x() + t.spacing.sm,
            rect.bottom() - 3.0,
            (rect.width() - 2.0 * t.spacing.sm).max(0.0),
            2.0,
        );
        ctx.scene.fill_rounded_rect(underline, 1.0, t.colors.accent);
    }
    let isz = 20.0;

    // Plakietka z liczbą okien w stacku.
    let badge = (group.len() > 1).then(|| {
        if icon_only {
            Rect::from_xywh(rect.right() - 15.0, rect.y() + 2.0, 14.0, 13.0)
        } else {
            Rect::from_xywh(
                rect.right() - t.spacing.sm - TASK_BADGE_W,
                rect.center().y - 8.0,
                TASK_BADGE_W,
                16.0,
            )
        }
    });

    if icon_only {
        let shift = if badge.is_some() { 3.0 } else { 0.0 };
        let icon_rect = Rect::from_xywh(
            rect.center().x - isz / 2.0 - shift,
            rect.center().y - isz / 2.0,
            isz,
            isz,
        );
        paint_task_icon(ctx, task, icon_rect, fg);
    } else {
        let icon_rect = Rect::from_xywh(
            rect.x() + t.spacing.sm,
            rect.center().y - isz / 2.0,
            isz,
            isz,
        );
        paint_task_icon(ctx, task, icon_rect, fg);
        let text_x = icon_rect.right() + t.spacing.sm;
        let text_right = badge
            .map(|b| b.x() - 4.0)
            .unwrap_or(rect.right() - t.spacing.sm);
        let avail = (text_right - text_x).max(0.0);
        let label = ellipsize(&group.label, avail, cap, weight::MEDIUM, ctx.text);
        ctx.label_left(text_x, rect.center().y, &label, cap, weight::MEDIUM, fg);
    }

    if let Some(badge) = badge {
        ctx.scene.fill_rounded_rect(
            badge,
            badge.height() / 2.0,
            if group.active {
                t.colors.accent
            } else {
                t.colors.shade
            },
        );
        ctx.label_center(
            badge.center().x,
            badge.center().y,
            &group.len().to_string(),
            (cap - 1.0).max(8.0),
            weight::BOLD,
            if group.active {
                t.colors.accent_fg
            } else {
                t.colors.text
            },
        );
    }
}

/// Tło paska: w motywach szkła półprzezroczyste, w klasycznych — kolor ciała okna.
fn panel_bar_bg(t: &Theme) -> Color {
    let glass = glass::enabled(t);
    let base = t.panel.color.unwrap_or_else(|| {
        if glass {
            frosted_bg(t, t.colors.window_bg)
        } else {
            t.colors.window_bg
        }
    });
    match t.panel.opacity {
        Some(opacity) => base.with_alpha(base.a * opacity.clamp(0.0, 1.0)),
        None => base,
    }
}

/// Miękka poświata (składana z koncentrycznych półprzezroczystych kół — bez rozmycia).
fn paint_soft_glow(ctx: &mut PaintCtx, center: Point, radius: f64, color: Color, strength: f32) {
    // Wspólna, cache'owana poświata z libLuna (jeden obraz zamiast 12 kół na klatkę).
    libluna_widgets::paint_soft_glow(ctx, center, radius, color, strength);
}

/// Powierzchnia popupu/menu w stylu szkła (cień + mrożone tło + jasna krawędź).
fn paint_popup_surface(ctx: &mut PaintCtx, rect: Rect, radius: f64) {
    let t = *ctx.theme;
    if glass::enabled(&t) {
        paint_panel_shadow(ctx, rect, radius);
        ctx.scene
            .fill_rounded_rect(rect, radius, frosted_bg(&t, t.colors.card_bg));
        ctx.scene
            .stroke_rounded_rect(rect, radius, 1.0, t.colors.border);
        paint_panel_edge(ctx, rect, radius);
    } else {
        ctx.scene.fill_rounded_rect(rect, radius, t.colors.card_bg);
        ctx.scene
            .stroke_rounded_rect(rect, radius, 1.0, t.colors.border);
    }
}

/// Miękka karta wewnątrz panelu (sekcje Quick Panelu, media, akcje sesji).
fn paint_inner_surface(ctx: &mut PaintCtx, rect: Rect, radius: f64) {
    let t = *ctx.theme;
    let fill = if glass::enabled(&t) {
        frosted_bg(&t, t.colors.view_bg)
    } else {
        t.colors.view_bg
    };
    ctx.scene.fill_rounded_rect(rect, radius, fill);
    ctx.scene
        .stroke_rounded_rect(rect, radius, 1.0, t.colors.border.scale_alpha(0.65));
}

/// Rysuje panel górny w zadanym prostokącie.
pub fn paint_panel(panel: &PanelState, hover: &Hover, ctx: &mut PaintCtx, rect: Rect) {
    paint_panel_styled(panel, hover, ctx, rect, PanelLook::Luna);
}

/// Rysuje panel w wybranym wyglądzie (Luna = płaski, Floating = pływająca karta).
pub fn paint_panel_styled(
    panel: &PanelState,
    hover: &Hover,
    ctx: &mut PaintCtx,
    rect: Rect,
    look: PanelLook,
) {
    let t = ctx.theme;
    let glass = glass::enabled(t);
    // Styl z pliku `.theme` może nadpisać wygląd wybrany w Ustawieniach.
    let rounded = t
        .panel
        .round
        .unwrap_or(matches!(look, PanelLook::Floating) || glass);
    let bar_bg = panel_bar_bg(t);
    if rounded {
        if glass {
            paint_panel_shadow(ctx, rect, t.radius.medium);
        } else {
            ctx.scene.fill_rounded_rect(
                Rect::from_xywh(rect.x() + 2.0, rect.y() + 4.0, rect.width(), rect.height()),
                t.radius.medium,
                Color::rgba(0.0, 0.0, 0.0, 0.18),
            );
        }
        ctx.scene.fill_rounded_rect(rect, t.radius.medium, bar_bg);
        ctx.scene
            .stroke_rounded_rect(rect, t.radius.medium, 1.0, t.colors.border);
        if glass {
            paint_panel_edge(ctx, rect, t.radius.medium);
        }
    } else {
        if t.panel.float == Some(true) {
            ctx.scene.fill_rounded_rect(
                Rect::from_xywh(rect.x() + 2.0, rect.y() + 4.0, rect.width(), rect.height()),
                t.radius.small,
                Color::rgba(0.0, 0.0, 0.0, 0.18),
            );
        }
        ctx.scene.fill_rect(rect, bar_bg);
        // Zunifikowany pasek: tylko delikatna linia odcinająca od dołu.
        ctx.scene.fill_rect(
            Rect::from_xywh(rect.x(), rect.bottom() - 1.0, rect.width(), 1.0),
            t.colors.border.scale_alpha(if glass { 0.75 } else { 1.0 }),
        );
        if glass {
            ctx.scene.fill_rect(
                Rect::from_xywh(rect.x(), rect.y(), rect.width(), 1.0),
                Color::WHITE.with_alpha(0.10 * t.glass.clamp(0.0, 1.0)),
            );
        }
    }
    paint_panel_items(panel, hover, ctx, rect);
}

/// Okrągłe zdjęcie profilowe (skalowane „cover”, przycięte do koła).
fn paint_avatar_image(ctx: &mut PaintCtx, rect: Rect, image: &Arc<ImageData>) {
    let radius = rect.width().min(rect.height()) / 2.0;
    ctx.scene
        .fill_circle(rect.center(), radius, ctx.theme.colors.shade);
    ctx.scene.push_clip_rounded(rect, radius);
    let iw = image.width.max(1) as f64;
    let ih = image.height.max(1) as f64;
    let scale = (rect.width() / iw).max(rect.height() / ih);
    let (w, h) = (iw * scale, ih * scale);
    let dest = Rect::from_xywh(rect.center().x - w / 2.0, rect.center().y - h / 2.0, w, h);
    ctx.scene.image(dest, image.clone());
    ctx.scene.pop_clip();
}

fn paint_panel_items(panel: &PanelState, hover: &Hover, ctx: &mut PaintCtx, rect: Rect) {
    let t = ctx.theme;
    let cy = rect.center().y;
    let body = t.typography.body.size;

    // ── Lewa grupa: sam burger (ikona Menu) + separator + tytuł okna ──
    // Płaski przycisk jak IconButton w libLuna — tło tylko przy hover.
    let burger = burger_rect(rect, t);
    if hover.is_hovered(burger) {
        ctx.scene
            .fill_rounded_rect(burger, t.radius.small, libluna_widgets::hover_fill(t));
    }
    let isz = burger.width() * 0.64;
    panel_icon(
        ctx,
        IconName::Menu,
        Rect::from_xywh(
            burger.center().x - isz / 2.0,
            burger.center().y - isz / 2.0,
            isz,
            isz,
        ),
        t.colors.text,
    );
    let mut x = burger.right() + t.spacing.md;
    ctx.scene
        .fill_rect(Rect::from_xywh(x, cy - 8.0, 1.0, 16.0), t.colors.border);
    x += t.spacing.md;
    // ── Środek: zegar + data ──
    // Liczymy go **przed** taskbarem: przyciski okien muszą się zatrzymać przed datą.
    let clock_r = clock_rect(rect, t, ctx.text, panel);
    // Global Menu zastępuje taskbar po lewej stronie paska (tryb Rozdzielony / global_menu).
    if let Some(menu) = &panel.global_menu {
        paint_global_menu_bar(ctx, rect, panel, menu, panel.global_menu_open, hover);
    } else if panel.tasks.is_empty() {
        // Taskbar: przyciski okien; przy braku okien — tytuł (podglądy headless).
        let max = (clock_r.x() - t.spacing.md - x).max(0.0);
        let title = ellipsize(&panel.title, max, body, weight::NORMAL, ctx.text);
        ctx.label_left(x, cy, &title, body, weight::NORMAL, t.colors.dim_text);
    } else {
        let groups = task_groups(&panel.tasks);
        let (rects, icon_only) = task_group_layout(rect, t, ctx.text, &groups, clock_r);
        for (r, group) in rects.iter().zip(groups.iter()) {
            paint_task_button(
                ctx,
                *r,
                &panel.tasks[group.primary],
                group,
                icon_only,
                hover.is_hovered(*r),
            );
        }
    }

    // ── Środek: zegar + data ──
    let clock_bg = if hover.is_hovered(clock_r) {
        libluna_widgets::hover_fill(t)
    } else {
        t.colors
            .shade
            .scale_alpha(if glass::enabled(t) { 0.75 } else { 0.5 })
    };
    ctx.scene
        .fill_rounded_rect(clock_r, clock_r.height() / 2.0, clock_bg);
    let clock = format!("{}   ·   {}", panel.clock, panel.date);
    ctx.label_center(
        rect.center().x,
        cy,
        &clock,
        body,
        weight::MEDIUM,
        t.colors.text,
    );
    // Kropka „są nowe powiadomienia” jest teraz przy dzwonku (wskaźnik powiadomień).

    if panel.security.any() {
        let chip_hover = security_chip_rect(rect, clock_r, t, ctx.text, panel)
            .is_some_and(|r| hover.position().is_some_and(|p| r.contains(p)));
        paint_security_indicators(ctx, rect, clock_r, panel, chip_hover);
    }

    // ── Prawa grupa: tray, kropki przestrzeni i cztery wskaźniki ──
    // Każdy wskaźnik otwiera własny panel; awatar — główny Quick Panel.

    // Ikony tray’a (SNI) — na lewo od kropek i wskaźników.
    let tray = tray_layout(rect, t, ctx.text, panel);
    for (r, i) in &tray.icons {
        if let Some(item) = panel.tray.get(*i) {
            let label = panel.tray_labels.then(|| item.label());
            paint_tray_item(ctx, item, *r, hover.is_hovered_within(*r, 3.0), label);
        }
    }
    if let Some(r) = tray.overflow {
        ctx.scene.fill_rounded_rect(
            r,
            t.radius.small,
            if hover.is_hovered_within(r, 3.0) {
                libluna_widgets::hover_fill(t)
            } else {
                t.colors.shade
            },
        );
        panel_icon(ctx, IconName::ChevronRight, r, t.colors.text);
    }

    // Kropki przestrzeni roboczych (spójne z `workspace_rects`).
    for (i, dot) in workspace_rects(rect, t, ctx.text, panel).iter().enumerate() {
        let active = i == panel.current_ws;
        let hovered = hover.is_hovered_within(*dot, 4.0);
        // Poświata akcentu: aktywna przestrzeń i ta pod kursorem są wyraźnie widoczne.
        if active || hovered {
            let center = Point::new(dot.center().x, dot.center().y);
            let radius = if active { 13.0 } else { 11.0 };
            for step in 0..3 {
                let r = radius * (1.0 - step as f64 * 0.22);
                let alpha = (if active { 0.16 } else { 0.12 }) * (1.0 - step as f32 * 0.28);
                ctx.scene
                    .fill_circle(center, r, t.colors.accent.with_alpha(alpha));
            }
        }
        if hovered {
            let bubble =
                Rect::from_xywh(dot.x() - 4.0, dot.center().y - 7.0, dot.width() + 8.0, 14.0);
            ctx.scene
                .fill_rounded_rect(bubble, 7.0, libluna_widgets::hover_fill(t));
        }
        if active {
            // Aktywna przestrzeń: dłuższa pigułka zamiast kropki.
            let pill = Rect::from_xywh(dot.center().x - 7.0, dot.y(), 14.0, dot.height());
            ctx.scene
                .fill_rounded_rect(pill, pill.height() / 2.0, t.colors.accent);
        } else {
            ctx.scene
                .fill_rounded_rect(*dot, dot.height() / 2.0, t.colors.dim_text);
        }
    }

    // Wskaźniki: aktywny ma pełny akcent (czytelny jak zaznaczenie w Ustawieniach).
    for (kind, r) in IndicatorKind::ALL.iter().zip(indicator_rects(rect, t)) {
        let active = panel.active_indicator == Some(*kind);
        let hovered = hover.is_hovered_within(r, 2.0);
        if active {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, t.colors.accent);
        } else if hovered {
            ctx.scene
                .fill_rounded_rect(r, t.radius.small, libluna_widgets::hover_fill(t));
        }
        let fg = if active {
            t.colors.accent_fg
        } else {
            t.colors.text
        };
        if let Some(icon) = kind.icon() {
            let isz = 16.0;
            panel_icon(
                ctx,
                icon,
                Rect::from_xywh(r.center().x - isz / 2.0, r.center().y - isz / 2.0, isz, isz),
                fg,
            );
        } else {
            // Awatar użytkownika: zdjęcie albo okrąg z inicjałem; aktywny — akcent.
            let avatar = Rect::from_xywh(r.center().x - 10.0, r.center().y - 9.0, 18.0, 18.0);
            if let Some(image) = &panel.avatar {
                paint_avatar_image(ctx, avatar, image);
                if active {
                    ctx.scene
                        .stroke_rounded_rect(avatar, 9.0, 1.5, t.colors.accent);
                }
            } else {
                ctx.scene.fill_rounded_rect(
                    avatar,
                    9.0,
                    if active {
                        t.colors.accent
                    } else {
                        t.colors.shade
                    },
                );
                let initial = panel
                    .user
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_else(|| "?".to_owned());
                ctx.label_center(
                    avatar.center().x,
                    avatar.center().y,
                    &initial,
                    t.typography.caption.size,
                    weight::BOLD,
                    if active {
                        t.colors.accent_fg
                    } else {
                        t.colors.text
                    },
                );
            }
        }
        if *kind == IndicatorKind::Notifications && panel.unseen > 0 {
            let dot = Rect::from_xywh(r.right() - 9.0, r.y() + 3.0, 6.0, 6.0);
            ctx.scene.fill_rounded_rect(dot, 3.0, t.colors.accent);
        }
    }
}

/// Wskaźniki prywatności na pasku: mikrofon, kamera, alert sieciowy.
///
/// Rysujemy je między zegarem a prawą grupą przełączników. Jeśli miejsca jest
/// za mało (wąski ekran), pomijamy je — ważniejszy jest taskbar i przełączniki.
/// Bok ikony w chipie wskaźników.
const SECURITY_ICON: f64 = 15.0;
/// Ile ikon mieści chip (mikrofon, kamera, sieć).
fn security_icon_count(indicators: &SecurityIndicators) -> usize {
    usize::from(indicators.microphone)
        + usize::from(indicators.camera)
        + usize::from(indicators.network)
}

/// Prostokąt chipa wskaźników bezpieczeństwa (`None` = brak wskaźników lub brak miejsca).
pub fn security_chip_rect(
    bar: Rect,
    clock_r: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Option<Rect> {
    let count = security_icon_count(&state.security);
    if count == 0 {
        return None;
    }
    let gap = 6.0;
    let pad = 6.0;
    let width = 2.0 * pad + count as f64 * SECURITY_ICON + (count.saturating_sub(1) as f64) * gap;
    let right_limit = workspace_rects(bar, theme, text, state)
        .first()
        .map(|r| r.x())
        .unwrap_or_else(|| indicator_rects(bar, theme)[0].x());
    let x = clock_r.right() + theme.spacing.lg;
    (x + width <= right_limit - 8.0).then(|| Rect::from_xywh(x, bar.center().y - 13.0, width, 26.0))
}

fn paint_security_indicators(
    ctx: &mut PaintCtx,
    bar: Rect,
    clock_r: Rect,
    panel: &PanelState,
    hovered: bool,
) {
    let t = *ctx.theme;
    let mut icons: Vec<(IconName, Color)> = Vec::new();
    if panel.security.microphone {
        icons.push((IconName::Microphone, t.colors.error));
    }
    if panel.security.camera {
        icons.push((IconName::Camera, t.colors.error));
    }
    if panel.security.network {
        icons.push((IconName::Globe, t.colors.accent));
    }
    if icons.is_empty() {
        return;
    }
    let Some(chip) = security_chip_rect(bar, clock_r, &t, ctx.text, panel) else {
        return;
    };
    ctx.scene.fill_rounded_rect(
        chip,
        t.radius.small,
        if hovered {
            libluna_widgets::hover_fill(&t)
        } else {
            t.colors.shade
        },
    );
    ctx.scene
        .stroke_rounded_rect(chip, t.radius.small, 1.0, t.colors.border);
    let mut ix = chip.x() + 6.0;
    for (icon, color) in icons {
        panel_icon(
            ctx,
            icon,
            Rect::from_xywh(
                ix,
                chip.center().y - SECURITY_ICON / 2.0,
                SECURITY_ICON,
                SECURITY_ICON,
            ),
            color,
        );
        ix += SECURITY_ICON + 6.0;
    }
}

/// Modal „Luna Security” — prośba o zgodę na mikrofon/kamerę/sieć.
pub fn paint_security_dialog(
    ctx: &mut PaintCtx,
    layout: SecurityDialogLayout,
    icon: IconName,
    app: &str,
    capability: &str,
    message: &str,
    remote: Option<&str>,
    hover: Option<SecurityChoice>,
    i18n: &LunaI18n,
) {
    let t = *ctx.theme;
    let card = layout.card;
    ctx.scene
        .fill_rounded_rect(card, t.radius.large, t.colors.card_bg);
    ctx.scene
        .stroke_rounded_rect(card, t.radius.large, 1.0, t.colors.border);
    // Akcentowy pasek na górze karty — sygnał „to wymaga decyzji”.
    ctx.scene.fill_rounded_rect(
        Rect::from_xywh(
            card.x() + t.radius.large,
            card.y(),
            card.width() - 2.0 * t.radius.large,
            3.0,
        ),
        1.5,
        t.colors.accent,
    );

    let pad = t.spacing.lg;
    let icon_sz = 34.0;
    let icon_rect = Rect::from_xywh(card.x() + pad, card.y() + pad, icon_sz, icon_sz);
    ctx.scene
        .fill_rounded_rect(icon_rect, icon_sz / 2.0, t.colors.accent.scale_alpha(0.14));
    panel_icon(
        ctx,
        icon,
        Rect::from_xywh(
            icon_rect.center().x - 9.0,
            icon_rect.center().y - 9.0,
            18.0,
            18.0,
        ),
        t.colors.accent,
    );
    let text_x = icon_rect.right() + t.spacing.md;
    let cap = ellipsize(
        capability,
        card.right() - pad - text_x,
        t.typography.caption.size,
        weight::MEDIUM,
        ctx.text,
    );
    let security_title = i18n.tr("Luna Security").to_owned();
    ctx.label_left(
        text_x,
        card.y() + pad + 6.0,
        &security_title,
        t.typography.heading.size,
        weight::BOLD,
        t.colors.text,
    );
    ctx.label_left(
        text_x,
        card.y() + pad + 24.0,
        &cap,
        t.typography.caption.size,
        weight::MEDIUM,
        t.colors.dim_text,
    );

    let body_top = icon_rect.bottom() + t.spacing.md;
    let app = ellipsize(
        app,
        card.width() - 2.0 * pad,
        t.typography.body.size,
        weight::BOLD,
        ctx.text,
    );
    ctx.label_left(
        card.x() + pad,
        body_top,
        &app,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
    );
    let message = ellipsize(
        message,
        card.width() - 2.0 * pad,
        t.typography.body.size,
        weight::NORMAL,
        ctx.text,
    );
    ctx.label_left(
        card.x() + pad,
        body_top + 22.0,
        &message,
        t.typography.body.size,
        weight::NORMAL,
        t.colors.text,
    );
    if let Some(remote) = remote {
        let line = format!("{}: {remote}", i18n.tr("Remote server"));
        let line = ellipsize(
            &line,
            card.width() - 2.0 * pad,
            t.typography.caption.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            card.x() + pad,
            body_top + 46.0,
            &line,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
    }
    let remembered = i18n.tr("The decision will be remembered").to_owned();
    ctx.label_left(
        card.x() + pad,
        layout.deny.y() - 10.0,
        &remembered,
        t.typography.caption.size,
        weight::NORMAL,
        t.colors.dim_text,
    );
    let deny_label = i18n.tr("Deny").to_owned();
    paint_security_button(
        ctx,
        layout.deny,
        &deny_label,
        false,
        hover == Some(SecurityChoice::Deny),
    );
    let allow_label = i18n.tr("Allow").to_owned();
    paint_security_button(
        ctx,
        layout.allow,
        &allow_label,
        true,
        hover == Some(SecurityChoice::Allow),
    );
}

/// Rysuje okno szczegółów: lista aplikacji korzystających z mikrofonu, kamery
/// albo wysyłających dane na zewnątrz.
pub fn paint_security_details(
    ctx: &mut PaintCtx,
    layout: &SecurityDetailsLayout,
    rows: &[SecurityDetailRow<'_>],
    empty: &str,
    close_label: &str,
    hover_close: bool,
    i18n: &LunaI18n,
) {
    let t = *ctx.theme;
    let card = layout.card;
    ctx.scene
        .fill_rounded_rect(card, t.radius.large, t.colors.card_bg);
    ctx.scene
        .stroke_rounded_rect(card, t.radius.large, 1.0, t.colors.border);

    let pad = t.spacing.lg;
    let security_title = i18n.tr("Luna Security").to_owned();
    ctx.label_left(
        card.x() + pad,
        card.y() + pad + 4.0,
        &security_title,
        t.typography.heading.size,
        weight::BOLD,
        t.colors.text,
    );

    if rows.is_empty() {
        if let Some(row) = layout.rows.first() {
            ctx.label_center(
                card.center().x,
                row.center().y,
                empty,
                t.typography.body.size,
                weight::NORMAL,
                t.colors.dim_text,
            );
        }
    } else {
        for (rect, row) in layout.rows.iter().zip(rows.iter()) {
            let icon_sz = 26.0;
            let icon_rect =
                Rect::from_xywh(rect.x(), rect.center().y - icon_sz / 2.0, icon_sz, icon_sz);
            ctx.scene
                .fill_rounded_rect(icon_rect, icon_sz / 2.0, row.color.scale_alpha(0.14));
            panel_icon(
                ctx,
                row.icon,
                Rect::from_xywh(
                    icon_rect.center().x - 8.0,
                    icon_rect.center().y - 8.0,
                    16.0,
                    16.0,
                ),
                row.color,
            );

            let text_x = icon_rect.right() + t.spacing.md;
            let status_w = 120.0;
            let avail = (rect.right() - status_w - text_x).max(40.0);
            let app = ellipsize(
                row.app,
                avail,
                t.typography.body.size,
                weight::BOLD,
                ctx.text,
            );
            ctx.label_left(
                text_x,
                rect.center().y - 9.0,
                &app,
                t.typography.body.size,
                weight::BOLD,
                t.colors.text,
            );
            let detail = match row.remote {
                Some(remote) => format!("{}: {remote}", row.capability),
                None => row.capability.to_owned(),
            };
            let detail = ellipsize(
                &detail,
                avail,
                t.typography.caption.size,
                weight::NORMAL,
                ctx.text,
            );
            ctx.label_left(
                text_x,
                rect.center().y + 6.0,
                &detail,
                t.typography.caption.size,
                weight::NORMAL,
                t.colors.dim_text,
            );
            ctx.label_right(
                rect.right(),
                rect.center().y,
                row.status,
                t.typography.caption.size,
                weight::MEDIUM,
                row.color,
            );
        }
    }

    paint_security_button(ctx, layout.close, close_label, true, hover_close);
}

fn paint_security_button(
    ctx: &mut PaintCtx,
    rect: Rect,
    label: &str,
    primary: bool,
    hovered: bool,
) {
    let t = *ctx.theme;
    if primary {
        ctx.scene.fill_rounded_rect(
            rect,
            t.radius.small,
            if hovered {
                t.colors.accent.scale_alpha(0.86)
            } else {
                t.colors.accent
            },
        );
    } else {
        ctx.scene
            .fill_rounded_rect(rect, t.radius.small, t.colors.card_bg);
        ctx.scene.stroke_rounded_rect(
            rect,
            t.radius.small,
            1.0,
            if hovered {
                t.colors.accent
            } else {
                t.colors.border
            },
        );
    }
    ctx.label_center(
        rect.center().x,
        rect.center().y,
        label,
        t.typography.body.size,
        weight::MEDIUM,
        if primary {
            t.colors.accent_fg
        } else {
            t.colors.text
        },
    );
}

/// Kolory tła i ikony dla wybranego stylu ikon.
fn icon_colors(theme: &Theme, icon_theme: IconTheme) -> (Color, Color) {
    if icon_theme.is_monochrome() {
        (theme.colors.shade, theme.colors.text)
    } else {
        (theme.colors.accent.scale_alpha(0.16), theme.colors.accent)
    }
}

/// Pełny podgląd pulpitu: tapeta, panel górny i launcher.
pub fn paint_desktop(
    panel: &PanelState,
    apps: &[App],
    launcher: &Launcher,
    ctx: &mut PaintCtx,
    size: Size,
) {
    let accent = ctx.theme.colors.accent;

    ctx.scene
        .fill_rect(Rect::from_size(size), ctx.theme.colors.window_bg);
    let blob = Point::new(size.width * 0.78, size.height * 0.74);
    ctx.scene.fill_rounded_rect(
        Rect::from_xywh(blob.x - 220.0, blob.y - 220.0, 440.0, 440.0),
        220.0,
        accent.scale_alpha(0.10),
    );

    paint_panel(
        panel,
        &Hover::new(),
        ctx,
        Rect::from_xywh(0.0, 0.0, size.width, THICKNESS),
    );

    let lw = LAUNCHER_W;
    let lh = LAUNCHER_H;
    let lrect = Rect::from_xywh(
        (size.width - lw) / 2.0,
        (size.height - lh) / 2.0 + 16.0,
        lw,
        lh,
    );
    paint_launcher(
        apps,
        launcher,
        &Hover::new(),
        IconTheme::default(),
        ctx,
        lrect,
    );
}

/// Wyciszony kolor akcentu (pomocniczo dla tapet/podświetleń).
pub fn accent_soft(theme: &Theme) -> Color {
    theme.colors.accent.scale_alpha(0.12)
}

#[cfg(test)]
mod app_menu_tests {
    use super::*;

    fn rows() -> Vec<AppMenuRow> {
        vec![
            AppMenuRow {
                label: "Open".into(),
                action: Some(AppMenuAction::Launch),
                enabled: true,
                danger: false,
            },
            AppMenuRow {
                label: "Add to favorites".into(),
                action: Some(AppMenuAction::ToggleFavorite),
                enabled: true,
                danger: false,
            },
            AppMenuRow::separator(),
            AppMenuRow {
                label: "Uninstall".into(),
                action: Some(AppMenuAction::Uninstall),
                enabled: false,
                danger: true,
            },
        ]
    }

    #[test]
    fn menu_hit_test_skips_separator_and_disabled_rows() {
        let theme = Theme::light();
        let anchor = Rect::from_xywh(400.0, 200.0, 120.0, 100.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 680.0);
        let menu = app_menu_rect(anchor, &rows(), bounds, &theme);

        let y = |i: usize| {
            let mut y = menu.y() + 6.0;
            for row in rows().iter().take(i) {
                y += app_menu_row_h(row);
            }
            y + app_menu_row_h(&rows()[i]) / 2.0
        };
        assert_eq!(
            app_menu_item_at(menu, &rows(), Point::new(menu.center().x, y(0))),
            Some(0)
        );
        assert_eq!(
            app_menu_item_at(menu, &rows(), Point::new(menu.center().x, y(1))),
            Some(1)
        );
        assert_eq!(
            app_menu_item_at(menu, &rows(), Point::new(menu.center().x, y(2))),
            None,
            "separator nie może być klikalny"
        );
        assert_eq!(
            app_menu_item_at(menu, &rows(), Point::new(menu.center().x, y(3))),
            None,
            "wyłączona pozycja nie może być klikalna"
        );
    }

    #[test]
    fn menu_opens_on_the_left_when_there_is_no_room_on_the_right() {
        let theme = Theme::light();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 680.0);
        let anchor = Rect::from_xywh(1200.0, 200.0, 60.0, 60.0);
        let menu = app_menu_rect(anchor, &rows(), bounds, &theme);
        assert!(
            menu.right() <= anchor.x(),
            "menu powinno zmieścić się po lewej"
        );
        assert!(menu.x() >= bounds.x());
        assert!(menu.bottom() <= bounds.bottom());
    }

    #[test]
    fn menu_is_clamped_at_the_bottom_edge() {
        let theme = Theme::light();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 680.0);
        let anchor = Rect::from_xywh(400.0, 660.0, 120.0, 80.0);
        let menu = app_menu_rect(anchor, &rows(), bounds, &theme);
        assert!(menu.y() >= bounds.y());
        assert!(menu.bottom() <= bounds.bottom());
    }
}

#[cfg(test)]
mod security_ui_tests {
    use super::*;

    #[test]
    fn security_dialog_buttons_are_inside_card_and_hittable() {
        let theme = Theme::light();
        let size = Size::new(1280.0, 680.0);
        let layout = security_dialog_layout(size, &theme);
        assert!(layout.card.x() >= 0.0);
        assert!(layout.card.right() <= size.width);
        assert!(layout.allow.right() <= layout.card.right());
        assert!(layout.deny.x() >= layout.card.x());
        assert_eq!(
            security_dialog_hit(layout, layout.allow.center()),
            Some(SecurityChoice::Allow)
        );
        assert_eq!(
            security_dialog_hit(layout, layout.deny.center()),
            Some(SecurityChoice::Deny)
        );
        assert_eq!(
            security_dialog_hit(
                layout,
                Point::new(layout.card.center().x, layout.card.y() + 4.0)
            ),
            None
        );
    }

    #[test]
    fn security_indicators_default_to_none() {
        assert!(!SecurityIndicators::default().any());
        assert!(SecurityIndicators {
            microphone: true,
            ..Default::default()
        }
        .any());
    }

    #[test]
    fn security_dialog_paints_without_panic() {
        use libluna_render::{Scene, TextEngine};
        let theme = Theme::light();
        let text = TextEngine::none();
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        let layout = security_dialog_layout(Size::new(1280.0, 680.0), &theme);
        let i18n = crate::i18n::new("en");
        paint_security_dialog(
            &mut ctx,
            layout,
            IconName::Globe,
            "Firefox",
            i18n.tr("Network"),
            "Firefox chce wysyłać dane poza ten komputer",
            Some("1.1.1.1:443"),
            Some(SecurityChoice::Allow),
            &i18n,
        );
        assert!(!scene.is_empty());

        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let mut panel = PanelState::sample();
        panel.security = SecurityIndicators {
            microphone: true,
            camera: true,
            network: true,
            alert: true,
        };
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        paint_panel(&panel, &Hover::new(), &mut ctx, bar);
        assert!(!scene.is_empty());
    }

    #[test]
    fn security_chip_appears_only_with_indicators() {
        use libluna_render::TextEngine;
        let theme = Theme::light();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let mut panel = PanelState::sample();
        panel.security = SecurityIndicators::default();
        let clock = clock_rect(bar, &theme, &text, &panel);
        assert!(security_chip_rect(bar, clock, &theme, &text, &panel).is_none());

        panel.security = SecurityIndicators {
            microphone: true,
            camera: false,
            network: true,
            alert: false,
        };
        let clock = clock_rect(bar, &theme, &text, &panel);
        let chip = security_chip_rect(bar, clock, &theme, &text, &panel).expect("chip widoczny");
        assert!(bar.contains(chip.center()));
        assert_eq!(chip.height(), 26.0);
    }

    #[test]
    fn security_details_rows_and_close_are_hittable() {
        let theme = Theme::light();
        let size = Size::new(1280.0, 680.0);
        let layout = security_details_layout(size, &theme, 3);
        assert_eq!(layout.rows.len(), 3);
        assert!(layout.card.right() <= size.width);
        assert!(layout.close.right() <= layout.card.right());
        assert!(layout.closes_at(layout.close.center()));
        assert!(layout.closes_at(Point::new(4.0, size.height - 4.0)));
        assert!(!layout.closes_at(layout.rows[0].center()));
    }

    #[test]
    fn security_details_paint_without_panic() {
        use libluna_render::{Scene, TextEngine};
        let theme = Theme::light();
        let text = TextEngine::none();
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        let layout = security_details_layout(Size::new(1280.0, 680.0), &theme, 2);
        let i18n = crate::i18n::new("en");
        let rows = [
            SecurityDetailRow {
                icon: IconName::Microphone,
                app: "Firefox",
                capability: i18n.tr("Microphone"),
                remote: None,
                status: i18n.tr("Allowed"),
                color: theme.colors.dim_text,
            },
            SecurityDetailRow {
                icon: IconName::Globe,
                app: "Zed",
                capability: i18n.tr("Remote server"),
                remote: Some("1.1.1.1:443"),
                status: i18n.tr("Awaiting consent"),
                color: theme.colors.accent,
            },
        ];
        paint_security_details(
            &mut ctx,
            &layout,
            &rows,
            i18n.tr("No activity"),
            i18n.tr("Dismiss"),
            true,
            &i18n,
        );
        assert!(!scene.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::launcher::{
        entry_gap, entry_height, entry_top, launcher_app_hovered, launcher_search_clear_rect,
        GRID_COLS,
    };
    use super::*;
    use crate::system::BatteryStatus;
    use libluna_core::ThemePreference;
    use libluna_render::{Scene, TextEngine};

    fn area() -> Rect {
        Rect::from_xywh(100.0, 60.0, LAUNCHER_W, LAUNCHER_H)
    }

    #[test]
    fn workspace_dots_hit_test_matches_layout() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let mut st = PanelState::sample();
        st.workspaces = 4;
        st.current_ws = 2;
        let rects = workspace_rects(bar, &theme, &text, &st);
        assert_eq!(rects.len(), 4);
        for (i, r) in rects.iter().enumerate() {
            assert_eq!(workspace_at(bar, &theme, &text, &st, r.center()), Some(i));
        }
        // Kropki idą w lewo (wyższy indeks bliżej prawej) i nie zachodzą na siebie.
        assert!(rects[3].x() > rects[0].x());
        assert!(rects[0].right() <= rects[1].x());
    }

    #[test]
    fn panel_icons_stay_monochrome_in_both_themes() {
        // Ikony paska nie mogą zależeć od pastelowych ilustracji ani
        // zewnętrznego zestawu PNG — w jasnym motywie ginęły na tle.
        let text = TextEngine::none();
        let count = |theme: &Theme| {
            let mut scene = Scene::new();
            let mut ctx = PaintCtx::new(&mut scene, theme, &text);
            panel_icon(
                &mut ctx,
                IconName::Wifi,
                Rect::from_xywh(0.0, 0.0, PANEL_ICON, PANEL_ICON),
                theme.colors.text,
            );
            scene.len()
        };
        let light = count(&Theme::light());
        let dark = count(&Theme::dark());
        assert!(light > 0, "ikona panelu musi coś rysować");
        assert_eq!(
            light, dark,
            "ten sam wektor w obu motywach (kolor bierze się z motywu)"
        );
    }

    #[test]
    fn quick_panel_hit_tests_match_layout() {
        let theme = Theme::light();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let panel = quick_panel_rect(bar, &theme);
        assert!(panel.y() >= bar.bottom());
        assert!(panel.right() <= bar.right());
        let l = quick_layout(panel, &theme);
        assert_eq!(
            quick_hit(panel, &theme, l.header_buttons[0].center()),
            Some(QuickHit::Theme)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.header_buttons[1].center()),
            Some(QuickHit::Settings)
        );
        let tile_hits = [
            QuickHit::Wifi,
            QuickHit::Bluetooth,
            QuickHit::Airplane,
            QuickHit::Dnd,
            QuickHit::NightLight,
            QuickHit::PowerSaver,
        ];
        for (r, hit) in l.tiles.iter().zip(tile_hits) {
            assert_eq!(quick_hit(panel, &theme, r.center()), Some(hit));
        }
        assert_eq!(
            quick_hit(panel, &theme, l.mute.center()),
            Some(QuickHit::Mute)
        );
        let p = Point::new(l.volume.x() + l.volume.width() * 0.25, l.volume.center().y);
        match quick_hit(panel, &theme, p) {
            Some(QuickHit::Volume(v)) => assert!((23..=27).contains(&v), "{v}"),
            other => panic!("oczekiwano Volume, jest {other:?}"),
        }
        let p = Point::new(
            l.brightness.x() + l.brightness.width() * 0.75,
            l.brightness.center().y,
        );
        match quick_hit(panel, &theme, p) {
            Some(QuickHit::Brightness(v)) => assert!((73..=77).contains(&v), "{v}"),
            other => panic!("oczekiwano Brightness, jest {other:?}"),
        }
        assert_eq!(
            quick_hit(panel, &theme, l.output.center()),
            Some(QuickHit::Output)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.media_buttons[0].center()),
            Some(QuickHit::MediaPrevious)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.media_buttons[1].center()),
            Some(QuickHit::MediaPlayPause)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.media_buttons[2].center()),
            Some(QuickHit::MediaNext)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.session[0].center()),
            Some(QuickHit::Lock)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.session[1].center()),
            Some(QuickHit::Logout)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.session[2].center()),
            Some(QuickHit::Reboot)
        );
        assert_eq!(
            quick_hit(panel, &theme, l.session[3].center()),
            Some(QuickHit::PowerOff)
        );
        assert_eq!(
            quick_hit(
                panel,
                &theme,
                Point::new(panel.right() + 40.0, panel.center().y)
            ),
            None
        );
    }

    #[test]
    #[ignore = "generuje podgląd do docs/images (uruchom recznie)"]
    fn render_quick_panel_preview() {
        use libluna_render::{Scene, SoftwareRenderer};
        let text = TextEngine::system();
        // Węższy, nadpróbkowany kadr — panel zajmuje większą część obrazu,
        // więc napisy są czytelne po zmniejszeniu w podglądzie dokumentacji.
        let width = 1100.0;
        let scale = 2.0;
        let section = QUICK_H + THICKNESS + 28.0;
        let size = Size::new(width, section * 2.0);
        let mut scene = Scene::new();
        let mut state = PanelState::sample();
        state.active_indicator = Some(IndicatorKind::User);
        let style = std::env::var("LUNA_PREVIEW_STYLE").ok();
        for (i, mut theme) in [Theme::light(), Theme::dark()].into_iter().enumerate() {
            if let Some(id) = style.as_deref().filter(|id| !id.is_empty()) {
                if let Some(patch) = libluna_core::theme_file::load(id) {
                    patch.apply(&mut theme);
                }
            }
            let top = i as f64 * section;
            scene.fill_rect(
                Rect::from_xywh(0.0, top, width, section),
                theme.colors.window_bg,
            );
            let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
            let bar = Rect::from_xywh(0.0, top, width, THICKNESS);
            paint_panel(&state, &Hover::new(), &mut ctx, bar);
            let q = quick_panel_rect(bar, &theme);
            let data = QuickData {
                user: "patryks",
                avatar: None,
                preference: ThemePreference::System,
                dark: i == 1,
                wifi_on: true,
                ssid: Some("Dom_5G"),
                bluetooth: Some((true, 2)),
                airplane: false,
                dnd: false,
                night_light: 60,
                gamma_available: true,
                power_saver: false,
                power_fallback: true,
                volume: 65,
                muted: false,
                brightness: Some(80),
                sink: Some("Głośniki wbudowane"),
                battery: Some(BatteryStatus {
                    percent: 82,
                    charging: false,
                    minutes: Some(200),
                    minutes_to_full: None,
                    health: Some(92),
                    cycles: Some(120),
                    power_watts: Some(8.4),
                    temperature_c: Some(31.5),
                }),
                media: Some(QuickMedia {
                    title: "Nazwa utworu",
                    artist: "Wykonawca",
                    playing: true,
                    position_secs: 84,
                    duration_secs: 236,
                }),
            };
            let qrect = Rect::from_xywh(q.x(), bar.bottom() + 12.0, q.width(), q.height());
            // Podgląd pokazuje hover na kafelku Wi-Fi (spójny z resztą motywu).
            let mut hover = Hover::new();
            hover.set_position(quick_layout(qrect, &theme).tiles[0].center());
            let i18n = crate::i18n::new("pl");
            paint_quick_panel(&mut ctx, qrect, &data, &hover, &i18n);
        }
        let phys = Size::new(size.width * scale, size.height * scale);
        let mut renderer = SoftwareRenderer::new(phys.width as u32, phys.height as u32);
        renderer.draw(&scene, scale, Theme::light().colors.window_bg);
        let png = renderer.encode_png().expect("PNG");
        let suffix = std::env::var("LUNA_PREVIEW_SUFFIX").unwrap_or_default();
        let path = format!(
            "{}/../docs/images/quick-panel{suffix}.png",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(&path, png).expect("zapis PNG");
        println!("saved {path}");
    }

    #[test]
    fn power_menu_items_hit_test() {
        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let n = 3;
        let menu = power_menu_rect(bar, &theme, n);
        let row = |i: usize| {
            Rect::from_xywh(
                menu.x() + 6.0,
                menu.y() + 6.0 + i as f64 * POWER_ITEM_H,
                menu.width() - 12.0,
                POWER_ITEM_H,
            )
        };
        for i in 0..n {
            assert_eq!(power_item_at(bar, &theme, n, row(i).center()), Some(i));
        }
        // Poza pozycjami (róg menu) brak trafienia.
        assert_eq!(
            power_item_at(bar, &theme, n, Point::new(menu.x() + 1.0, menu.y() + 1.0)),
            None
        );
        // Przycisk zasilania mieści się w pasku, przy prawej krawędzi.
        let p = power_rect(bar, &theme);
        assert!(p.right() <= bar.right());
        assert!(bar.contains(p.center()));
    }

    fn panel_commands(view: LauncherView) -> usize {
        let theme = Theme::light();
        let text = TextEngine::none();
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        paint_panel(
            &PanelState::sample(),
            &Hover::new(),
            &mut ctx,
            Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS),
        );
        let launcher = Launcher {
            view,
            carousel: 2,
            selected: None,
            scroll: 0.0,
            search: String::new(),
            hover: None,
            ..Launcher::default()
        };
        paint_launcher(
            &App::sample(),
            &launcher,
            &Hover::new(),
            IconTheme::default(),
            &mut ctx,
            area(),
        );
        scene.len()
    }

    #[test]
    fn panel_has_no_activities_label_but_burger_button() {
        // Panel ma burger po lewej; kropki przestrzeni i tytuł po prawej od niego.
        let theme = Theme::light();
        let panel = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let burger = burger_rect(panel, &theme);
        assert!(panel.contains(burger.center()));
        assert_eq!(burger.width(), 28.0);
    }

    #[test]
    fn category_chips_are_generated_from_apps() {
        let theme = Theme::light();
        let text = TextEngine::none();
        let area = area();
        let apps = App::sample();
        let launcher = Launcher::new();
        let chips = launcher.chips(&apps);
        let i18n = crate::i18n::new("en");
        let r = launcher_rects(area, &theme, &text, &chips, &i18n);

        // Każda kategoria z aplikacjami ma chip i daje się trafić.
        for category in &chips {
            let index = LauncherCategory::ALL
                .iter()
                .position(|candidate| candidate == category)
                .unwrap();
            let rect = r.categories[index].1;
            assert!(rect.width() > 0.0, "chip {category:?} ma obszar");
            assert_eq!(
                launcher_sidebar_at(area, &theme, &text, &chips, rect.center(), &i18n),
                Some(LauncherSidebarHit::Category(*category))
            );
            // Chipy leżą pod polem wyszukiwania i nad wynikami.
            assert!(rect.y() >= r.search.bottom());
            assert!(rect.bottom() <= r.content.y());
        }

        // „Wszystkie” jest zawsze, ale kategoria bez aplikacji nie ma chipu.
        assert!(chips.contains(&LauncherCategory::All));
        assert!(!chips.contains(&LauncherCategory::Graphics));
        assert!(!chips.contains(&LauncherCategory::Games));
        for category in LauncherCategory::ALL {
            let index = LauncherCategory::ALL
                .iter()
                .position(|candidate| *candidate == category)
                .unwrap();
            let has_chip = r.categories[index].1.width() > 0.0;
            assert_eq!(
                has_chip,
                chips.contains(&category),
                "chip {category:?} zgodny z listą kategorii"
            );
        }
    }

    #[test]
    fn favorites_chip_appears_only_with_pins() {
        let apps = App::sample();
        let mut launcher = Launcher::new();
        assert!(!launcher.chips(&apps).contains(&LauncherCategory::Favorites));

        let app = &apps[0];
        assert!(launcher.toggle_pin(app));
        assert!(launcher.chips(&apps).contains(&LauncherCategory::Favorites));

        assert!(!launcher.toggle_pin(app));
        assert!(!launcher.chips(&apps).contains(&LauncherCategory::Favorites));
    }

    #[test]
    fn category_without_apps_is_hidden() {
        let apps = App::sample();
        let launcher = Launcher::new();
        let chips = launcher.chips(&apps);
        assert!(chips.contains(&LauncherCategory::System));
        assert!(chips.contains(&LauncherCategory::Multimedia));

        let only_system: Vec<App> = apps
            .into_iter()
            .filter(|app| app.category == "System")
            .collect();
        let chips = launcher.chips(&only_system);
        assert_eq!(chips, vec![LauncherCategory::All, LauncherCategory::System]);
    }

    #[test]
    fn list_scroll_is_clamped_and_offsets_hit_test() {
        let theme = Theme::light();
        let text = TextEngine::none();
        let apps = App::sample();
        let mut launcher = Launcher {
            view: LauncherView::List,
            carousel: 0,
            selected: None,
            scroll: 0.0,
            search: String::new(),
            hover: None,
            ..Launcher::default()
        };
        let max = launcher_scroll_max(&apps, &launcher, area(), &theme, &text);
        assert!(max > 0.0, "lista 12 pozycji powinna się przewijać");

        let entries = launcher.entries(&apps);
        let first_app = entries
            .iter()
            .position(|entry| matches!(entry, LauncherEntry::App { .. }))
            .expect("lista zaczyna się od aplikacji po nagłówku");
        let second_app = entries
            .iter()
            .enumerate()
            .skip(first_app + 1)
            .find(|(_, entry)| matches!(entry, LauncherEntry::App { .. }))
            .map(|(index, _)| index)
            .expect("co najmniej dwie aplikacje");
        // Przewijamy tak, że pierwsza aplikacja wychodzi nad obszar widoku.
        launcher.scroll = entry_top(&entries, first_app)
            + entry_height(&entries[first_app])
            + entry_gap(&entries[first_app]);
        let r = launcher_rects(
            area(),
            &theme,
            &text,
            &launcher.chips(&apps),
            &crate::i18n::new("en"),
        );
        let top = Point::new(r.content.x() + 5.0, r.content.y() + 5.0);
        assert_eq!(
            launcher_entry_at(&apps, &launcher, area(), &theme, &text, top),
            Some(second_app)
        );
    }

    #[test]
    fn all_three_views_paint() {
        assert!(panel_commands(LauncherView::List) > 20);
        assert!(panel_commands(LauncherView::Grid) > 20);
        assert!(panel_commands(LauncherView::Carousel) > 20);
    }

    #[test]
    fn launcher_layout_has_no_sidebar_or_power_buttons() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let area = area();
        let apps = App::sample();
        let chips = Launcher::new().chips(&apps);
        let i18n = crate::i18n::new("en");
        let r = launcher_rects(area, &theme, &text, &chips, &i18n);
        // Spotlight nie ma bocznego paska ani przycisków zasilania.
        assert_eq!(r.sidebar, Rect::ZERO);
        assert_eq!(r.switcher, Rect::ZERO);
        assert!(r.power.iter().all(|rect| *rect == Rect::ZERO));
        assert!(r.views.iter().all(|rect| *rect == Rect::ZERO));
        // Pole wyszukiwania jest najwyżej, treść pod chipami; bez stopki podpowiedzi.
        assert!(r.search.y() < r.categories[1].1.y());
        assert!(r.content.y() > r.search.bottom());
        assert_eq!(r.footer.height(), 0.0);
        assert!(r.content.bottom() >= area.bottom() - 20.0);
        assert!(
            launcher_sidebar_at(area, &theme, &text, &chips, r.search.center(), &i18n).is_none()
        );
    }

    #[test]
    fn launcher_follows_panel_edge() {
        let size = Size::new(1600.0, 900.0);
        for position in [
            PanelPosition::Top,
            PanelPosition::Bottom,
            PanelPosition::Left,
            PanelPosition::Right,
        ] {
            let content = content_rect(size, THICKNESS, position);
            let l = launcher_rect_for(content, position);
            assert!(
                content.contains(l.center()),
                "launcher poza obszarem roboczym dla {position:?}"
            );
            // Karta trzyma się krawędzi, przy której stoi panel.
            match position {
                PanelPosition::Top => assert!(l.y() - content.y() < 40.0),
                PanelPosition::Bottom => assert!(content.bottom() - l.bottom() < 40.0),
                PanelPosition::Left => assert!(l.x() - content.x() < 40.0),
                PanelPosition::Right => assert!(content.right() - l.right() < 40.0),
            }
            // I jest wyśrodkowana wzdłuż tej krawędzi.
            match position {
                PanelPosition::Top | PanelPosition::Bottom => {
                    assert!((l.center().x - content.center().x).abs() < 1.0)
                }
                PanelPosition::Left | PanelPosition::Right => {
                    assert!((l.center().y - content.center().y).abs() < 1.0)
                }
            }
        }
    }

    #[test]
    fn quick_panel_trigger_is_the_user_avatar_only() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let state = PanelState::sample();
        let avatar = indicator_rect(bar, &theme, IndicatorKind::User);
        assert_eq!(
            popup_trigger_rect(ActivePopup::Quick, bar, &theme, &text, &state),
            Some(avatar)
        );
        // Klik w ikonę suwaków z lewej strony już nie otwiera Quick Panelu.
        let dots = workspace_rects(bar, &theme, &text, &state);
        if let Some(dot) = dots.first() {
            let left_of_dots = Point::new(dot.x() - 24.0, bar.center().y);
            assert_eq!(indicator_at(bar, &theme, left_of_dots), None);
        }
    }

    #[test]
    fn category_filter_narrows_the_app_list() {
        let i18n = crate::i18n::new("en");
        let apps = App::sample();
        let mut launcher = Launcher::new();

        launcher.category = LauncherCategory::Multimedia;
        let visible = launcher.visible_apps(&apps);
        assert!(!visible.is_empty());
        assert!(visible.iter().all(|a| a.name == i18n.tr("Player")));

        launcher.category = LauncherCategory::System;
        assert!(launcher.visible_apps(&apps).len() > 4);

        launcher.category = LauncherCategory::Other;
        let other = launcher.visible_apps(&apps);
        assert!(!other.is_empty());
        assert!(other.iter().all(|a| LauncherCategory::Other.matches(a)));
    }

    #[test]
    fn empty_view_splits_frequent_and_all_apps() {
        let i18n = crate::i18n::new("en");
        let apps = App::sample();
        let mut launcher = Launcher::new();
        launcher.remember_used(&apps[3]);
        launcher.remember_used(&apps[5]);
        let entries = launcher.entries(&apps);

        assert!(matches!(
            &entries[0],
            LauncherEntry::Section(label) if label == &i18n.tr("Frequently used").to_owned()
        ));
        // Najnowsza aplikacja pierwsza.
        assert!(matches!(entries[1], LauncherEntry::App { index } if index == 5));
        assert!(matches!(entries[2], LauncherEntry::App { index } if index == 3));
        assert!(matches!(
            &entries[3],
            LauncherEntry::Section(label) if label == &i18n.tr("All applications").to_owned()
        ));

        let listed: Vec<usize> = entries
            .iter()
            .filter_map(|entry| match entry {
                LauncherEntry::App { index } => Some(*index),
                _ => None,
            })
            .collect();
        // Każda aplikacja dokładnie raz: częste nie dublują się w „Wszystkich”.
        assert_eq!(listed.len(), apps.len());
        assert_eq!(&listed[..2], &[5, 3]);
        assert!(!listed[2..].contains(&5));
        assert!(!listed[2..].contains(&3));
        // Ostatnie pliki nie zaśmiecają pustego widoku.
        assert!(!entries
            .iter()
            .any(|entry| matches!(entry, LauncherEntry::File { .. })));
    }

    #[test]
    fn empty_view_without_history_lists_all_apps_once() {
        let i18n = crate::i18n::new("en");
        let apps = App::sample();
        let launcher = Launcher::new();
        let entries = launcher.entries(&apps);
        assert!(matches!(
            &entries[0],
            LauncherEntry::Section(label) if label == &i18n.tr("Applications").to_owned()
        ));
        let apps_listed = entries
            .iter()
            .filter(|entry| matches!(entry, LauncherEntry::App { .. }))
            .count();
        assert_eq!(apps_listed, apps.len());
    }

    #[test]
    fn entries_start_with_sections_and_navigation_skips_them() {
        let apps = App::sample();
        let mut launcher = Launcher::new();
        let entries = launcher.entries(&apps);
        assert!(matches!(entries.first(), Some(LauncherEntry::Section(_))));
        assert!(entries
            .iter()
            .any(|entry| matches!(entry, LauncherEntry::App { .. })));

        launcher.selected = Some(0);
        let first = launcher.selected_entry_index(&entries).unwrap();
        assert!(entries[first].is_selectable());

        launcher.navigate_entries(&entries, 1);
        let second = launcher.selected_entry_index(&entries).unwrap();
        assert!(entries[second].is_selectable());
        assert_ne!(first, second);
    }

    #[test]
    fn calculator_and_url_queries_are_quick_results() {
        let mut launcher = Launcher::new();
        launcher.search = "2+2".to_owned();
        let entries = launcher.entries(&[]);
        assert!(matches!(
            entries.first(),
            Some(LauncherEntry::Calculator { result, .. }) if result == "4"
        ));

        launcher.search = "example.com".to_owned();
        let entries = launcher.entries(&[]);
        assert!(matches!(
            entries.first(),
            Some(LauncherEntry::OpenUrl { url }) if url == "https://example.com"
        ));

        launcher.search = "kot w butach".to_owned();
        let entries = launcher.entries(&[]);
        assert!(entries
            .iter()
            .any(|entry| matches!(entry, LauncherEntry::SearchWeb { .. })));
    }

    #[test]
    fn launcher_search_clear_button_hit_test() {
        let area = area();
        let search = launcher_search_rect(area);
        let clear = launcher_search_clear_rect(area);
        assert!(search.contains(clear.center()));
        assert!(launcher_search_clear_at(area, clear.center()));
        // Poza przyciskiem (np. przy lupce) nie ma trafienia.
        assert!(!launcher_search_clear_at(
            area,
            Point::new(search.x() + 24.0, search.center().y),
        ));
    }

    #[test]
    fn clear_search_resets_query_scroll_and_selection() {
        let mut launcher = Launcher::new();
        launcher.search = "term".to_owned();
        launcher.scroll = 120.0;
        launcher.selected = Some(4);
        launcher.clear_search();
        assert!(launcher.search.is_empty());
        assert_eq!(launcher.scroll, 0.0);
        assert_eq!(launcher.selected, Some(0));
    }

    #[test]
    fn hover_highlights_the_tile_under_the_cursor_even_when_pinned() {
        let theme = Theme::light();
        let text = TextEngine::none();
        let apps = App::sample();
        let mut launcher = Launcher {
            view: LauncherView::Grid,
            ..Launcher::default()
        };
        let terminal = apps.iter().find(|a| a.name == "Terminal").unwrap();
        launcher.toggle_pin(terminal);

        // Przypięcie przenosi Terminal na początek listy filtrowanej, więc indeks
        // w pełnej liście `apps` i indeks w liście filtrowanej się rozjeżdżają.
        let filtered = launcher.filter_apps(&apps);
        let hovered_app = filtered[0];
        assert_eq!(hovered_app.name, "Terminal");
        let hover = apps
            .iter()
            .position(|a| std::ptr::eq(a, hovered_app))
            .unwrap();
        assert_ne!(hover, 0, "indeks w pełnej liście musi różnić się od 0");

        // Kafel pod kursorem (lewy górny) to właśnie Terminal…
        let r = launcher_rects(
            area(),
            &theme,
            &text,
            &launcher.chips(&apps),
            &crate::i18n::new("en"),
        );
        let p = Point::new(r.content.x() + 5.0, r.content.y() + 5.0);
        let hit = launcher_app_at(&apps, &launcher, area(), &theme, &text, p).unwrap();
        assert_eq!(hit, hover);

        // …i tylko on jest podświetlony — nie kafel o tym samym indeksie po filtrze.
        assert!(launcher_app_hovered(&apps, Some(hover), hovered_app));
        assert!(!launcher_app_hovered(&apps, Some(hover), &apps[0]));
    }

    #[test]
    fn app_hit_test_finds_tiles_in_each_view() {
        let theme = Theme::light();
        let text = TextEngine::none();
        let apps = App::sample();
        for view in LauncherView::ALL {
            let launcher = Launcher {
                view,
                carousel: 2,
                selected: None,
                scroll: 0.0,
                search: String::new(),
                hover: None,
                ..Launcher::default()
            };
            let r = launcher_rects(
                area(),
                &theme,
                &text,
                &launcher.chips(&apps),
                &crate::i18n::new("en"),
            );
            // Punkt wnętrza znanej pozycji (pierwszy kafel/wiersz, albo środek wybranej karty).
            let (p, expected) = match view {
                LauncherView::Grid | LauncherView::List => {
                    (Point::new(r.content.x() + 5.0, r.content.y() + 5.0), 0)
                }
                LauncherView::Carousel => (r.content.center(), 2),
            };
            assert_eq!(
                launcher_app_at(&apps, &launcher, area(), &theme, &text, p),
                Some(expected),
                "widok {view:?}"
            );
        }
    }

    #[test]
    fn keyboard_navigation_moves_selection_per_view() {
        // Lista: +1/-1 po indeksie, z zawijaniem.
        let mut list = Launcher {
            view: LauncherView::List,
            ..Launcher::default()
        };
        assert_eq!(list.selected_index(0), None);
        list.navigate(5, 0, 1);
        assert_eq!(list.selected_index(5), Some(1));
        list.navigate(5, 0, -1);
        list.navigate(5, 0, -1);
        assert_eq!(list.selected_index(5), Some(4)); // zawija

        // Siatka: pion = ±GRID_COLS, poziom = ±1.
        let mut grid = Launcher {
            view: LauncherView::Grid,
            ..Launcher::default()
        };
        grid.navigate(24, 0, 1);
        assert_eq!(grid.selected_index(24), Some(GRID_COLS));
        grid.navigate(24, 1, 0);
        assert_eq!(grid.selected_index(24), Some(GRID_COLS + 1));
        grid.navigate(24, 0, -5);
        assert_eq!(grid.selected_index(24), Some(1)); // nie wychodzi nad wiersz 0

        // Karuzela: steruje indeksem karty.
        let mut car = Launcher {
            view: LauncherView::Carousel,
            ..Launcher::default()
        };
        car.navigate(6, 1, 0);
        assert_eq!(car.selected_index(6), Some(1));
        assert_eq!(car.carousel, 1);
    }

    #[test]
    fn selection_scrolls_into_view() {
        let theme = Theme::light();
        let text = TextEngine::none();
        let apps = App::sample();
        let mut launcher = Launcher {
            view: LauncherView::List,
            ..Launcher::default()
        };
        // Wybierz ostatnią pozycję i upewnij się, że lista się przewinęła.
        launcher.navigate(apps.len(), 0, -1);
        ensure_selection_visible(&apps, &mut launcher, area(), &theme, &text);
        assert!(
            launcher.scroll > 0.0,
            "zaznaczenie poza ekranem ma przewijać"
        );
    }

    #[test]
    fn clock_and_user_rects_and_session_hit() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let st = PanelState::sample();

        let cr = clock_rect(bar, &theme, &text, &st);
        assert!(bar.contains(cr.center()));

        let ur = user_rect(bar, &theme, &text, &st);
        assert!(bar.contains(ur.center()));

        let items = crate::power::items(&crate::i18n::new("en"));
        let srect = session_menu_rect(bar, &theme);
        assert_eq!(
            session_item_at(bar, &theme, Point::new(srect.x() + 10.0, srect.y() + 20.0)),
            Some(items[0].action)
        );
    }

    #[test]
    fn every_session_item_is_inside_the_menu_and_clickable() {
        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let menu = session_menu_rect(bar, &theme);
        let items = crate::power::items(&crate::i18n::new("en"));
        assert_eq!(items.len(), crate::power::ITEM_COUNT);
        for (i, item) in items.iter().enumerate() {
            let p = Point::new(
                menu.x() + 20.0,
                menu.y() + 6.0 + i as f64 * POWER_ITEM_H + POWER_ITEM_H / 2.0,
            );
            assert!(
                menu.contains(p),
                "pozycja {i} ({:?}) wypada poza menu",
                item.action
            );
            assert_eq!(session_item_at(bar, &theme, p), Some(item.action));
        }
    }

    #[test]
    fn volume_and_wifi_popup_hit_tests() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let st = PanelState::sample();

        let vrect = volume_popup_rect(bar, &theme, 3);
        assert!(vrect.width() > 100.0);
        let vhit = volume_popup_hit(
            vrect,
            &theme,
            Point::new(vrect.center().x, vrect.y() + 56.0),
            3,
        );
        assert!(matches!(vhit, Some(VolumeAction::SetLevel(_))));
        // Lista wyjść audio jest klikalna (wybór źródła).
        let sources = volume_source_rects(vrect, &theme, 3);
        assert_eq!(sources.len(), 3);
        assert_eq!(
            volume_popup_hit(vrect, &theme, sources[1].center(), 3),
            Some(VolumeAction::SelectSource(1))
        );

        let wrect = wifi_popup_rect(bar, &theme, &text, &st);
        assert!(wrect.width() > 100.0);
        let networks = vec![crate::network::WifiNetwork {
            ssid: "TestNet".into(),
            signal: 80,
            security: crate::network::Security::Wpa2,
            active: false,
            device: "/dev".into(),
            device_name: "wlp1".into(),
            ap_path: "/ap".into(),
            frequency: 2412,
            known: false,
        }];
        let whit = wifi_popup_hit(
            wrect,
            &theme,
            Point::new(wrect.x() + 20.0, wrect.y() + 90.0),
            None,
            &networks,
        );
        assert_eq!(whit, Some(WifiAction::SelectNetwork("TestNet".into())));
    }

    #[test]
    fn calendar_days_and_weekdays_calculation() {
        assert_eq!(days_in_month(2026, 10), 31);
        assert_eq!(days_in_month(2024, 2), 29); // leap year
        assert_eq!(days_in_month(2025, 2), 28); // non-leap year

        // 2026-10-01 to czwartek -> indeks 3 (0=Pn, 1=Wt, 2=Śr, 3=Cz)
        assert_eq!(first_weekday_of_month(2026, 10), 3);

        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let cal_rect = calendar_popup_rect(bar, &theme);
        assert!(cal_rect.width() > 200.0);

        let prev_hit = calendar_popup_hit(
            cal_rect,
            &theme,
            Point::new(cal_rect.x() + 20.0, cal_rect.y() + 85.0),
            2026,
            10,
        );
        assert_eq!(prev_hit, Some(CalendarAction::PrevMonth));

        let open = calendar_open_button_rect(cal_rect, &theme);
        assert_eq!(
            calendar_popup_hit(cal_rect, &theme, open.center(), 2026, 10),
            Some(CalendarAction::OpenApp)
        );
    }

    #[test]
    fn calendar_popup_paints_events_and_open_button() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let rect = calendar_popup_rect(bar, &theme);
        let events = vec![CalendarEvent {
            date: "2026-10-08".to_owned(),
            start_minute: Some(9 * 60 + 30),
            title: "Lekarz".to_owned(),
        }];
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        paint_calendar_popup_with_events(
            &mut ctx,
            rect,
            "12:00",
            "czwartek, 08.10.2026",
            2026,
            10,
            2026,
            10,
            8,
            Some(8),
            &events,
            "PL",
            true,
            &crate::i18n::new("en"),
        );
        assert!(
            scene.len() > 20,
            "kalendarz z planem dnia powinien coś narysować"
        );
    }

    #[test]
    fn calendar_upcoming_lists_holidays_from_today() {
        let december: Vec<Holiday> = holidays::year_holidays("PL", 2026)
            .into_iter()
            .filter(|holiday| holiday.date.month == 12)
            .collect();
        let upcoming = calendar_upcoming(&december, 2026, 12, 2026, 12, 21, &[]);
        assert_eq!(
            upcoming.iter().map(|item| item.day).collect::<Vec<_>>(),
            vec![25, 26]
        );
        assert!(upcoming.iter().all(|item| item.holiday));
        let i18n = crate::i18n::new("pl");
        assert_eq!(i18n.tr(&upcoming[0].label), "Boże Narodzenie");
        assert_eq!(
            i18n.tr(&upcoming[1].label),
            "Drugi dzień świąt Bożego Narodzenia"
        );
    }

    #[test]
    fn notification_center_hit_tests_match_layout() {
        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let bell = indicator_rect(bar, &theme, IndicatorKind::Notifications);
        let rect = notification_center_rect(bar, &theme, 2);
        assert!(rect.y() >= bar.bottom());
        // Centrum jest zakotwiczone pod dzwonkiem i nie zasłania kalendarza.
        assert!(rect.right() <= bar.right());
        assert!(rect.right() >= bell.right());
        assert!(rect.x() < bell.center().x);

        let l = notification_layout(rect, &theme, 2);
        assert_eq!(l.rows.len(), 2);
        assert_eq!(
            notification_center_hit(rect, &theme, 2, l.clear.center()),
            Some(NotificationHit::ClearAll)
        );
        assert_eq!(
            notification_center_hit(rect, &theme, 2, l.rows[0].center()),
            Some(NotificationHit::Row(0))
        );
        assert_eq!(
            notification_center_hit(rect, &theme, 2, l.rows[1].center()),
            Some(NotificationHit::Row(1))
        );
        // Puste centrum nie ma aktywnego „Wyczyść”.
        assert_eq!(
            notification_center_hit(rect, &theme, 0, l.clear.center()),
            None
        );
        assert_eq!(
            notification_center_hit(
                rect,
                &theme,
                2,
                Point::new(rect.x() + 2.0, rect.bottom() - 2.0),
            ),
            None
        );
    }

    #[test]
    fn notification_center_paints_history_and_empty_state() {
        use crate::notifications::{Notification, Notifications};

        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);

        let mut notes = Notifications::new();
        notes
            .push(Notification::new("Pliki", "Kopiowanie", "12 plików").with_icon(IconName::Files));
        notes.push(Notification::new("System", "Aktualizacja", "Gotowe"));
        let rect = notification_center_rect(bar, &theme, notes.history_len());
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        let i18n = crate::i18n::new("en");
        paint_notification_center(&mut ctx, rect, notes.history(), false, Some(0), &i18n);
        assert!(scene.len() > 12, "historia powinna narysować wiersze");

        let empty = Notifications::new();
        let mut scene = Scene::new();
        let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
        paint_notification_center(&mut ctx, rect, empty.history(), true, None, &i18n);
        assert!(scene.len() > 5, "pusty stan też jest rysowany");
    }

    /// Benchmark powłoki: pełny koszt klatki `chrome` (1920x680) — render sceny plus
    /// konwersja RGBA→BGRA do `wl_shm` (ta sama co w `libluna-platform::present`).
    ///
    /// Uruchom: `cargo test --release -p luna bench_shell_chrome -- --nocapture --ignored`
    #[test]
    #[ignore = "benchmark reczny"]
    fn bench_shell_chrome_1920x680() {
        use libluna_core::{Color, Size};
        use libluna_render::SoftwareRenderer;
        use libluna_widgets::PaintCtx;
        use std::time::Instant;

        let (w, h) = (1920u32, 680u32);
        let theme = Theme::dark();
        let text = TextEngine::system();
        let apps = App::sample();
        let mut launcher = Launcher::new();
        launcher.view = LauncherView::Grid;
        let mut st = PanelState::sample();
        st.tasks.clear();

        let bar = Rect::from_xywh(0.0, 0.0, w as f64, THICKNESS);
        let larea = Rect::from_xywh(
            (w as f64 - LAUNCHER_W) / 2.0,
            THICKNESS + 24.0,
            LAUNCHER_W,
            LAUNCHER_H,
        );

        let mut renderer = SoftwareRenderer::new(w, h);
        let mut scene = Scene::new();
        let n = 60u32;

        // 1) Render sceny (to, co robi `luna-shell` w każdej klatce animacji).
        let t = Instant::now();
        for _ in 0..n {
            scene.clear();
            let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
            ctx.scene.fill_rect(
                Rect::from_size(Size::new(w as f64, h as f64)),
                Color::from_rgba8(0, 0, 0, 75),
            );
            paint_panel(&st, &Hover::new(), &mut ctx, bar);
            paint_launcher(
                &apps,
                &launcher,
                &Hover::new(),
                IconTheme::default(),
                &mut ctx,
                larea,
            );
            renderer.draw(&scene, 1.0, Color::rgba(0.0, 0.0, 0.0, 0.0));
        }
        let ms_render = t.elapsed().as_secs_f64() * 1000.0 / n as f64;

        // 2) Konwersja do BGRA (jak `present()` w `libluna-platform`).
        let mut dst = vec![0u8; w as usize * h as usize * 4];
        let pixels = renderer.data();
        let t = Instant::now();
        for _ in 0..n {
            for (d, s) in dst.chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        let ms_swizzle = t.elapsed().as_secs_f64() * 1000.0 / n as f64;

        // 3) Dowód regresji: ta sama klatka **bez czyszczenia sceny** — komendy sumują
        //    się i koszt rośnie liniowo (tak powłoka spadała do 1–5 FPS po sekundzie).
        scene.clear();
        let mut no_clear_ms = 0.0;
        for frame in 0..120u32 {
            let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
            ctx.scene.fill_rect(
                Rect::from_size(Size::new(w as f64, h as f64)),
                Color::from_rgba8(0, 0, 0, 75),
            );
            paint_panel(&st, &Hover::new(), &mut ctx, bar);
            paint_launcher(
                &apps,
                &launcher,
                &Hover::new(),
                IconTheme::default(),
                &mut ctx,
                larea,
            );
            let t = Instant::now();
            renderer.draw(&scene, 1.0, Color::rgba(0.0, 0.0, 0.0, 0.0));
            if frame == 119 {
                no_clear_ms = t.elapsed().as_secs_f64() * 1000.0;
            }
        }

        println!(
            "shell chrome 1920x680: render {ms_render:.2} ms + swizzle {ms_swizzle:.2} ms = {:.2} ms/klatke ({} fps)",
            ms_render + ms_swizzle,
            if ms_render + ms_swizzle > 0.0 {
                1000.0 / (ms_render + ms_swizzle)
            } else {
                0.0
            }
        );
        println!(
            "  [regresja] 120. klatka BEZ clear(): {no_clear_ms:.1} ms ({:.1} fps)",
            if no_clear_ms > 0.0 {
                1000.0 / no_clear_ms
            } else {
                0.0
            }
        );
    }

    // ── Regresje układu paska ───────────────────────────────────────────────────

    /// Pigułki przełączników muszą iść jedna za drugą (bez nachodzenia) i kończyć się
    /// przed prawą krawędzią paska. Pigułka bez wartości tekstowej mieści samą ikonę.
    #[test]
    fn toggle_pills_never_overlap() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let st = PanelState::sample();
        let rects = toggle_rects(bar, &theme, &text, &st);
        assert_eq!(rects.len(), st.toggles.len());
        for w in rects.windows(2) {
            assert!(
                w[0].right() <= w[1].x(),
                "pigułki nachodzą: {:?} / {:?}",
                w[0],
                w[1]
            );
        }
        assert!(rects.last().unwrap().right() <= bar.right() - theme.spacing.md + 0.5);
        // Sieć i dźwięk: sama ikona (bez nazwy sieci / „Dźwięk”).
        let wifi = &st.toggles[0];
        assert!(wifi.value.is_none());
        assert!(rects[0].width() < 40.0, "pigułka Wi-Fi powinna być wąska");
    }

    /// Kropki przestrzeni roboczych leżą **na lewo** od całej grupy pigułek i nie
    /// nachodzą na siebie ani na pigułki (wcześniej rysowały się na pigułce dźwięku).
    #[test]
    fn workspace_dots_sit_left_of_toggles() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let mut st = PanelState::sample();
        st.workspaces = 4;
        st.current_ws = 2;
        let toggles = toggle_rects(bar, &theme, &text, &st);
        let dots = workspace_rects(bar, &theme, &text, &st);
        assert_eq!(dots.len(), 4);
        assert!(dots.last().unwrap().right() <= toggles[0].x());
        for w in dots.windows(2) {
            assert!(w[0].right() <= w[1].x());
        }
        for (i, d) in dots.iter().enumerate() {
            assert_eq!(workspace_at(bar, &theme, &text, &st, d.center()), Some(i));
        }
    }

    /// Kliknięcie w listę/siatkę trafia we właściwą aplikację także po przewinięciu.
    #[test]
    fn launcher_click_respects_scroll() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let area = Rect::from_xywh(100.0, 60.0, LAUNCHER_W, LAUNCHER_H);
        let apps = App::sample();
        let content = launcher_rects(
            area,
            &theme,
            &text,
            &Launcher::new().chips(&apps),
            &crate::i18n::new("en"),
        )
        .content;
        let probe = Rect::from_xywh(content.x() + 8.0, content.y() + 8.0, 8.0, 8.0).center();

        let mut l = Launcher::new();
        l.view = LauncherView::List;
        assert_eq!(
            launcher_app_at(&apps, &l, area, &theme, &text, probe),
            Some(0)
        );
        l.scroll = LIST_ROW_H + 8.0;
        assert_eq!(
            launcher_app_at(&apps, &l, area, &theme, &text, probe),
            Some(1)
        );
    }

    /// Nawigacja strzałkami w siatce: w bok po kolumnach, w dół po wierszach,
    /// bez wychodzenia poza zakres.
    #[test]
    fn launcher_grid_navigation() {
        let mut l = Launcher::new();
        l.view = LauncherView::Grid;
        l.selected = Some(0);
        l.navigate(12, 1, 0);
        assert_eq!(l.selected, Some(1));
        l.navigate(12, -1, 0);
        assert_eq!(l.selected, Some(0));
        l.navigate(12, 0, 1);
        assert_eq!(l.selected, Some(GRID_COLS));
        l.selected = Some(GRID_COLS);
        l.navigate(12, -1, 0);
        assert_eq!(l.selected, Some(GRID_COLS));
    }

    /// Przewijanie kółkiem: jeden ząbek ≈ jeden wiersz, ograniczone do zakresu.
    #[test]
    fn launcher_wheel_scroll_is_bounded() {
        let mut l = Launcher::new();
        l.view = LauncherView::List;
        l.scroll_by_notches(1.0, 64.0, 500.0);
        assert_eq!(l.scroll, 64.0);
        l.scroll_by_notches(1.0, 64.0, 500.0);
        assert_eq!(l.scroll, 128.0);
        l.scroll_by_notches(-5.0, 64.0, 500.0);
        assert_eq!(l.scroll, 0.0);
        l.scroll_by_notches(100.0, 64.0, 500.0);
        assert_eq!(l.scroll, 500.0);
    }

    /// Przypięcie przenosi aplikację na początek listy, odpina przywraca porządek,
    /// a wyszukiwanie nadal znajduje przypięte pozycje.
    #[test]
    fn pinned_apps_move_to_top() {
        let apps = App::sample();
        let pinned = &apps[6]; // Terminal
        let mut l = Launcher::new();
        assert!(!l.is_pinned(pinned));
        assert!(l.toggle_pin(pinned));
        assert!(l.is_pinned(pinned));

        let filtered = l.filter_apps(&apps);
        assert_eq!(filtered.len(), apps.len(), "przypięcie nie gubi pozycji");
        assert!(std::ptr::eq(filtered[0], pinned));

        l.search = "term".to_owned();
        let hits = l.filter_apps(&apps);
        assert!(!hits.is_empty());
        assert!(std::ptr::eq(hits[0], pinned));
        l.search.clear();

        assert!(!l.toggle_pin(pinned));
        let filtered = l.filter_apps(&apps);
        assert!(std::ptr::eq(filtered[0], &apps[0]));
    }

    /// Ostatnio używane: bez duplikatów, najnowsza pierwsza, po przypiętych.
    #[test]
    fn recent_apps_follow_pinned() {
        let apps = App::sample();
        let mut l = Launcher::new();
        l.remember_used(&apps[2]);
        l.remember_used(&apps[3]);
        l.remember_used(&apps[2]);
        assert_eq!(
            l.recent,
            vec![apps[2].key(), apps[3].key()],
            "powtórne uruchomienie nie tworzy duplikatu"
        );

        let filtered = l.filter_apps(&apps);
        assert!(std::ptr::eq(filtered[0], &apps[2]));
        assert!(std::ptr::eq(filtered[1], &apps[3]));

        // Przypięta wygrywa kolejnością z „ostatnio używanymi”.
        l.toggle_pin(&apps[3]);
        let filtered = l.filter_apps(&apps);
        assert!(std::ptr::eq(filtered[0], &apps[3]));
        assert!(std::ptr::eq(filtered[1], &apps[2]));
    }

    /// Lista „ostatnio używane” jest krótka i wypycha najstarsze wpisy.
    #[test]
    fn recent_list_is_limited() {
        let apps = App::sample();
        assert!(apps.len() > Launcher::RECENT_LIMIT);
        let mut l = Launcher::new();
        for app in &apps {
            l.remember_used(app);
        }
        assert_eq!(l.recent.len(), Launcher::RECENT_LIMIT);
        assert_eq!(l.recent[0], apps[apps.len() - 1].key());
        assert!(!l.recent.contains(&apps[0].key()));
    }

    fn tray_item(i: usize) -> TrayItem {
        TrayItem {
            service: format!(":1.{i}"),
            path: "/StatusNotifierItem".to_owned(),
            id: format!("app{i}"),
            title: format!("App {i}"),
            status: TrayStatus::Active,
            icon: TrayIcon::None,
            menu: None,
        }
    }

    #[test]
    fn tray_layout_shows_overflow_after_limit() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let mut st = PanelState::sample();
        st.tray = (0..6).map(tray_item).collect();
        let layout = tray_layout(bar, &theme, &text, &st);
        assert_eq!(layout.icons.len(), TRAY_VISIBLE_MAX - 1);
        assert_eq!(layout.hidden_from, TRAY_VISIBLE_MAX - 1);
        let overflow = layout.overflow.expect("overflow");
        assert!(bar.contains(overflow.center()));
        assert_eq!(
            tray_at(bar, &theme, &text, &st, overflow.center()),
            Some(TrayHit::Overflow)
        );
        let (rect, index) = layout.icons[1];
        assert_eq!(index, 1);
        assert_eq!(
            tray_at(bar, &theme, &text, &st, rect.center()),
            Some(TrayHit::Icon(1))
        );
    }

    #[test]
    fn tray_labels_widen_items_and_keep_hit_testing() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let mut st = PanelState::sample();
        st.tray = (0..3).map(tray_item).collect();
        st.tray_labels = true;
        let layout = tray_layout(bar, &theme, &text, &st);
        // Przy etykietach mieści się mniej pozycji, a każda jest szersza niż ikona.
        assert_eq!(layout.icons.len(), TRAY_VISIBLE_MAX_LABELS - 1);
        assert!(layout
            .icons
            .iter()
            .all(|(rect, _)| rect.width() > TRAY_ICON));
        let (rect, index) = layout.icons[0];
        assert_eq!(
            tray_at(bar, &theme, &text, &st, rect.center()),
            Some(TrayHit::Icon(index))
        );
        // Bez etykiet ta sama liczba pozycji mieści się w całości.
        st.tray_labels = false;
        let plain = tray_layout(bar, &theme, &text, &st);
        assert_eq!(plain.icons.len(), 3);
        assert!(plain
            .icons
            .iter()
            .all(|(rect, _)| rect.width() == TRAY_ICON));
    }

    #[test]
    fn tray_overflow_menu_lists_hidden_items() {
        let theme = Theme::light();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let mut st = PanelState::sample();
        st.tray = (0..6).map(tray_item).collect();
        let rect = tray_menu_rect(bar, &theme, &text, &st);
        assert!(rect.height() > 0.0);
        let hidden_from = TRAY_VISIBLE_MAX - 1;
        let p = Point::new(rect.x() + 20.0, rect.y() + 6.0 + TRAY_ROW_H * 0.5);
        assert_eq!(tray_menu_hit(bar, &theme, &text, &st, p), Some(hidden_from));
    }
}

// ─── Położenie panelu: góra / dół / lewa / prawa krawędź ─────────────────────

pub use libluna_core::{PanelLook, PanelPosition};

/// Prostokąt paska na wskazanej krawędzi powierzchni `size`.
pub fn bar_rect(size: Size, thickness: f64, position: PanelPosition) -> Rect {
    match position {
        PanelPosition::Top => Rect::from_xywh(0.0, 0.0, size.width, thickness),
        PanelPosition::Bottom => Rect::from_xywh(
            0.0,
            (size.height - thickness).max(0.0),
            size.width,
            thickness,
        ),
        PanelPosition::Left => Rect::from_xywh(0.0, 0.0, thickness, size.height),
        PanelPosition::Right => Rect::from_xywh(
            (size.width - thickness).max(0.0),
            0.0,
            thickness,
            size.height,
        ),
    }
}

/// Pływający pasek (wygląd Floating) — z marginesem od krawędzi ekranu.
pub fn floating_bar(size: Size, thickness: f64, position: PanelPosition) -> Rect {
    let inset = 8.0;
    match position {
        PanelPosition::Top => Rect::from_xywh(
            inset,
            6.0,
            (size.width - 2.0 * inset).max(1.0),
            thickness - 6.0,
        ),
        PanelPosition::Bottom => Rect::from_xywh(
            inset,
            (size.height - thickness - 0.0).max(0.0),
            (size.width - 2.0 * inset).max(1.0),
            thickness - 6.0,
        ),
        PanelPosition::Left => Rect::from_xywh(
            6.0,
            inset,
            thickness - 6.0,
            (size.height - 2.0 * inset).max(1.0),
        ),
        PanelPosition::Right => Rect::from_xywh(
            (size.width - thickness).max(0.0),
            inset,
            thickness - 6.0,
            (size.height - 2.0 * inset).max(1.0),
        ),
    }
}

/// Obszar roboczy bez paska (launcher, OSD, powiadomienia, widget zegara).
pub fn content_rect(size: Size, thickness: f64, position: PanelPosition) -> Rect {
    match position {
        PanelPosition::Top => Rect::from_xywh(
            0.0,
            thickness,
            size.width,
            (size.height - thickness).max(1.0),
        ),
        PanelPosition::Bottom => {
            Rect::from_xywh(0.0, 0.0, size.width, (size.height - thickness).max(1.0))
        }
        PanelPosition::Left => Rect::from_xywh(
            thickness,
            0.0,
            (size.width - thickness).max(1.0),
            size.height,
        ),
        PanelPosition::Right => {
            Rect::from_xywh(0.0, 0.0, (size.width - thickness).max(1.0), size.height)
        }
    }
}


// ── Geometria pionowego paska ────────────────────────────────────────────────

/// Burger na górze pionowego paska.
pub fn burger_rect_v(bar: Rect, theme: &Theme) -> Rect {
    let pad = theme.spacing.sm;
    Rect::from_xywh(bar.center().x - 14.0, bar.y() + pad, 28.0, 28.0)
}

/// Zegar pod burgerem (w pionie pokazujemy samą godzinę — data się nie mieści).
pub fn clock_rect_v(bar: Rect, theme: &Theme, text: &dyn TextLayout, state: &PanelState) -> Rect {
    let size = theme.typography.caption.size;
    let clock = state.clock.clone();
    let w = text.measure(&clock, size, weight::MEDIUM).width;
    let y = burger_rect_v(bar, theme).bottom() + theme.spacing.xs;
    Rect::from_xywh(bar.center().x - w / 2.0 - 2.0, y, w + 4.0, 18.0)
}

/// Wskaźniki ułożone od dołu: awatar (najniżej), powiadomienia, sieć, głośność.
pub fn indicator_rects_v(bar: Rect, theme: &Theme) -> [Rect; 4] {
    let pad = theme.spacing.sm;
    let gap = theme.spacing.xs;
    let mut rects = [Rect::ZERO; 4];
    let mut bottom = bar.bottom() - pad;
    for index in (0..IndicatorKind::ALL.len()).rev() {
        rects[index] = Rect::from_xywh(
            bar.center().x - INDICATOR_SIZE / 2.0,
            bottom - INDICATOR_SIZE,
            INDICATOR_SIZE,
            INDICATOR_SIZE,
        );
        bottom = rects[index].y() - gap;
    }
    rects
}

/// Prostokąt wskazanego wskaźnika na pionowym pasku.
pub fn indicator_rect_v(bar: Rect, theme: &Theme, kind: IndicatorKind) -> Rect {
    let index = IndicatorKind::ALL
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(0);
    indicator_rects_v(bar, theme)[index]
}

/// Kropki przestrzeni nad wskaźnikami (od dołu).
pub fn workspace_rects_v(bar: Rect, theme: &Theme, state: &PanelState) -> Vec<Rect> {
    let d = 7.0;
    let gap = theme.spacing.xs;
    let mut bottom = indicator_rects_v(bar, theme)[0].y() - theme.spacing.sm;
    let mut rects = vec![Rect::ZERO; state.workspaces];
    for index in (0..state.workspaces).rev() {
        let dot = Rect::from_xywh(bar.center().x - d / 2.0, bottom - d, d, d);
        rects[index] = dot;
        bottom = dot.y() - gap;
    }
    rects
}

/// Ikony tray’a nad kropkami przestrzeni (od dołu).
///
/// Górna granica zależy od zegara i wskaźników prywatności rysowanych pod nim —
/// przy krótkim pasku lub wielu ikonach nadmiar trafia do overflow, zamiast
/// wchodzić na zegar.
pub fn tray_layout_v(bar: Rect, theme: &Theme, state: &PanelState) -> TrayLayout {
    let total = state.tray.len();
    let mut visible = tray_hidden_from(total, false);
    let mut bottom = match workspace_rects_v(bar, theme, state).first().copied() {
        Some(first) => first.y() - theme.spacing.sm,
        None => indicator_rects_v(bar, theme)[0].y() - theme.spacing.md,
    };

    // Górna granica: zegar + ewentualne kropki bezpieczeństwa pod nim.
    let clock = clock_rect_v(bar, theme, &TextEngine::none(), state);
    let mut top_limit = clock.bottom() + theme.spacing.sm;
    if state.security.any() {
        let count = security_icon_count(&state.security);
        top_limit = top_limit.max(clock.bottom() + 4.0 + count as f64 * 16.0);
    }
    let available = (bottom - top_limit).max(0.0);

    while visible > 0 {
        let needs_overflow = visible < total;
        let height = visible as f64 * TRAY_ICON
            + (visible.saturating_sub(1)) as f64 * TRAY_GAP
            + if needs_overflow {
                TRAY_ICON + TRAY_GAP
            } else {
                0.0
            };
        if height <= available {
            break;
        }
        visible -= 1;
    }
    let overflow = visible < total && available >= TRAY_ICON;

    let mut icons = Vec::with_capacity(visible);
    let mut overflow_rect = None;
    if overflow {
        let r = Rect::from_xywh(
            bar.center().x - TRAY_ICON / 2.0,
            bottom - TRAY_ICON,
            TRAY_ICON,
            TRAY_ICON,
        );
        overflow_rect = Some(r);
        bottom = r.y() - TRAY_GAP;
    }
    for index in (0..visible).rev() {
        let r = Rect::from_xywh(
            bar.center().x - TRAY_ICON / 2.0,
            bottom - TRAY_ICON,
            TRAY_ICON,
            TRAY_ICON,
        );
        icons.push((r, index));
        bottom = r.y() - TRAY_GAP;
    }
    icons.reverse();
    TrayLayout {
        icons,
        overflow: overflow_rect,
        hidden_from: visible,
    }
}

/// Górna krawędź bloku tray’a (albo wskaźników, gdy tray jest pusty).
fn tray_top_v(bar: Rect, theme: &Theme, state: &PanelState) -> f64 {
    let layout = tray_layout_v(bar, theme, state);
    layout
        .overflow
        .or_else(|| layout.icons.first().map(|(r, _)| *r))
        .map(|r| r.y())
        .unwrap_or_else(|| {
            workspace_rects_v(bar, theme, state)
                .first()
                .map(|r| r.y())
                .unwrap_or_else(|| indicator_rects_v(bar, theme)[0].y())
        })
}

/// Przyciski okien na pionowym pasku (tylko ikony).
pub fn task_rects_v(bar: Rect, theme: &Theme, state: &PanelState) -> Vec<Rect> {
    let cap = theme.metrics.button.height.max(26.0);
    let gap = theme.spacing.xs;
    let mut y = clock_rect_v(bar, theme, &TextEngine::none(), state).bottom() + theme.spacing.sm;
    let limit = tray_top_v(bar, theme, state) - theme.spacing.sm;
    let mut rects = Vec::new();
    for _ in &state.tasks {
        if y + cap > limit {
            break;
        }
        rects.push(Rect::from_xywh(bar.center().x - cap / 2.0, y, cap, cap));
        y += cap + gap;
    }
    rects
}

/// Rysuje pionowy pasek (lewa/prawa krawędź).
pub fn paint_panel_vertical(
    panel: &PanelState,
    hover: &Hover,
    ctx: &mut PaintCtx,
    rect: Rect,
    look: PanelLook,
) {
    let t = ctx.theme;
    let glass = glass::enabled(t);
    let rounded = t
        .panel
        .round
        .unwrap_or(matches!(look, PanelLook::Floating) || glass);
    let bar_bg = panel_bar_bg(t);
    if rounded {
        if glass {
            paint_panel_shadow(ctx, rect, t.radius.medium);
        } else {
            ctx.scene.fill_rounded_rect(
                Rect::from_xywh(rect.x() + 3.0, rect.y() + 3.0, rect.width(), rect.height()),
                t.radius.medium,
                Color::rgba(0.0, 0.0, 0.0, 0.18),
            );
        }
        ctx.scene.fill_rounded_rect(rect, t.radius.medium, bar_bg);
        ctx.scene
            .stroke_rounded_rect(rect, t.radius.medium, 1.0, t.colors.border);
        if glass {
            paint_panel_edge(ctx, rect, t.radius.medium);
        }
    } else {
        if t.panel.float == Some(true) {
            ctx.scene.fill_rounded_rect(
                Rect::from_xywh(rect.x() + 3.0, rect.y() + 3.0, rect.width(), rect.height()),
                t.radius.small,
                Color::rgba(0.0, 0.0, 0.0, 0.18),
            );
        }
        ctx.scene.fill_rect(rect, bar_bg);
        let left = Rect::from_xywh(rect.x(), rect.y(), 1.0, rect.height());
        let right = Rect::from_xywh(rect.right() - 1.0, rect.y(), 1.0, rect.height());
        ctx.scene.fill_rect(
            left,
            t.colors.border.scale_alpha(if glass { 0.75 } else { 1.0 }),
        );
        ctx.scene.fill_rect(
            right,
            t.colors.border.scale_alpha(if glass { 0.75 } else { 1.0 }),
        );
        if glass {
            ctx.scene.fill_rect(
                Rect::from_xywh(rect.x(), rect.y(), 1.0, rect.height()),
                Color::WHITE.with_alpha(0.08 * t.glass.clamp(0.0, 1.0)),
            );
        }
    }

    // Burger — płaski, tło tylko przy hover.
    let burger = burger_rect_v(rect, t);
    if hover.is_hovered(burger) {
        ctx.scene
            .fill_rounded_rect(burger, t.radius.small, libluna_widgets::hover_fill(t));
    }
    let isz = burger.width() * 0.64;
    panel_icon(
        ctx,
        IconName::Menu,
        Rect::from_xywh(
            burger.center().x - isz / 2.0,
            burger.center().y - isz / 2.0,
            isz,
            isz,
        ),
        t.colors.text,
    );

    // Zegar (sama godzina).
    let clock_r = clock_rect_v(rect, t, ctx.text, panel);
    let clock_bg = if hover.is_hovered(clock_r) {
        libluna_widgets::hover_fill(t)
    } else {
        t.colors.shade.scale_alpha(if glass { 0.75 } else { 0.5 })
    };
    ctx.scene
        .fill_rounded_rect(clock_r, clock_r.height() / 2.0, clock_bg);
    ctx.label_center(
        clock_r.center().x,
        clock_r.center().y,
        &panel.clock,
        t.typography.caption.size,
        weight::MEDIUM,
        t.colors.text,
    );

    // Wskaźniki bezpieczeństwa pod zegarem (małe kropki).
    if panel.security.any() {
        let mut y = clock_r.bottom() + 4.0;
        let mut icons: Vec<(IconName, Color)> = Vec::new();
        if panel.security.microphone {
            icons.push((IconName::Microphone, t.colors.error));
        }
        if panel.security.camera {
            icons.push((IconName::Camera, t.colors.warning));
        }
        if panel.security.network {
            icons.push((IconName::Globe, t.colors.accent));
        }
        for (icon, color) in icons {
            let r = Rect::from_xywh(rect.center().x - 7.0, y, 14.0, 14.0);
            panel_icon(ctx, icon, r, color);
            y += 16.0;
        }
    }

    // Okna — tylko ikony (na pionowym pasku bez grupowania).
    for (index, (r, task)) in task_rects_v(rect, t, panel)
        .iter()
        .zip(panel.tasks.iter())
        .enumerate()
    {
        let group = TaskGroup::solo(index, task);
        paint_task_button(ctx, *r, task, &group, true, hover.is_hovered(*r));
    }

    // Tray (w pionie tylko ikony — nazwa się nie mieści).
    let tray = tray_layout_v(rect, t, panel);
    for (r, i) in &tray.icons {
        if let Some(item) = panel.tray.get(*i) {
            paint_tray_item(ctx, item, *r, hover.is_hovered_within(*r, 3.0), None);
        }
    }
    if let Some(r) = tray.overflow {
        ctx.scene.fill_rounded_rect(
            r,
            t.radius.small,
            if hover.is_hovered_within(r, 3.0) {
                libluna_widgets::hover_fill(t)
            } else {
                t.colors.shade
            },
        );
        panel_icon(ctx, IconName::ChevronRight, r, t.colors.text);
    }

    // Kropki przestrzeni.
    for (i, dot) in workspace_rects_v(rect, t, panel).iter().enumerate() {
        let active = i == panel.current_ws;
        let hovered = hover.is_hovered_within(*dot, 4.0);
        if active || hovered {
            let center = Point::new(dot.center().x, dot.center().y);
            let radius = (dot.width().max(dot.height()) * 0.5) * if active { 2.1 } else { 1.8 };
            for step in 0..3 {
                let r = radius * (1.0 - step as f64 * 0.22);
                let alpha = (if active { 0.16 } else { 0.12 }) * (1.0 - step as f32 * 0.28);
                ctx.scene
                    .fill_circle(center, r, t.colors.accent.with_alpha(alpha));
            }
        }
        if hovered {
            let bubble = Rect::from_xywh(
                dot.x() - 4.0,
                dot.y() - 4.0,
                dot.width() + 8.0,
                dot.height() + 8.0,
            );
            ctx.scene
                .fill_rounded_rect(bubble, 7.0, libluna_widgets::hover_fill(t));
        }
        let color = if active {
            t.colors.accent
        } else {
            t.colors.dim_text
        };
        ctx.scene.fill_rounded_rect(*dot, dot.width() / 2.0, color);
    }

    // Wskaźniki na dole.
    for (kind, r) in IndicatorKind::ALL.iter().zip(indicator_rects_v(rect, t)) {
        let active = panel.active_indicator == Some(*kind);
        let hovered = hover.is_hovered_within(r, 2.0);
        if active || hovered {
            ctx.scene.fill_rounded_rect(
                r,
                t.radius.small,
                if active {
                    t.colors.shade
                } else {
                    libluna_widgets::hover_fill(t)
                },
            );
        }
        let fg = if active {
            t.colors.accent
        } else {
            t.colors.text
        };
        if let Some(icon) = kind.icon() {
            let size = 16.0;
            panel_icon(
                ctx,
                icon,
                Rect::from_xywh(
                    r.center().x - size / 2.0,
                    r.center().y - size / 2.0,
                    size,
                    size,
                ),
                fg,
            );
        } else {
            let avatar = Rect::from_xywh(r.center().x - 10.0, r.center().y - 10.0, 20.0, 20.0);
            ctx.scene.fill_rounded_rect(
                avatar,
                10.0,
                if active {
                    t.colors.accent
                } else {
                    t.colors.shade
                },
            );
            let initial = panel
                .user
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_owned());
            ctx.label_center(
                avatar.center().x,
                avatar.center().y,
                &initial,
                t.typography.caption.size,
                weight::BOLD,
                if active {
                    t.colors.accent_fg
                } else {
                    t.colors.text
                },
            );
        }
        if *kind == IndicatorKind::Notifications && panel.unseen > 0 {
            let dot = Rect::from_xywh(r.right() - 9.0, r.y() + 3.0, 6.0, 6.0);
            ctx.scene.fill_rounded_rect(dot, 3.0, t.colors.accent);
        }
    }
}

// ── Wersje funkcji świadome krawędzi (dla powłoki) ───────────────────────────

/// Burger na wskazanej krawędzi.
pub fn burger_rect_at(bar: Rect, position: PanelPosition, theme: &Theme) -> Rect {
    if position.is_vertical() {
        burger_rect_v(bar, theme)
    } else {
        burger_rect(bar, theme)
    }
}

/// Zegar na wskazanej krawędzi.
pub fn clock_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Rect {
    if position.is_vertical() {
        clock_rect_v(bar, theme, text, state)
    } else {
        clock_rect(bar, theme, text, state)
    }
}

/// Wskaźnik pod punktem (dowolna krawędź).
pub fn indicator_at_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    p: Point,
) -> Option<IndicatorKind> {
    if position.is_vertical() {
        if p.x < bar.x() || p.x > bar.right() {
            return None;
        }
        indicator_rects_v(bar, theme)
            .iter()
            .position(|r| r.contains(p))
            .map(|i| IndicatorKind::ALL[i])
    } else {
        indicator_at(bar, theme, p)
    }
}

/// Kropki przestrzeni (dowolna krawędź).
pub fn workspace_rects_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    if position.is_vertical() {
        workspace_rects_v(bar, theme, state)
    } else {
        workspace_rects(bar, theme, text, state)
    }
}

/// Kropka przestrzeni pod punktem (dowolna krawędź).
pub fn workspace_at_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    if position.is_vertical() {
        if p.x < bar.x() || p.x > bar.right() {
            return None;
        }
        workspace_rects_v(bar, theme, state)
            .iter()
            .position(|r| r.contains(p))
    } else {
        workspace_at(bar, theme, text, state, p)
    }
}

/// Przyciski okien (dowolna krawędź).
pub fn task_rects_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    if position.is_vertical() {
        task_rects_v(bar, theme, state)
    } else {
        let clock = clock_rect(bar, theme, text, state);
        task_rects(bar, theme, text, &state.tasks, clock)
    }
}

/// Okno pod punktem (dowolna krawędź).
pub fn task_at_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    if state.global_menu.is_some() {
        return None;
    }
    if position.is_vertical() {
        if p.x < bar.x() || p.x > bar.right() {
            return None;
        }
        task_rects_v(bar, theme, state)
            .iter()
            .position(|r| r.contains(p))
    } else {
        let clock = clock_rect(bar, theme, text, state);
        task_at(bar, theme, text, &state.tasks, clock, p)
    }
}

/// Pigułki przełączników (w pionie nie ma ich na pasku — panel ma wskaźniki).
pub fn toggle_rects_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Vec<Rect> {
    if position.is_vertical() {
        Vec::new()
    } else {
        toggle_rects(bar, theme, text, state)
    }
}

/// Chip wskaźników bezpieczeństwa (w pionie rysujemy je jako kropki pod zegarem).
pub fn security_chip_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Option<Rect> {
    if position.is_vertical() {
        None
    } else {
        let clock = clock_rect(bar, theme, text, state);
        security_chip_rect(bar, clock, theme, text, state)
    }
}

/// Rozmieszczenie tray’a (dowolna krawędź).
pub fn tray_layout_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> TrayLayout {
    if position.is_vertical() {
        tray_layout_v(bar, theme, state)
    } else {
        tray_layout(bar, theme, text, state)
    }
}

/// Ikona tray’a pod punktem (dowolna krawędź).
pub fn tray_at_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<TrayHit> {
    if position.is_vertical() {
        if p.x < bar.x() || p.x > bar.right() {
            return None;
        }
        tray_layout_v(bar, theme, state)
            .icons
            .iter()
            .find(|(r, _)| r.contains(p))
            .map(|(_, index)| TrayHit::Icon(*index))
            .or_else(|| {
                tray_layout_v(bar, theme, state)
                    .overflow
                    .filter(|r| r.contains(p))
                    .map(|_| TrayHit::Overflow)
            })
    } else {
        tray_at(bar, theme, text, state, p)
    }
}

// ── Popupy: kotwiczenie do właściwej krawędzi ───────────────────────────────

/// Umieszcza popup obok paska, wyrównany do `anchor`.
fn place_popup(
    bar: Rect,
    position: PanelPosition,
    anchor: Rect,
    width: f64,
    height: f64,
    margin: f64,
) -> Rect {
    match position {
        PanelPosition::Top => {
            let x = (anchor.center().x - width / 2.0).clamp(
                bar.x() + 8.0,
                (bar.right() - width - 8.0).max(bar.x() + 8.0),
            );
            Rect::from_xywh(x, bar.bottom() + margin, width, height)
        }
        PanelPosition::Bottom => {
            let x = (anchor.center().x - width / 2.0).clamp(
                bar.x() + 8.0,
                (bar.right() - width - 8.0).max(bar.x() + 8.0),
            );
            Rect::from_xywh(x, bar.y() - height - margin, width, height)
        }
        PanelPosition::Left => {
            let y = (anchor.center().y - height / 2.0).clamp(
                bar.y() + 8.0,
                (bar.bottom() - height - 8.0).max(bar.y() + 8.0),
            );
            Rect::from_xywh(bar.right() + margin, y, width, height)
        }
        PanelPosition::Right => {
            let y = (anchor.center().y - height / 2.0).clamp(
                bar.y() + 8.0,
                (bar.bottom() - height - 8.0).max(bar.y() + 8.0),
            );
            Rect::from_xywh(bar.x() - width - margin, y, width, height)
        }
    }
}

/// Odwraca popup policzony dla górnego paska, gdy pasek jest na dole.
fn flip_for_bottom(rect: Rect, bar: Rect, position: PanelPosition) -> Rect {
    if position == PanelPosition::Bottom {
        let margin = rect.y() - bar.bottom();
        Rect::from_xywh(
            rect.x(),
            bar.y() - rect.height() - margin,
            rect.width(),
            rect.height(),
        )
    } else {
        rect
    }
}

pub fn calendar_popup_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Rect {
    if position.is_vertical() {
        let anchor = clock_rect_v(bar, theme, text, state);
        place_popup(bar, position, anchor, CALENDAR_W, CALENDAR_H, 6.0)
    } else {
        flip_for_bottom(calendar_popup_rect(bar, theme), bar, position)
    }
}

pub fn wifi_popup_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Rect {
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::Network);
        place_popup(bar, position, anchor, 290.0, 270.0, 6.0)
    } else {
        flip_for_bottom(wifi_popup_rect(bar, theme, text, state), bar, position)
    }
}

pub fn volume_popup_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    sources: usize,
) -> Rect {
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::Volume);
        let h = 170.0 + sources as f64 * VOLUME_SOURCE_ROW_H;
        place_popup(bar, position, anchor, 300.0, h, 6.0)
    } else {
        flip_for_bottom(volume_popup_rect(bar, theme, sources), bar, position)
    }
}

pub fn notification_center_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    count: usize,
) -> Rect {
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::Notifications);
        let max_rows = ((NOTIFICATIONS_H - NOTIFY_HEADER_H - theme.spacing.md) / NOTIFY_ROW_H)
            .floor()
            .max(0.0) as usize;
        let visible = count.min(max_rows);
        let h = (NOTIFY_HEADER_H + visible as f64 * NOTIFY_ROW_H + theme.spacing.md)
            .clamp(NOTIFICATIONS_MIN_H, NOTIFICATIONS_H);
        place_popup(bar, position, anchor, NOTIFICATIONS_W, h, 6.0)
    } else {
        flip_for_bottom(notification_center_rect(bar, theme, count), bar, position)
    }
}

pub fn power_menu_rect_at(bar: Rect, position: PanelPosition, theme: &Theme, items: usize) -> Rect {
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::User);
        let h = items as f64 * POWER_ITEM_H + 12.0;
        place_popup(bar, position, anchor, POWER_MENU_W, h, 6.0)
    } else {
        flip_for_bottom(power_menu_rect(bar, theme, items), bar, position)
    }
}

pub fn session_menu_rect_at(bar: Rect, position: PanelPosition, theme: &Theme) -> Rect {
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::User);
        let h = crate::power::ITEM_COUNT as f64 * POWER_ITEM_H + 12.0;
        place_popup(bar, position, anchor, 210.0, h, 6.0)
    } else {
        flip_for_bottom(session_menu_rect(bar, theme), bar, position)
    }
}

pub fn task_menu_rect_at(
    anchor: Rect,
    bar: Rect,
    position: PanelPosition,
    items: usize,
    theme: &Theme,
) -> Rect {
    if position.is_vertical() {
        let h = items as f64 * TASK_MENU_ITEM_H + 12.0;
        place_popup(bar, position, anchor, 240.0, h, 4.0)
    } else {
        flip_for_bottom(task_menu_rect(anchor, bar, items, theme), bar, position)
    }
}

pub fn tray_menu_rect_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
) -> Rect {
    if position.is_vertical() {
        let layout = tray_layout_v(bar, theme, state);
        let Some(anchor) = layout
            .overflow
            .or_else(|| layout.icons.last().map(|(r, _)| *r))
        else {
            return Rect::ZERO;
        };
        let hidden = state.tray.len().saturating_sub(layout.hidden_from);
        let rows = hidden.min(8) as f64;
        place_popup(bar, position, anchor, 260.0, 12.0 + rows * TRAY_ROW_H, 6.0)
    } else {
        flip_for_bottom(tray_menu_rect(bar, theme, text, state), bar, position)
    }
}

pub fn tray_menu_hit_at(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    text: &dyn TextLayout,
    state: &PanelState,
    p: Point,
) -> Option<usize> {
    let rect = tray_menu_rect_at(bar, position, theme, text, state);
    if !rect.contains(p) {
        return None;
    }
    let hidden_from = tray_hidden_from(state.tray.len(), state.tray_labels);
    let hidden = state.tray.len().saturating_sub(hidden_from).min(8);
    let inner = Rect::from_xywh(
        rect.x() + 6.0,
        rect.y() + 6.0,
        rect.width() - 12.0,
        hidden as f64 * TRAY_ROW_H,
    );
    if !inner.contains(p) {
        return None;
    }
    let row = ((p.y - inner.y()) / TRAY_ROW_H).floor() as usize;
    (row < hidden).then_some(hidden_from + row)
}

pub fn tray_context_rect_at(
    anchor: Rect,
    position: PanelPosition,
    rows: &[TrayMenuRow],
    theme: &Theme,
) -> Rect {
    let pad = theme.spacing.sm;
    let h = 2.0 * pad + rows.iter().map(tray_menu_row_h).sum::<f64>();
    if position.is_vertical() {
        Rect::from_xywh(anchor.right() + 6.0, anchor.y(), TRAY_MENU_W, h)
    } else {
        tray_context_rect(anchor, rows, theme)
    }
}

#[cfg(test)]
mod panel_edge_tests {
    use super::*;
    use crate::network::Security;
    use libluna_render::{DrawCommand, Scene};

    #[test]
    fn bar_sits_on_the_chosen_edge() {
        let size = Size::new(1920.0, 1080.0);
        let top = bar_rect(size, THICKNESS, PanelPosition::Top);
        assert_eq!((top.x(), top.y()), (0.0, 0.0));
        assert_eq!(top.width(), 1920.0);
        let bottom = bar_rect(size, THICKNESS, PanelPosition::Bottom);
        assert_eq!(bottom.bottom(), 1080.0);
        let left = bar_rect(size, THICKNESS, PanelPosition::Left);
        assert_eq!(left.width(), THICKNESS);
        assert_eq!(left.height(), 1080.0);
        let right = bar_rect(size, THICKNESS, PanelPosition::Right);
        assert_eq!(right.right(), 1920.0);
    }

    #[test]
    fn content_leaves_room_for_the_bar() {
        let size = Size::new(1920.0, 1080.0);
        let top = content_rect(size, THICKNESS, PanelPosition::Top);
        assert_eq!(top.y(), THICKNESS);
        assert_eq!(top.height(), 1080.0 - THICKNESS);
        let bottom = content_rect(size, THICKNESS, PanelPosition::Bottom);
        assert_eq!(bottom.y(), 0.0);
        assert_eq!(bottom.bottom(), 1080.0 - THICKNESS);
        let left = content_rect(size, THICKNESS, PanelPosition::Left);
        assert_eq!(left.x(), THICKNESS);
        let right = content_rect(size, THICKNESS, PanelPosition::Right);
        assert_eq!(right.width(), 1920.0 - THICKNESS);
    }

    #[test]
    fn vertical_items_stay_inside_the_bar_and_do_not_overlap() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, THICKNESS, 1080.0);
        let mut st = PanelState::sample();
        st.workspaces = 4;
        st.tray = Vec::new();

        let burger = burger_rect_v(bar, &theme);
        let clock = clock_rect_v(bar, &theme, &text, &st);
        assert!(burger.y() >= bar.y());
        assert!(clock.y() >= burger.bottom());

        let indicators = indicator_rects_v(bar, &theme);
        for pair in indicators.windows(2) {
            assert!(pair[0].bottom() <= pair[1].y(), "wskaźniki nachodzą");
        }
        assert!(indicators[3].bottom() <= bar.bottom());
        assert!(indicators[0].x() >= bar.x());

        let dots = workspace_rects_v(bar, &theme, &st);
        assert_eq!(dots.len(), 4);
        assert!(dots.last().unwrap().bottom() <= indicators[0].y());
    }

    #[test]
    fn popups_open_away_from_the_edge() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let st = PanelState::sample();
        let size = Size::new(1920.0, 1080.0);

        let top = bar_rect(size, THICKNESS, PanelPosition::Top);
        let p = wifi_popup_rect_at(top, PanelPosition::Top, &theme, &text, &st);
        assert!(p.y() >= top.bottom());

        let bottom = bar_rect(size, THICKNESS, PanelPosition::Bottom);
        let p = wifi_popup_rect_at(bottom, PanelPosition::Bottom, &theme, &text, &st);
        assert!(p.bottom() <= bottom.y());

        let left = bar_rect(size, THICKNESS, PanelPosition::Left);
        let p = wifi_popup_rect_at(left, PanelPosition::Left, &theme, &text, &st);
        assert!(p.x() >= left.right());
        assert!(p.bottom() <= size.height);

        let right = bar_rect(size, THICKNESS, PanelPosition::Right);
        let p = wifi_popup_rect_at(right, PanelPosition::Right, &theme, &text, &st);
        assert!(p.right() <= right.x());
    }

    #[test]
    fn floating_bar_is_inset_from_the_screen_edge() {
        let size = Size::new(1920.0, 1080.0);
        let bar = floating_bar(size, THICKNESS, PanelPosition::Top);
        assert!(bar.x() > 0.0);
        assert!(bar.right() < size.width);
        assert!(bar.height() < THICKNESS);
    }

    #[test]
    fn tray_labels_widen_items_and_show_overflow_sooner() {
        let theme = Theme::dark();
        let text = TextEngine::system();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, THICKNESS);
        let mut state = PanelState::sample();
        state.tray = (0..3)
            .map(|i| TrayItem {
                service: format!(":1.{i}"),
                path: "/StatusNotifierItem".to_owned(),
                id: format!("app{i}"),
                title: format!("Application {i}"),
                status: TrayStatus::Active,
                icon: TrayIcon::None,
                menu: None,
            })
            .collect();

        state.tray_labels = false;
        let icons_only = tray_layout(bar, &theme, &text, &state);
        assert_eq!(icons_only.icons.len(), 3);
        assert!(icons_only.overflow.is_none());

        state.tray_labels = true;
        let labelled = tray_layout(bar, &theme, &text, &state);
        // Przy etykietach wchodzi tylko jedna ikona + overflow.
        assert_eq!(labelled.icons.len(), 1);
        assert!(labelled.overflow.is_some());
        assert!(labelled.icons[0].0.width() > TRAY_ICON);
    }

    fn tray_item(i: usize) -> TrayItem {
        TrayItem {
            service: format!(":1.{i}"),
            path: "/StatusNotifierItem".to_owned(),
            id: format!("app{i}"),
            title: format!("Application {i}"),
            status: TrayStatus::Active,
            icon: TrayIcon::None,
            menu: None,
        }
    }

    #[test]
    fn tray_never_overlaps_clock_on_narrow_bar() {
        let theme = Theme::light();
        let text = TextEngine::system();
        // Wąski pasek (VM/mały ekran) + etykiety = najgorszy przypadek.
        let bar = Rect::from_xywh(0.0, 0.0, 640.0, THICKNESS);
        let mut st = PanelState::sample();
        st.tray = (0..6).map(tray_item).collect();
        st.tray_labels = true;

        let clock = clock_rect(bar, &theme, &text, &st);
        let layout = tray_layout(bar, &theme, &text, &st);
        let mut rects: Vec<Rect> = layout.icons.iter().map(|(r, _)| *r).collect();
        if let Some(overflow) = layout.overflow {
            rects.push(overflow);
        }
        assert!(layout.overflow.is_some(), "nadmiar musi trafić do overflow");
        assert!(!rects.is_empty());
        for r in &rects {
            assert!(
                r.x() >= clock.right(),
                "tray ({}, {}) wchodzi na zegar ({}, {})",
                r.x(),
                r.right(),
                clock.x(),
                clock.right()
            );
        }
        // Tray nie może też zasłaniać kropek przestrzeni roboczych.
        if let Some(first_dot) = workspace_rects(bar, &theme, &text, &st).first() {
            for r in &rects {
                assert!(
                    r.right() <= first_dot.x(),
                    "tray ({}) wchodzi na kropki przestrzeni ({})",
                    r.right(),
                    first_dot.x()
                );
            }
        }
    }

    /// Długie SSID nie mogą wjeżdżać pod etykiety po prawej stronie popupu wi-fi.
    ///
    /// Long SSIDs must not run under the right-aligned labels of the Wi-Fi popup.
    #[test]
    fn wifi_popup_long_ssid_does_not_overlap_statuses() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let net = |ssid: &str, signal: u8| WifiNetwork {
            ssid: ssid.to_owned(),
            signal,
            security: Security::Wpa2,
            active: false,
            device: "dev".to_owned(),
            device_name: "wlan0".to_owned(),
            ap_path: "ap".to_owned(),
            frequency: 5220,
            known: false,
        };
        let networks = vec![
            net("Orange_Swiatlowod_A918", 84),
            net("FH_LG6121F_5G_A33E70", 70),
        ];
        let rect = Rect::from_xywh(20.0, 40.0, 300.0, 260.0);
        let mut scene = Scene::new();
        {
            let mut ctx = PaintCtx::new(&mut scene, &theme, &text);
            paint_wifi_popup(
                &mut ctx,
                rect,
                true,
                Some("FH_LG6121F_5G_A33E70_BARDZO_DLUGI"),
                &networks,
                &Hover::new(),
                &crate::i18n::new("en"),
            );
        }

        // Prostokąty napisów w przybliżeniu wiersza (linia bazowa `origin.y`).
        //
        // Bounding boxes of the text runs, approximated around the baseline.
        let runs: Vec<(f64, f64, f64, f64)> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Text(run) => {
                    let width = text.measure(&run.text, run.size, run.weight).width;
                    Some((
                        run.origin.x,
                        run.origin.y - run.size,
                        run.origin.x + width,
                        run.origin.y,
                    ))
                }
                _ => None,
            })
            .collect();
        assert!(runs.len() >= 3, "popup powinien mieć kilka napisów");

        for (i, a) in runs.iter().enumerate() {
            for b in runs.iter().skip(i + 1) {
                // Tylko napisy w tym samym wierszu (wspólna linia bazowa).
                //
                // Only labels sharing a baseline (same row).
                if (a.3 - b.3).abs() > 0.5 {
                    continue;
                }
                let overlap = a.2.min(b.2) - a.0.max(b.0);
                assert!(
                    overlap <= 0.5,
                    "napisy zachodzą na siebie o {overlap:.1} px: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn vertical_tray_never_overlaps_clock() {
        let theme = Theme::light();
        let text = TextEngine::system();
        // Krótki pionowy pasek + więcej ikon, niż się mieści.
        let bar = Rect::from_xywh(0.0, 0.0, 58.0, 280.0);
        let mut st = PanelState::sample();
        st.tray = (0..6).map(tray_item).collect();

        let clock = clock_rect_v(bar, &theme, &text, &st);
        let layout = tray_layout_v(bar, &theme, &st);
        let mut rects: Vec<Rect> = layout.icons.iter().map(|(r, _)| *r).collect();
        if let Some(overflow) = layout.overflow {
            rects.push(overflow);
        }
        assert!(layout.overflow.is_some(), "nadmiar musi trafić do overflow");
        assert!(!rects.is_empty());
        for r in &rects {
            assert!(
                r.y() >= clock.bottom(),
                "tray (y={}) wchodzi na zegar (bottom={})",
                r.y(),
                clock.bottom()
            );
        }
    }

    #[test]
    fn quick_slider_values_follow_the_x_axis_even_outside_the_track() {
        let theme = Theme::light();
        let rect = Rect::from_xywh(0.0, 0.0, 360.0, 560.0);
        let layout = quick_layout(rect, &theme);
        let below = layout.volume.center().y + 80.0;
        assert_eq!(
            quick_volume_value(rect, &theme, Point::new(layout.volume.x() - 30.0, below)),
            0
        );
        assert_eq!(
            quick_volume_value(
                rect,
                &theme,
                Point::new(layout.volume.right() + 30.0, below)
            ),
            100
        );
        let middle = quick_volume_value(rect, &theme, Point::new(layout.volume.center().x, below));
        assert!((45..=55).contains(&middle), "{middle}");
        assert_eq!(
            quick_brightness_value(rect, &theme, Point::new(layout.brightness.x(), below)),
            0
        );
    }

    #[test]
    fn volume_popup_level_tracks_x_outside_the_hit_rect() {
        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, THICKNESS);
        let rect = volume_popup_rect(bar, &theme, 0);
        assert_eq!(
            volume_popup_level(rect, &theme, Point::new(rect.x() - 50.0, 0.0)),
            0
        );
        assert_eq!(
            volume_popup_level(rect, &theme, Point::new(rect.right() + 50.0, 0.0)),
            100
        );
    }
}
