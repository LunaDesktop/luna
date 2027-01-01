//! Launcher w stylu spotlight: pole wyszukiwania, chipy kategorii, sekcje
//! aplikacji, ostatnich plików i szybkich akcji (kalkulator, URL, wyszukiwanie).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use libluna_core::style::weight;
use libluna_core::{IconTheme, PanelPosition, Point, Rect, Theme};
use libluna_i18n::LunaI18n;
use libluna_render::TextLayout;
use libluna_widgets::{
    frosted_bg, glass, paint_icon_themed, paint_panel_edge, Hover, IconName, PaintCtx, Surface,
};

use super::{
    default_i18n, ellipsize, ellipsize_left, icon_colors, paint_app_icon, paint_soft_glow,
    panel_icon, App, CARD_H, CARD_W, GRID_CELL_H, LIST_ROW_H,
};

/// Domyślna szerokość karty launchera.
pub const LAUNCHER_W: f64 = 820.0;
/// Domyślna wysokość karty launchera.
pub const LAUNCHER_H: f64 = 640.0;

pub(super) const GRID_COLS: usize = 5;

/// Widok launchera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LauncherView {
    /// Pionowa lista wierszy.
    #[default]
    List,
    /// Siatka kafelków.
    Grid,
    /// Pozioma karuzela kart.
    Carousel,
}

impl LauncherView {
    /// Wszystkie widoki w kolejności przełącznika.
    pub const ALL: [LauncherView; 3] = [
        LauncherView::List,
        LauncherView::Grid,
        LauncherView::Carousel,
    ];

    /// Etykieta w przełączniku.
    pub fn label(self, i18n: &LunaI18n) -> String {
        match self {
            LauncherView::List => i18n.tr("List").to_owned(),
            LauncherView::Grid => i18n.tr("Grid").to_owned(),
            LauncherView::Carousel => i18n.tr("Carousel").to_owned(),
        }
    }

    /// Ikona w przełączniku widoku (zamiast etykiety tekstowej).
    pub fn icon(self) -> IconName {
        match self {
            LauncherView::List => IconName::List,
            LauncherView::Grid => IconName::Grid,
            LauncherView::Carousel => IconName::Carousel,
        }
    }

    /// Następny widok (cyklicznie).
    pub fn next(self) -> Self {
        match self {
            LauncherView::List => LauncherView::Grid,
            LauncherView::Grid => LauncherView::Carousel,
            LauncherView::Carousel => LauncherView::List,
        }
    }
}

/// Kategoria chipów launchera (spotlight).
///
/// Dopasowanie idzie po kategoriach freedesktop z pliku `.desktop`
/// ([`App::categories`]) — a gdy ich brak, po zlokalizowanej [`App::category`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LauncherCategory {
    /// Tylko aplikacje przypięte (klucz din launchera).
    Favorites,
    /// Wszystkie aplikacje (bez filtra kategorii).
    #[default]
    All,
    Multimedia,
    Graphics,
    Tools,
    Internet,
    Office,
    Games,
    System,
    /// Aplikacje, które nie trafiły do żadnej z powyższych grup.
    Other,
}

impl LauncherCategory {
    /// Kolejność pozycji w bocznym pasku.
    pub const ALL: [LauncherCategory; 10] = [
        LauncherCategory::Favorites,
        LauncherCategory::All,
        LauncherCategory::Multimedia,
        LauncherCategory::Graphics,
        LauncherCategory::Tools,
        LauncherCategory::Internet,
        LauncherCategory::Office,
        LauncherCategory::Games,
        LauncherCategory::System,
        LauncherCategory::Other,
    ];

    /// Etykieta w języku interfejsu.
    pub fn label(self, i18n: &LunaI18n) -> String {
        match self {
            LauncherCategory::Favorites => i18n.tr("Favorites").to_owned(),
            LauncherCategory::All => i18n.tr("All").to_owned(),
            LauncherCategory::Multimedia => i18n.tr("Multimedia").to_owned(),
            LauncherCategory::Graphics => i18n.tr("Graphics").to_owned(),
            LauncherCategory::Tools => i18n.tr("Tools").to_owned(),
            LauncherCategory::Internet => i18n.tr("Internet").to_owned(),
            LauncherCategory::Office => i18n.tr("Office").to_owned(),
            LauncherCategory::Games => i18n.tr("Games").to_owned(),
            LauncherCategory::System => i18n.tr("System").to_owned(),
            LauncherCategory::Other => i18n.tr("Other").to_owned(),
        }
    }

    /// Ikona pozycji w bocznym pasku.
    pub fn icon(self) -> IconName {
        match self {
            LauncherCategory::Favorites => IconName::Star,
            LauncherCategory::All => IconName::Grid,
            LauncherCategory::Multimedia => IconName::Music,
            LauncherCategory::Graphics => IconName::Image,
            LauncherCategory::Tools => IconName::Sliders,
            LauncherCategory::Internet => IconName::Globe,
            LauncherCategory::Office => IconName::Document,
            LauncherCategory::Games => IconName::Game,
            LauncherCategory::System => IconName::Settings,
            LauncherCategory::Other => IconName::Archive,
        }
    }

    /// Czy aplikacja należy do tej kategorii.
    ///
    /// Sprawdzamy zarówno pełne kategorie freedesktop (`AudioVideo`, `WebBrowser`…),
    /// jak i pojedynczą kategorię wyświetlaną w widoku listy.
    pub fn matches(self, app: &App) -> bool {
        let hit = |needles: &[&str]| {
            app.categories
                .iter()
                .chain(std::iter::once(&app.category))
                .any(|c| {
                    let c = c.to_lowercase();
                    needles.iter().any(|n| c.contains(n))
                })
        };
        match self {
            LauncherCategory::All => true,
            // Ulubione sprawdza [`Launcher::is_pinned`] — tutaj nie mamy klucza.
            LauncherCategory::Favorites => true,
            LauncherCategory::Multimedia => hit(&[
                "audiovideo",
                "audio",
                "video",
                "player",
                "music",
                "multimedia",
            ]),
            LauncherCategory::Graphics => hit(&[
                "graphics",
                "photography",
                "2dgraphics",
                "vectorgraphics",
                "rastergraphics",
                "grafika",
            ]),
            LauncherCategory::Tools => hit(&[
                "utility",
                "texteditor",
                "development",
                "ide",
                "calculator",
                "filetools",
                "narz",
            ]),
            LauncherCategory::Internet => hit(&[
                "network",
                "webbrowser",
                "email",
                "chat",
                "instantmessaging",
                "feed",
                "filetransfer",
                "p2p",
            ]),
            LauncherCategory::Office => hit(&[
                "office",
                "spreadsheet",
                "wordprocessor",
                "presentation",
                "calendar",
                "projectmanagement",
                "biuro",
            ]),
            LauncherCategory::Games => hit(&["game", "gry"]),
            LauncherCategory::System => hit(&[
                "system",
                "settings",
                "packagemanager",
                "monitor",
                "security",
                "filemanager",
                "terminal",
            ]),
            LauncherCategory::Other => !LauncherCategory::ALL.iter().any(|c| {
                !matches!(
                    c,
                    LauncherCategory::Favorites | LauncherCategory::All | LauncherCategory::Other
                ) && c.matches(app)
            }),
        }
    }
}

/// Short TTL for cached search entries when a non-empty query includes
/// `recent_files::search` (avoids re-parsing `recently-used.xbel` on every pointer move).
const SEARCH_CACHE_TTL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChipsCacheKey {
    apps_fp: u64,
    pinned_fp: u64,
}

#[derive(Debug, Clone)]
pub(super) struct ChipsCache {
    key: ChipsCacheKey,
    chips: Rc<Vec<LauncherCategory>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EntriesCacheKey {
    apps_fp: u64,
    pinned_fp: u64,
    recent_fp: u64,
    category: LauncherCategory,
    search: String,
    lang: String,
}

#[derive(Debug, Clone)]
pub(super) struct EntriesCache {
    key: EntriesCacheKey,
    at: Instant,
    entries: Rc<Vec<LauncherEntry>>,
}

fn apps_fingerprint(apps: &[App]) -> u64 {
    let mut h = DefaultHasher::new();
    apps.len().hash(&mut h);
    (apps.as_ptr() as usize).hash(&mut h);
    for app in apps {
        app.name.hash(&mut h);
        app.category.hash(&mut h);
        app.exec.hash(&mut h);
    }
    h.finish()
}

fn str_list_fingerprint(items: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    items.hash(&mut h);
    h.finish()
}

/// Stan launchera: zapytanie, kategoria, zaznaczenie, przewinięcie i przypięcia.
#[derive(Debug, Clone)]
pub struct Launcher {
    /// Instancja tłumaczeń należąca do launchera (nie do biblioteki).
    pub(super) i18n: Rc<RefCell<LunaI18n>>,
    pub view: LauncherView,
    pub carousel: usize,
    pub selected: Option<usize>,
    pub scroll: f64,
    /// Fraza wyszukiwania aplikacji.
    pub search: String,
    /// Wybrana kategoria bocznego paska.
    pub category: LauncherCategory,
    /// Czy kursor pola wyszukiwania jest widoczny w tej klatce (miganie).
    pub caret_visible: bool,
    /// Pozycja pod kursorem — indeks w liście [`Launcher::entries`].
    ///
    /// Hovered entry index (see [`Launcher::entries`]).
    pub hover: Option<usize>,
    /// Klucze aplikacji przypiętych do góry listy (w kolejności przypinania).
    pub pinned: Vec<String>,
    /// Klucze ostatnio uruchomionych aplikacji (najnowsza pierwsza).
    pub recent: Vec<String>,
    /// Cache chipów kategorii (eliminuje skanowanie `apps` kilka razy na klatkę).
    pub(super) chips_cache: RefCell<Option<ChipsCache>>,
    /// Cache listy wyników (eliminuje powtórne filtrowanie i odczyt XBEL w jednej klatce).
    pub(super) entries_cache: RefCell<Option<EntriesCache>>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self::with_i18n(default_i18n())
    }
}

impl Launcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Launcher z własną instancją i18n — powłoka przekazuje swoją instancję.
    pub fn with_i18n(i18n: Rc<RefCell<LunaI18n>>) -> Self {
        Self {
            i18n,
            view: LauncherView::default(),
            carousel: 0,
            selected: None,
            scroll: 0.0,
            search: String::new(),
            category: LauncherCategory::default(),
            caret_visible: false,
            hover: None,
            pinned: Vec::new(),
            recent: Vec::new(),
            chips_cache: RefCell::new(None),
            entries_cache: RefCell::new(None),
        }
    }

    /// Instancja tłumaczeń launchera.
    pub fn i18n(&self) -> &Rc<RefCell<LunaI18n>> {
        &self.i18n
    }

    /// Tłumaczy klucz w instancji i18n launchera.
    pub fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_owned()
    }

    /// Tłumaczy klucz z podstawieniem `{argumentów}`.
    pub fn tr_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.borrow().tr_args(key, args)
    }

    /// Ile ostatnio używanych aplikacji pamiętamy.
    pub const RECENT_LIMIT: usize = 8;

    /// Ile aplikacji trafia do sekcji „Często używane”.
    ///
    /// How many apps the launcher lists as frequently used.
    pub const FREQUENT_LIMIT: usize = 5;

    /// Aplikacje do sekcji „Często używane”: przypięte, potem ostatnio
    /// uruchamiane — wyłącznie te widoczne po filtrze kategorii.
    ///
    /// Apps for the “Frequently used” section: pinned first, then recently
    /// launched, limited to the currently visible set.
    fn frequent_indices(&self, apps: &[App], visible: &[usize]) -> Vec<usize> {
        let mut seen = vec![false; apps.len()];
        let mut out = Vec::new();
        for key in self.pinned.iter().chain(self.recent.iter()) {
            if out.len() >= Self::FREQUENT_LIMIT {
                break;
            }
            let Some(index) = apps.iter().position(|app| &app.key() == key) else {
                continue;
            };
            if !seen[index] && visible.contains(&index) {
                seen[index] = true;
                out.push(index);
            }
        }
        out
    }

    /// Indeksy aplikacji po filtrze tekstowym: przypięte, potem ostatnio
    /// używane, a na końcu reszta w kolejności z `apps`.
    ///
    /// Indices into `apps` after the text filter, with pinned/recent first.
    fn filter_indices(&self, apps: &[App]) -> Vec<usize> {
        let q = self.search.trim().to_lowercase();
        let hit = |a: &App| {
            q.is_empty()
                || a.name.to_lowercase().contains(&q)
                || a.description
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&q)
                || a.category.to_lowercase().contains(&q)
                || a.exec.as_deref().unwrap_or("").to_lowercase().contains(&q)
        };
        // Klucze liczymy raz na aplikację — launcher woła tę funkcję co klatkę.
        let keys: Vec<String> = apps.iter().map(App::key).collect();
        let mut used = vec![false; apps.len()];
        let mut out: Vec<usize> = Vec::with_capacity(apps.len());

        let mut take = |key: &str, out: &mut Vec<usize>| {
            if let Some(i) = keys.iter().position(|k| k == key) {
                if !used[i] && hit(&apps[i]) {
                    used[i] = true;
                    out.push(i);
                }
            }
        };
        for key in &self.pinned {
            take(key, &mut out);
        }
        for key in &self.recent {
            take(key, &mut out);
        }
        for (i, app) in apps.iter().enumerate() {
            if !used[i] && hit(app) {
                out.push(i);
            }
        }
        out
    }

    /// Filtruje aplikacje (referencje) — kontrakt używany przez starsze widoki.
    ///
    /// Filters apps into references; kept for the legacy view helpers.
    pub fn filter_apps<'a>(&self, apps: &'a [App]) -> Vec<&'a App> {
        self.filter_indices(apps)
            .into_iter()
            .map(|index| &apps[index])
            .collect()
    }

    /// Czy aplikacja jest przypięta do góry listy.
    pub fn is_pinned(&self, app: &App) -> bool {
        self.pinned.contains(&app.key())
    }

    /// Zcache'owane chipy kategorii (współdzielone przez `Rc` bez alokacji na klatkę).
    pub fn chips_cached(&self, apps: &[App]) -> Rc<Vec<LauncherCategory>> {
        let key = ChipsCacheKey {
            apps_fp: apps_fingerprint(apps),
            pinned_fp: str_list_fingerprint(&self.pinned),
        };
        if let Some(cached) = self.chips_cache.borrow().as_ref() {
            if cached.key == key {
                return Rc::clone(&cached.chips);
            }
        }
        let mut out = Vec::new();
        if apps.iter().any(|app| self.is_pinned(app)) {
            out.push(LauncherCategory::Favorites);
        }
        out.push(LauncherCategory::All);
        for category in LauncherCategory::ALL {
            if matches!(
                category,
                LauncherCategory::Favorites | LauncherCategory::All
            ) {
                continue;
            }
            if apps.iter().any(|app| category.matches(app)) {
                out.push(category);
            }
        }
        let shared = Rc::new(out);
        *self.chips_cache.borrow_mut() = Some(ChipsCache {
            key,
            chips: Rc::clone(&shared),
        });
        shared
    }

    /// Chipy kategorii, które mają co najmniej jedną aplikację.
    ///
    /// Pusta kategoria nie pojawia się w pasku — chipy generują się z listy
    /// zainstalowanych aplikacji. „Wszystkie” jest zawsze widoczne, a
    /// „Ulubione” tylko wtedy, gdy istnieje choć jedna przypięta aplikacja.
    ///
    /// Chips that actually contain at least one app. Empty categories are not
    /// shown; “All” is always present and “Favorites” only when something is
    /// pinned.
    pub fn chips(&self, apps: &[App]) -> Vec<LauncherCategory> {
        (*self.chips_cached(apps)).clone()
    }

    /// Indeksy aplikacji widocznych w launcherze (filtr tekstowy + kategoria).
    ///
    /// A single source of truth for painting, hit-testing and keyboard nav.
    pub fn visible_indices(&self, apps: &[App]) -> Vec<usize> {
        self.filter_indices(apps)
            .into_iter()
            .filter(|&index| match self.category {
                LauncherCategory::All => true,
                LauncherCategory::Favorites => self.is_pinned(&apps[index]),
                category => category.matches(&apps[index]),
            })
            .collect()
    }

    /// Aplikacje widoczne w launcherze (referencje).
    ///
    /// Visible apps as references.
    pub fn visible_apps<'a>(&self, apps: &'a [App]) -> Vec<&'a App> {
        self.visible_indices(apps)
            .into_iter()
            .map(|index| &apps[index])
            .collect()
    }

    /// Zcache'owana lista wyników: eliminuje powtórne filtrowanie, sortowanie i
    /// odczyt `recently-used.xbel` przy każdym ruchu kursora w tej samej klatce.
    pub fn entries_cached(&self, apps: &[App]) -> Rc<Vec<LauncherEntry>> {
        let lang = self.i18n.borrow().language_code().to_owned();
        let key = EntriesCacheKey {
            apps_fp: apps_fingerprint(apps),
            pinned_fp: str_list_fingerprint(&self.pinned),
            recent_fp: str_list_fingerprint(&self.recent),
            category: self.category,
            search: self.search.clone(),
            lang,
        };
        let has_query = !key.search.trim().is_empty();
        if let Some(cached) = self.entries_cache.borrow().as_ref() {
            if cached.key == key && (!has_query || cached.at.elapsed() < SEARCH_CACHE_TTL) {
                return Rc::clone(&cached.entries);
            }
        }
        let entries = Rc::new(self.compute_entries(apps));
        *self.entries_cache.borrow_mut() = Some(EntriesCache {
            key,
            at: Instant::now(),
            entries: Rc::clone(&entries),
        });
        entries
    }

    /// Buduje pełną listę wyników: akcje, aplikacje i pliki z sekcjami.
    ///
    /// Builds the full result list: quick actions, apps and files with sections.
    pub fn entries(&self, apps: &[App]) -> Vec<LauncherEntry> {
        (*self.entries_cached(apps)).clone()
    }

    fn compute_entries(&self, apps: &[App]) -> Vec<LauncherEntry> {
        use crate::launcher_search::{detect, web_search, QuickAction};
        let mut out = Vec::new();
        let query = self.search.trim();
        let visible = self.visible_indices(apps);

        if query.is_empty() {
            // Pusty widok: najpierw „Często używane”, potem wszystkie aplikacje.
            // Ostatnie pliki pokazujemy tylko, gdy użytkownik czegoś szuka.
            //
            // Empty view: “Frequently used” first, then all apps. Recent files
            // only appear once the user actually types a query.
            if visible.is_empty() {
                return out;
            }
            let frequent = self.frequent_indices(apps, &visible);
            let mut used = vec![false; apps.len()];
            for index in &frequent {
                used[*index] = true;
            }
            if !frequent.is_empty() {
                out.push(LauncherEntry::Section(self.tr("Frequently used")));
                out.extend(
                    frequent
                        .iter()
                        .copied()
                        .map(|index| LauncherEntry::App { index }),
                );
            }
            let rest: Vec<usize> = visible.into_iter().filter(|index| !used[*index]).collect();
            if !rest.is_empty() {
                out.push(LauncherEntry::Section(if frequent.is_empty() {
                    self.tr("Applications")
                } else {
                    self.tr("All applications")
                }));
                out.extend(rest.into_iter().map(|index| LauncherEntry::App { index }));
            }
            return out;
        }

        if let Some(action) = detect(query) {
            out.push(match action {
                QuickAction::Calculator { expression, result } => {
                    LauncherEntry::Calculator { expression, result }
                }
                QuickAction::OpenUrl { url } => LauncherEntry::OpenUrl { url },
                QuickAction::SearchWeb { query, url } => LauncherEntry::SearchWeb { query, url },
            });
        }
        if !visible.is_empty() {
            out.push(LauncherEntry::Section(self.tr("Applications")));
            out.extend(
                visible
                    .into_iter()
                    .map(|index| LauncherEntry::App { index }),
            );
        }
        let files = crate::recent_files::search(query, 6);
        if !files.is_empty() {
            out.push(LauncherEntry::Section(self.tr("Files")));
            out.extend(files.into_iter().map(file_entry));
        }
        if let Some(QuickAction::SearchWeb { query, url }) = web_search(query) {
            out.push(LauncherEntry::SearchWeb { query, url });
        }
        out
    }

    /// Indeks zaznaczonej pozycji, pomijając nagłówki sekcji.
    ///
    /// Selected entry index, skipping section headers.
    pub fn selected_entry_index(&self, entries: &[LauncherEntry]) -> Option<usize> {
        if entries.is_empty() {
            return None;
        }
        let start = self.selected.unwrap_or(0).min(entries.len() - 1);
        (start..entries.len())
            .chain(0..start)
            .find(|&index| entries[index].is_selectable())
    }

    /// Przesuwa zaznaczenie po wynikach (pomija nagłówki sekcji).
    ///
    /// Moves the selection through results, skipping section headers.
    pub fn navigate_entries(&mut self, entries: &[LauncherEntry], delta: isize) {
        let selectable: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_selectable())
            .map(|(index, _)| index)
            .collect();
        if selectable.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected_entry_index(entries);
        let position = current
            .and_then(|current| selectable.iter().position(|index| *index == current))
            .unwrap_or(0);
        let next = (position as isize + delta).rem_euclid(selectable.len() as isize) as usize;
        self.selected = Some(selectable[next]);
        self.hover = None;
    }

    /// Przełącza kategorię na kolejną/poprzednią z paska chipów.
    ///
    /// Cycles the category chips left/right.
    pub fn cycle_category(&mut self, apps: &[App], delta: isize) {
        let chips = self.chips(apps);
        let position = chips
            .iter()
            .position(|category| *category == self.category)
            .unwrap_or(1);
        let next = (position as isize + delta).rem_euclid(chips.len() as isize) as usize;
        self.category = chips[next];
        self.scroll = 0.0;
        self.selected = Some(0);
        self.hover = None;
    }

    /// Przypina lub odpina aplikację. Zwraca `true`, gdy po zmianie jest przypięta.
    pub fn toggle_pin(&mut self, app: &App) -> bool {
        let key = app.key();
        if let Some(i) = self.pinned.iter().position(|k| k == &key) {
            self.pinned.remove(i);
            false
        } else {
            self.pinned.push(key);
            true
        }
    }

    /// Zapisuje uruchomienie aplikacji na początku listy „ostatnio używane”.
    pub fn remember_used(&mut self, app: &App) {
        let key = app.key();
        self.recent.retain(|k| k != &key);
        self.recent.insert(0, key);
        self.recent.truncate(Self::RECENT_LIMIT);
    }

    /// Przełącza na kolejny widok.
    pub fn next_view(&mut self) {
        self.view = self.view.next();
    }

    /// Bieżący indeks zaznaczenia (domyślnie 0, o ile są pozycje).
    pub fn selected_index(&self, count: usize) -> Option<usize> {
        if count == 0 {
            None
        } else {
            Some(self.selected.unwrap_or(0).min(count - 1))
        }
    }

    /// Przesuwa zaznaczenie o krok (`dx`, `dy`) zależnie od widoku.
    ///
    /// W siatce `dx`/`dy` to ruch odpowiednio w kolumnie/wierszu; w liście
    /// i karuzeli używany jest tylko jeden z nich (`dy`/`dx`).
    pub fn navigate(&mut self, count: usize, dx: i64, dy: i64) {
        if count == 0 {
            return;
        }
        let n = count as i64;
        let cur = self.selected.unwrap_or(0).min(count - 1) as i64;
        let next = match self.view {
            LauncherView::Grid => {
                let cols = GRID_COLS as i64;
                let rows = (n + cols - 1) / cols;
                let col = (cur % cols + dx).clamp(0, cols - 1);
                let row = (cur / cols + dy).clamp(0, rows - 1);
                (row * cols + col).min(n - 1)
            }
            _ => (cur + dx + dy).rem_euclid(n),
        };
        self.selected = Some(next as usize);
        if self.view == LauncherView::Carousel {
            self.carousel = next as usize;
        }
    }

    /// Przewija zawartość listy/siatki o `notches` ząbków kółka myszy.
    ///
    /// `notches` jest w „ząbkach” — **dodatnie = w dół** (dalej w treści / w stronę
    /// końca listy), ujemne = w górę. `px_per_notch` mówi, ile pikseli przypada na
    /// jeden ząbek. Wynik jest ograniczony do `[0, max]`.
    pub fn scroll_by_notches(&mut self, notches: f64, px_per_notch: f64, max: f64) {
        if !notches.is_finite() || notches == 0.0 {
            return;
        }
        self.scroll = (self.scroll + notches * px_per_notch).clamp(0.0, max.max(0.0));
    }

    /// Czyści frazę wyszukiwania i wraca do początku listy.
    ///
    /// Używane przez przycisk „×” w polu wyszukiwania oraz przy zamykaniu
    /// launchera — nowe otwarcie ma zawsze pokazywać pełną listę.
    pub fn clear_search(&mut self) {
        self.search.clear();
        self.scroll = 0.0;
        self.selected = Some(0);
        self.hover = None;
    }
}

/// One row in the launcher: a section header, app, file or quick action.
///
/// Jedna pozycja launchera: nagłówek sekcji, aplikacja, plik albo szybka akcja.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherEntry {
    /// Section header (not selectable).
    ///
    /// Nagłówek sekcji (nie da się go zaznaczyć).
    Section(String),
    /// Index into the full `apps` slice.
    ///
    /// Indeks w pełnej liście `apps`.
    App {
        index: usize,
    },
    File {
        path: std::path::PathBuf,
        name: String,
        dir: String,
    },
    Calculator {
        expression: String,
        result: String,
    },
    OpenUrl {
        url: String,
    },
    SearchWeb {
        query: String,
        url: String,
    },
}

impl LauncherEntry {
    /// Whether the user can select/activate this row.
    ///
    /// Czy pozycję można zaznaczyć i uruchomić.
    pub fn is_selectable(&self) -> bool {
        !matches!(self, LauncherEntry::Section(_))
    }
}

fn file_entry(file: crate::recent_files::RecentFile) -> LauncherEntry {
    LauncherEntry::File {
        path: file.path,
        name: file.name,
        dir: file.dir,
    }
}

/// Rozmieszczenie elementów launchera.
#[derive(Debug, Clone)]
pub struct LauncherRects {
    /// Górny pasek: marka „Luna”, przełącznik widoków i zasilanie.
    pub sidebar: Rect,
    /// Poziomy dock kategorii (kolejność [`LauncherCategory::ALL`]).
    pub categories: [(LauncherCategory, Rect); 10],
    /// Przyciski zasilania w górnym pasku: „Wyłącz” i „Wyloguj”.
    pub power: [Rect; 2],
    pub header: Rect,
    pub search: Rect,
    /// Przycisk „×” czyszczący frazę (po prawej w polu wyszukiwania).
    pub search_clear: Rect,
    /// Całe segmentowe przełączniki widoku.
    pub switcher: Rect,
    /// Trzy przyciski widoku (kolejność jak [`LauncherView::ALL`]).
    pub views: [Rect; 3],
    /// Obszar na zawartość (lista/siatka/karuzela).
    pub content: Rect,
    /// Pas u dołu: podpowiedzi klawiatury albo wskaźnik karuzeli.
    pub footer: Rect,
}

/// Liczy rozmieszczenie launchera w obszarze `area`.
///
/// Gdy `chips` jest puste (np. podczas wpisywania frazy wyszukiwania), pasek
/// kategorii znika, a lista wyników zyskuje dodatkowe miejsce w pionie.
pub fn launcher_rects(
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    chips: &[LauncherCategory],
    i18n: &LunaI18n,
) -> LauncherRects {
    let pad = 14.0;
    let inner_x = area.x() + pad;
    let inner_w = (area.width() - 2.0 * pad).max(0.0);

    // ── Pole wyszukiwania na górze karty (styl spotlight).
    let search = launcher_search_rect(area);
    let search_clear = launcher_search_clear_rect(area);

    // ── Chipy kategorii: zawijany poziomy pasek (ukrywany przy aktywnej frazie).
    let mut categories = [(LauncherCategory::All, Rect::ZERO); 10];
    let content_y = if chips.is_empty() {
        search.bottom() + 10.0
    } else {
        let chip_h = 34.0;
        let chip_gap = 8.0;
        let mut x = inner_x;
        let mut y = search.bottom() + 10.0;
        let cap = theme.typography.caption.size;
        let right = area.right() - pad;
        for category in chips {
            let label = category.label(i18n);
            let width = (text.measure(&label, cap, weight::MEDIUM).width + 46.0).max(92.0);
            if x + width > right && x > inner_x {
                x = inner_x;
                y += chip_h + chip_gap;
            }
            if let Some(index) = LauncherCategory::ALL
                .iter()
                .position(|candidate| candidate == category)
            {
                categories[index] = (*category, Rect::from_xywh(x, y, width, chip_h));
            }
            x += width + chip_gap;
        }
        y + chip_h + 8.0
    };

    // Bez dolnego pasa podpowiedzi — lista wyników zajmuje całą wysokość karty.
    let footer = Rect::from_xywh(inner_x, area.bottom() - pad, inner_w, 0.0);
    let content = Rect::from_xywh(
        inner_x,
        content_y,
        inner_w,
        (area.bottom() - pad - content_y).max(0.0),
    );

    LauncherRects {
        sidebar: Rect::ZERO,
        categories,
        power: [Rect::ZERO; 2],
        header: Rect::ZERO,
        search,
        search_clear,
        switcher: Rect::ZERO,
        views: [Rect::ZERO; 3],
        content,
        footer,
    }
}

/// Pole wyszukiwania wewnątrz karty launchera.
///
/// The launcher card's search field (independent of the chip layout).
pub fn launcher_search_rect(area: Rect) -> Rect {
    let pad = 14.0;
    Rect::from_xywh(
        area.x() + pad,
        area.y() + pad,
        (area.width() - 2.0 * pad).max(0.0),
        46.0,
    )
}

/// Przycisk czyszczenia frazy wewnątrz pola wyszukiwania.
///
/// The clear button inside the search field.
pub(super) fn launcher_search_clear_rect(area: Rect) -> Rect {
    let search = launcher_search_rect(area);
    let size = 26.0;
    Rect::from_xywh(
        search.right() - 10.0 - size,
        search.center().y - size / 2.0,
        size,
        size,
    )
}

/// Trafienie w boczny pasek launchera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherSidebarHit {
    /// Wybór kategorii.
    Category(LauncherCategory),
    /// „Wyłącz” (zamknij system).
    PowerOff,
    /// „Wyloguj” (zakończ sesję).
    Logout,
}

/// Co znajduje się pod punktem `p` w bocznym pasku launchera.
pub fn launcher_sidebar_at(
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    chips: &[LauncherCategory],
    p: Point,
    i18n: &LunaI18n,
) -> Option<LauncherSidebarHit> {
    let r = launcher_rects(area, theme, text, chips, i18n);
    if let Some((category, _)) = r
        .categories
        .iter()
        .find(|(_, rect)| rect.contains(p))
        .copied()
    {
        return Some(LauncherSidebarHit::Category(category));
    }
    if r.power[0].contains(p) {
        return Some(LauncherSidebarHit::PowerOff);
    }
    if r.power[1].contains(p) {
        return Some(LauncherSidebarHit::Logout);
    }
    None
}

/// Widok odpowiadający kliknięciu w przełącznik (jeśli trafiono).
pub fn launcher_view_at(
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    chips: &[LauncherCategory],
    p: Point,
    i18n: &LunaI18n,
) -> Option<LauncherView> {
    let r = launcher_rects(area, theme, text, chips, i18n);
    r.views
        .iter()
        .position(|v| v.contains(p))
        .map(|i| LauncherView::ALL[i])
}

/// Czy punkt `p` trafia w przycisk czyszczenia frazy („×”).
///
/// Wołający sprawdza dodatkowo, czy fraza nie jest pusta — przycisku nie ma,
/// gdy nie ma czego czyścić.
pub fn launcher_search_clear_at(area: Rect, p: Point) -> bool {
    launcher_search_clear_rect(area).contains(p)
}

// ── Geometria spotlightowej listy wyników ──

/// Height of a normal result row.
const ENTRY_ROW_H: f64 = 56.0;
/// Height of a section header.
const ENTRY_SECTION_H: f64 = 28.0;
/// Vertical gap after a row.
const ENTRY_GAP: f64 = 4.0;
/// Smaller gap after a section header.
const ENTRY_SECTION_GAP: f64 = 2.0;

pub(super) fn entry_height(entry: &LauncherEntry) -> f64 {
    match entry {
        LauncherEntry::Section(_) => ENTRY_SECTION_H,
        _ => ENTRY_ROW_H,
    }
}

pub(super) fn entry_gap(entry: &LauncherEntry) -> f64 {
    match entry {
        LauncherEntry::Section(_) => ENTRY_SECTION_GAP,
        _ => ENTRY_GAP,
    }
}

/// Total height of all rows including gaps.
fn entries_height(entries: &[LauncherEntry]) -> f64 {
    let mut total = 0.0;
    for (index, entry) in entries.iter().enumerate() {
        total += entry_height(entry);
        if index + 1 < entries.len() {
            total += entry_gap(entry);
        }
    }
    total
}

/// Top of row `index` relative to the content origin (before scrolling).
pub(super) fn entry_top(entries: &[LauncherEntry], index: usize) -> f64 {
    let mut y = 0.0;
    for (current, entry) in entries.iter().enumerate() {
        if current == index {
            return y;
        }
        y += entry_height(entry) + entry_gap(entry);
    }
    y
}

/// Obszar wyników (pod dynamicznymi chipami kategorii).
///
/// The results area below the dynamic category chips.
fn launcher_content(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
) -> Rect {
    let searching = !launcher.search.trim().is_empty();
    let chips = if searching {
        None
    } else {
        Some(launcher.chips_cached(apps))
    };
    let i18n = launcher.i18n.borrow();
    launcher_rects(area, theme, text, chips.as_deref().map_or(&[], Vec::as_slice), &i18n).content
}

/// Result row under `p` (sections are not selectable).
///
/// Wiersz wyniku pod `p` (nagłówków sekcji nie da się zaznaczyć).
pub fn launcher_entry_at(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    p: Point,
) -> Option<usize> {
    let entries = launcher.entries_cached(apps);
    let content = launcher_content(apps, launcher, area, theme, text);
    if !content.contains(p) {
        return None;
    }
    let mut y = content.y() - launcher.scroll;
    for (index, entry) in entries.iter().enumerate() {
        let rect = Rect::from_xywh(content.x(), y, content.width(), entry_height(entry));
        if entry.is_selectable() && rect.contains(p) {
            return Some(index);
        }
        y += entry_height(entry) + entry_gap(entry);
    }
    None
}

/// Screen rect of result row `index` (for the app context menu anchor).
///
/// Prostokąt wiersza wyniku `index` (kotwica menu kontekstowego aplikacji).
pub fn launcher_entry_rect(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    index: usize,
) -> Option<Rect> {
    let entries = launcher.entries_cached(apps);
    entries.get(index)?;
    let content = launcher_content(apps, launcher, area, theme, text);
    let top = entry_top(&entries, index);
    Some(Rect::from_xywh(
        content.x(),
        content.y() + top - launcher.scroll,
        content.width(),
        entry_height(&entries[index]),
    ))
}

/// Indeks aplikacji pod punktem `p` (wg aktualnego widoku).
pub fn launcher_app_at(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    p: Point,
) -> Option<usize> {
    let filtered = launcher.visible_apps(apps);
    let content = launcher_content(apps, launcher, area, theme, text);
    let sy = launcher.scroll;
    let filtered_idx = match launcher.view {
        LauncherView::Grid => (0..filtered.len()).find(|&i| {
            let t = grid_tile(content, i);
            Rect::from_xywh(t.x(), t.y() - sy, t.width(), t.height()).contains(p)
        }),
        LauncherView::List => (0..filtered.len()).find(|&i| {
            let t = list_row(content, i);
            Rect::from_xywh(t.x(), t.y() - sy, t.width(), t.height()).contains(p)
        }),
        LauncherView::Carousel => {
            (0..filtered.len()).find(|&i| carousel_card(content, i, launcher.carousel).contains(p))
        }
    }?;
    let target_app = filtered[filtered_idx];
    apps.iter().position(|a| std::ptr::eq(a, target_app))
}

/// Prostokąt kafla aplikacji o indeksie `index` w `apps` (po filtrze launchera).
///
/// Służy do zakotwiczenia menu kontekstowego (PPM) przy właściwym kaflu —
/// także po przewinięciu listy i w widoku karuzeli.
pub fn launcher_app_rect(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    index: usize,
) -> Option<Rect> {
    let target = apps.get(index)?;
    let filtered = launcher.visible_apps(apps);
    let pos = filtered.iter().position(|app| std::ptr::eq(*app, target))?;
    let content = launcher_content(apps, launcher, area, theme, text);
    let sy = launcher.scroll;
    let tile = match launcher.view {
        LauncherView::Grid => grid_tile(content, pos),
        LauncherView::List => list_row(content, pos),
        LauncherView::Carousel => carousel_card(content, pos, launcher.carousel),
    };
    Some(Rect::from_xywh(
        tile.x(),
        tile.y() - sy,
        tile.width(),
        tile.height(),
    ))
}

fn grid_tile(content: Rect, i: usize) -> Rect {
    let gap = 12.0;
    let cell_w = (content.width() - gap * (GRID_COLS as f64 - 1.0)) / GRID_COLS as f64;
    let c = (i % GRID_COLS) as f64;
    let r = (i / GRID_COLS) as f64;
    Rect::from_xywh(
        content.x() + c * (cell_w + gap),
        content.y() + r * (GRID_CELL_H + gap),
        cell_w,
        GRID_CELL_H,
    )
}

fn list_row(content: Rect, i: usize) -> Rect {
    let gap = 8.0;
    Rect::from_xywh(
        content.x(),
        content.y() + i as f64 * (LIST_ROW_H + gap),
        content.width(),
        LIST_ROW_H,
    )
}

fn carousel_card(content: Rect, i: usize, selected: usize) -> Rect {
    let gap = 16.0;
    let x = content.center().x - CARD_W / 2.0 + (i as f64 - selected as f64) * (CARD_W + gap);
    Rect::from_xywh(
        x,
        content.y() + (content.height() - CARD_H) / 2.0,
        CARD_W,
        CARD_H,
    )
}

/// Maksymalne pionowe przewinięcie dla danego widoku.
pub fn launcher_scroll_max(
    apps: &[App],
    launcher: &Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
) -> f64 {
    let entries = launcher.entries_cached(apps);
    let content = launcher_content(apps, launcher, area, theme, text);
    (entries_height(&entries) - content.height()).max(0.0)
}

/// Dopasowuje przewinięcie tak, aby zaznaczona pozycja była widoczna.
pub fn ensure_selection_visible(
    apps: &[App],
    launcher: &mut Launcher,
    area: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
) {
    let entries = launcher.entries_cached(apps);
    let Some(index) = launcher.selected_entry_index(&entries) else {
        return;
    };
    let content = launcher_content(apps, launcher, area, theme, text);
    let top = entry_top(&entries, index);
    let bottom = top + entry_height(&entries[index]);
    let view_h = content.height();
    if top < launcher.scroll {
        launcher.scroll = top;
    } else if bottom > launcher.scroll + view_h {
        launcher.scroll = bottom - view_h;
    }
    let max = launcher_scroll_max(apps, launcher, area, theme, text);
    launcher.scroll = launcher.scroll.clamp(0.0, max);
}

/// Spotlight launcher: search field, category chips, result sections and footer.
///
/// Launcher w stylu spotlight: pole wyszukiwania, chipy kategorii, sekcje
/// wyników i stopka.
pub fn paint_launcher(
    apps: &[App],
    launcher: &Launcher,
    hover: &Hover,
    icon_theme: IconTheme,
    ctx: &mut PaintCtx,
    area: Rect,
) {
    if area.width() < 40.0 || area.height() < 60.0 {
        return;
    }
    let t = *ctx.theme;
    let searching = !launcher.search.trim().is_empty();
    let chips = if searching {
        None
    } else {
        Some(launcher.chips_cached(apps))
    };
    let entries = launcher.entries_cached(apps);
    let selectable_count = entries.iter().filter(|e| e.is_selectable()).count();
    let i18n = launcher.i18n.borrow();
    let r = launcher_rects(
        area,
        &t,
        ctx.text,
        chips.as_deref().map_or(&[], Vec::as_slice),
        &i18n,
    );

    Surface::card().paint(ctx, area);
    if glass::enabled(&t) {
        // Delikatne akcentowe "aurora" tło wewnątrz szklanej karty.
        ctx.scene.push_clip_rounded(area, t.radius.large);
        let glow = area.width().min(area.height()) * 0.62;
        paint_soft_glow(
            ctx,
            Point::new(area.right() - glow * 0.45, area.y() + glow * 0.10),
            glow,
            t.colors.accent,
            0.014,
        );
        paint_soft_glow(
            ctx,
            Point::new(area.x() + glow * 0.25, area.bottom() - glow * 0.08),
            glow * 0.85,
            t.colors.accent,
            0.010,
        );
        ctx.scene.pop_clip();
        paint_panel_edge(ctx, area, t.radius.large);
    }

    paint_launcher_search(ctx, launcher, &r, hover, &i18n, selectable_count);

    // ── Chipy kategorii ──
    let cap = t.typography.caption.size;
    for (category, rect) in &r.categories {
        if rect.width() <= 0.0 {
            continue;
        }
        let active = launcher.category == *category;
        let hovered = hover.is_hovered(*rect);
        let fill = if active {
            t.colors.accent
        } else if hovered {
            libluna_widgets::hover_fill(&t)
        } else {
            t.colors.view_bg
        };
        let radius = rect.height() / 2.0;
        ctx.scene.fill_rounded_rect(*rect, radius, fill);
        ctx.scene.stroke_rounded_rect(
            *rect,
            radius,
            1.0,
            if active {
                t.colors.accent
            } else {
                t.colors.border
            },
        );
        if glass::enabled(&t) {
            paint_panel_edge(ctx, *rect, radius);
        }
        let fg = if active {
            t.colors.accent_fg
        } else {
            t.colors.text
        };
        let icon = Rect::from_xywh(rect.x() + 10.0, rect.center().y - 8.0, 16.0, 16.0);
        panel_icon(ctx, category.icon(), icon, fg);
        let label = ellipsize(
            &category.label(&i18n),
            (rect.width() - 38.0).max(0.0),
            cap,
            weight::MEDIUM,
            ctx.text,
        );
        ctx.label_left(
            icon.right() + 6.0,
            rect.center().y,
            &label,
            cap,
            weight::MEDIUM,
            fg,
        );
    }

    // ── Wyniki ──
    let selected = launcher.selected_entry_index(&entries);
    let total_h = entries_height(&entries);
    let scrollable = total_h > r.content.height() + 0.5;
    let row_w = if scrollable {
        (r.content.width() - 10.0).max(0.0)
    } else {
        r.content.width()
    };
    if launcher.scroll > 1.0 {
        ctx.scene.fill_rect(
            Rect::from_xywh(r.content.x(), r.content.y() - 1.0, r.content.width(), 1.0),
            t.colors.border.scale_alpha(0.65),
        );
    }
    ctx.scene.push_clip(r.content);
    if entries.is_empty() {
        let c = r.content.center();
        ctx.scene.fill_circle(
            Point::new(c.x, c.y - 20.0),
            30.0,
            t.colors.accent.scale_alpha(0.10),
        );
        panel_icon(
            ctx,
            IconName::Search,
            Rect::from_xywh(c.x - 14.0, c.y - 34.0, 28.0, 28.0),
            t.colors.accent.scale_alpha(0.85),
        );
        let no_results = i18n.tr("No results").to_owned();
        ctx.label_center(
            c.x,
            c.y + 24.0,
            &no_results,
            t.typography.body.size,
            weight::MEDIUM,
            t.colors.dim_text,
        );
    } else {
        let mut y = r.content.y() - launcher.scroll;
        for (index, entry) in entries.iter().enumerate() {
            let height = entry_height(entry);
            let rect = Rect::from_xywh(r.content.x(), y, row_w, height);
            if rect.bottom() >= r.content.y() && rect.y() <= r.content.bottom() {
                match entry {
                    LauncherEntry::Section(label) => paint_launcher_section(ctx, rect, label),
                    _ => paint_launcher_entry(
                        ctx,
                        rect,
                        entry,
                        apps,
                        selected == Some(index),
                        launcher.hover == Some(index),
                        icon_theme,
                        &i18n,
                    ),
                }
            }
            y += height + entry_gap(entry);
        }
        if scrollable {
            let sb_hovered = hover.position().is_some_and(|p| {
                libluna_widgets::scrollbar_hover_at(r.content, p, &t)
            });
            libluna_widgets::paint_overlay_scrollbar(
                ctx,
                r.content,
                launcher.scroll,
                total_h,
                sb_hovered,
            );
        }
    }
    ctx.scene.pop_clip();
}

fn paint_launcher_search(
    ctx: &mut PaintCtx,
    launcher: &Launcher,
    r: &LauncherRects,
    hover: &Hover,
    i18n: &LunaI18n,
    match_count: usize,
) {
    let t = *ctx.theme;
    let radius = 14.0;
    let focused = launcher.caret_visible || !launcher.search.is_empty();
    let fill = if glass::enabled(&t) {
        frosted_bg(&t, t.colors.card_bg)
    } else {
        t.colors.view_bg
    };
    ctx.scene.fill_rounded_rect(r.search, radius, fill);
    // Miękka akcentowa aureola fokusu.
    ctx.scene.stroke_rounded_rect(
        r.search,
        radius,
        2.0,
        t.colors
            .accent
            .scale_alpha(if focused { 0.16 } else { 0.0 }),
    );
    ctx.scene.stroke_rounded_rect(
        r.search,
        radius,
        1.0,
        if focused {
            t.colors.accent.scale_alpha(0.55)
        } else {
            t.colors.border
        },
    );
    if glass::enabled(&t) {
        paint_panel_edge(ctx, r.search, radius);
    }

    let icon = Rect::from_xywh(r.search.x() + 14.0, r.search.center().y - 9.0, 18.0, 18.0);
    panel_icon(
        ctx,
        IconName::Search,
        icon,
        if focused {
            t.colors.accent.scale_alpha(0.9)
        } else {
            t.colors.dim_text
        },
    );
    let text_x = icon.right() + 10.0;

    if launcher.search.is_empty() {
        if launcher.caret_visible {
            ctx.scene.fill_rect(
                Rect::from_xywh(text_x, r.search.center().y - 9.0, 2.0, 18.0),
                t.colors.accent,
            );
        }
        let placeholder = i18n.tr("Search applications or files…").to_owned();
        ctx.label_left(
            text_x + 6.0,
            r.search.center().y,
            &placeholder,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
    } else {
        let clear = r.search_clear;
        ctx.scene.fill_rounded_rect(
            clear,
            clear.height() / 2.0,
            if hover.is_hovered(clear) {
                libluna_widgets::hover_fill(&t)
            } else {
                t.colors.shade
            },
        );
        panel_icon(
            ctx,
            IconName::Close,
            Rect::from_xywh(clear.center().x - 5.0, clear.center().y - 5.0, 10.0, 10.0),
            t.colors.text,
        );
        // Kompaktowa pigułka z liczbą znalezionych wyników obok „×”.
        let badge_text = match_count.to_string();
        let cap = t.typography.caption.size;
        let badge_w = (ctx.text.measure(&badge_text, cap, weight::MEDIUM).width + 14.0).max(24.0);
        let badge_h = 22.0;
        let badge = Rect::from_xywh(
            clear.x() - 8.0 - badge_w,
            r.search.center().y - badge_h / 2.0,
            badge_w,
            badge_h,
        );
        ctx.scene
            .fill_rounded_rect(badge, badge_h / 2.0, t.colors.shade);
        ctx.label_center(
            badge.center().x,
            badge.center().y,
            &badge_text,
            cap,
            weight::MEDIUM,
            t.colors.dim_text,
        );
        let text_max = (badge.x() - 10.0 - text_x).max(0.0);
        let shown = ellipsize_left(
            &launcher.search,
            text_max,
            t.typography.body.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            text_x,
            r.search.center().y,
            &shown,
            t.typography.body.size,
            weight::NORMAL,
            t.colors.text,
        );
        if launcher.caret_visible {
            let width = ctx.measure(&shown, t.typography.body.size, weight::NORMAL);
            let cursor_x = (text_x + width + 2.0).min(text_x + text_max);
            ctx.scene.fill_rect(
                Rect::from_xywh(cursor_x, r.search.center().y - 9.0, 2.0, 18.0),
                t.colors.accent,
            );
        }
    }
}

fn paint_launcher_section(ctx: &mut PaintCtx, rect: Rect, label: &str) {
    let t = *ctx.theme;
    let cap = t.typography.caption.size;
    // Akcentowa kropka zamiast nudnego nagłówka.
    ctx.scene.fill_circle(
        Point::new(rect.x() + 6.0, rect.center().y),
        2.5,
        t.colors.accent.scale_alpha(0.75),
    );
    ctx.label_left(
        rect.x() + 16.0,
        rect.center().y,
        label,
        cap,
        weight::MEDIUM,
        t.colors.dim_text,
    );
    // Cienka linia po etykiecie domyka sekcję bez ciężkiego tła.
    let label_right = rect.x() + 16.0 + ctx.measure(label, cap, weight::MEDIUM) + 10.0;
    if label_right < rect.right() - 6.0 {
        ctx.scene.fill_rect(
            Rect::from_xywh(
                label_right,
                rect.center().y - 0.5,
                rect.right() - 6.0 - label_right,
                1.0,
            ),
            t.colors.border.scale_alpha(0.22),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_launcher_entry(
    ctx: &mut PaintCtx,
    rect: Rect,
    entry: &LauncherEntry,
    apps: &[App],
    selected: bool,
    hovered: bool,
    icon_theme: IconTheme,
    i18n: &LunaI18n,
) {
    let t = *ctx.theme;
    if selected || hovered {
        let fill = if selected {
            t.colors.accent.scale_alpha(0.12)
        } else {
            libluna_widgets::hover_fill(&t)
        };
        ctx.scene.fill_rounded_rect(rect, t.radius.medium, fill);
        if selected {
            ctx.scene.stroke_rounded_rect(
                rect,
                t.radius.medium,
                1.0,
                t.colors.accent.scale_alpha(0.40),
            );
            let bar = Rect::from_xywh(rect.x() + 3.0, rect.center().y - 13.0, 3.0, 26.0);
            ctx.scene.fill_rounded_rect(bar, 1.5, t.colors.accent);
        }
    }

    let cap = t.typography.caption.size;
    let body = t.typography.body.size;

    let (icon_name, theme_icon, title, subtitle, badge, right_value, icon_bg, icon_fg) = match entry
    {
        LauncherEntry::App { index } => {
            let app = &apps[*index];
            let (bg, fg) = icon_colors(&t, icon_theme);
            let category = friendly_category(app);
            let subtitle = app
                .description
                .clone()
                .filter(|description| !description.trim().is_empty())
                .unwrap_or_else(|| category.clone());
            (
                app.icon,
                app.theme_icon.as_deref(),
                app.name.clone(),
                subtitle,
                Some(category),
                None,
                bg,
                fg,
            )
        }
        LauncherEntry::File { name, dir, .. } => (
            file_icon(name),
            None,
            name.clone(),
            dir.clone(),
            Some(i18n.tr("File").to_owned()),
            None,
            t.colors.view_bg,
            t.colors.text,
        ),
        LauncherEntry::Calculator { expression, result } => (
            IconName::Calculator,
            None,
            i18n.tr("Calculator").to_owned(),
            expression.clone(),
            None,
            Some(format!("= {result}")),
            t.colors.accent.scale_alpha(0.14),
            t.colors.accent,
        ),
        LauncherEntry::OpenUrl { url } => (
            IconName::Globe,
            None,
            i18n.tr("Open website").to_owned(),
            url.clone(),
            Some(i18n.tr("Web").to_owned()),
            None,
            t.colors.accent.scale_alpha(0.14),
            t.colors.accent,
        ),
        LauncherEntry::SearchWeb { query, .. } => (
            IconName::Search,
            None,
            i18n.tr("Search the web").to_owned(),
            query.clone(),
            Some(i18n.tr("Web").to_owned()),
            None,
            t.colors.accent.scale_alpha(0.14),
            t.colors.accent,
        ),
        LauncherEntry::Section(_) => return,
    };

    let icon_box = Rect::from_xywh(rect.x() + 8.0, rect.center().y - 18.0, 36.0, 36.0);
    match entry {
        LauncherEntry::App { .. } => {
            if icon_theme.is_monochrome() {
                ctx.scene.fill_rounded_rect(icon_box, 9.0, icon_bg);
                ctx.scene.stroke_rounded_rect(
                    icon_box,
                    9.0,
                    1.0,
                    t.colors
                        .border
                        .scale_alpha(if selected { 0.55 } else { 0.30 }),
                );
                let icon_rect =
                    Rect::from_xywh(icon_box.x() + 8.0, icon_box.y() + 8.0, 20.0, 20.0);
                paint_app_icon(ctx, theme_icon, icon_name, icon_rect, icon_fg, icon_theme);
            } else {
                // Kolorowe ikony aplikacji mają już własny kafelek (squircle / PNG) —
                // nie zamykamy ich w drugim akcentowym kwadracie.
                let icon_rect =
                    Rect::from_xywh(icon_box.x() + 3.0, icon_box.y() + 3.0, 30.0, 30.0);
                paint_app_icon(ctx, theme_icon, icon_name, icon_rect, icon_fg, icon_theme);
            }
        }
        LauncherEntry::File { .. } => {
            ctx.scene.fill_rounded_rect(icon_box, 9.0, icon_bg);
            ctx.scene.stroke_rounded_rect(
                icon_box,
                9.0,
                1.0,
                t.colors
                    .border
                    .scale_alpha(if selected { 0.55 } else { 0.30 }),
            );
            let icon_rect = Rect::from_xywh(icon_box.x() + 7.0, icon_box.y() + 7.0, 22.0, 22.0);
            paint_icon_themed(ctx, icon_name, icon_rect, icon_fg, icon_theme);
        }
        LauncherEntry::Calculator { .. }
        | LauncherEntry::OpenUrl { .. }
        | LauncherEntry::SearchWeb { .. } => {
            ctx.scene.fill_rounded_rect(icon_box, 9.0, icon_bg);
            ctx.scene.stroke_rounded_rect(
                icon_box,
                9.0,
                1.0,
                t.colors
                    .border
                    .scale_alpha(if selected { 0.55 } else { 0.30 }),
            );
            let icon_rect = Rect::from_xywh(icon_box.x() + 8.0, icon_box.y() + 8.0, 20.0, 20.0);
            panel_icon(ctx, icon_name, icon_rect, icon_fg);
        }
        LauncherEntry::Section(_) => return,
    }

    // Right side: Enter hint, badge or calculator result.
    let mut right = rect.right() - 10.0;
    if selected {
        let enter = "↵ Enter";
        let width = ctx.measure(enter, cap, weight::MEDIUM) + 16.0;
        let key = Rect::from_xywh(right - width, rect.center().y - 11.0, width, 22.0);
        ctx.scene.fill_rounded_rect(key, 6.0, t.colors.shade);
        ctx.scene
            .stroke_rounded_rect(key, 6.0, 1.0, t.colors.border.scale_alpha(0.6));
        ctx.label_center(
            key.center().x,
            key.center().y,
            enter,
            cap,
            weight::MEDIUM,
            t.colors.dim_text,
        );
        right = key.x() - 8.0;
    }
    if let Some(value) = right_value {
        let width = ctx.measure(&value, body, weight::BOLD);
        ctx.label_right(
            right,
            rect.center().y,
            &value,
            body,
            weight::BOLD,
            t.colors.accent,
        );
        right -= width + 12.0;
    }
    if let Some(label) = badge {
        let width = ctx.measure(&label, cap, weight::NORMAL) + 16.0;
        let pill = Rect::from_xywh(right - width, rect.center().y - 10.0, width, 20.0);
        ctx.scene
            .fill_rounded_rect(pill, 10.0, t.colors.view_bg.scale_alpha(0.7));
        ctx.label_center(
            pill.center().x,
            pill.center().y,
            &label,
            cap,
            weight::NORMAL,
            t.colors.dim_text,
        );
        right = pill.x() - 10.0;
    }

    let text_x = icon_box.right() + 12.0;
    let text_max = (right - text_x).max(0.0);
    let title = ellipsize(&title, text_max, body, weight::MEDIUM, ctx.text);
    ctx.label_left(
        text_x,
        rect.center().y - 8.0,
        &title,
        body,
        weight::MEDIUM,
        t.colors.text,
    );
    if !subtitle.is_empty() {
        let subtitle = ellipsize(&subtitle, text_max, cap, weight::NORMAL, ctx.text);
        ctx.label_left(
            text_x,
            rect.center().y + 10.0,
            &subtitle,
            cap,
            weight::NORMAL,
            t.colors.dim_text,
        );
    }
}

fn friendly_category(app: &App) -> String {
    let raw = app
        .categories
        .first()
        .map(String::as_str)
        .unwrap_or(app.category.as_str());
    let key = match raw {
        "AudioVideo" | "Audio" | "Video" => "Multimedia",
        "Development" | "Utility" => "Tools",
        "Graphics" => "Graphics",
        "Network" => "Internet",
        "Office" => "Office",
        "Game" => "Games",
        "System" | "Settings" => "System",
        _ => "Other",
    };
    app.tr(key)
}

fn file_icon(name: &str) -> IconName {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" => IconName::Image,
        "mp4" | "mkv" | "webm" | "avi" | "mov" => IconName::Video,
        "mp3" | "flac" | "ogg" | "wav" | "m4a" => IconName::Music,
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" => IconName::Archive,
        _ => IconName::Document,
    }
}

/// Prostokąt launchera zależny od położenia panelu.
///
/// Launcher otwiera się przy tej samej krawędzi co panel i jest wyśrodkowany
/// wzdłuż niej: nad dolnym panelem, pod górnym, obok lewego/prawego.
pub fn launcher_rect_for(content: Rect, position: PanelPosition) -> Rect {
    let gap = 20.0;
    let margin = 16.0;
    let max_w = (content.width() - 2.0 * margin).max(1.0);
    let max_h = (content.height() - 2.0 * margin).max(1.0);
    let lw = LAUNCHER_W.min(max_w);
    let lh = LAUNCHER_H.min(max_h);
    let (x, y) = match position {
        PanelPosition::Top => (
            content.x() + (content.width() - lw) / 2.0,
            content.y() + gap,
        ),
        PanelPosition::Bottom => (
            content.x() + (content.width() - lw) / 2.0,
            content.bottom() - lh - gap,
        ),
        PanelPosition::Left => (
            content.x() + gap,
            content.y() + (content.height() - lh) / 2.0,
        ),
        PanelPosition::Right => (
            content.right() - lw - gap,
            content.y() + (content.height() - lh) / 2.0,
        ),
    };
    Rect::from_xywh(x, y, lw, lh)
}

/// Czy aplikacja `app` jest pod kursorem.
///
/// `hover` to indeks w pełnej liście `apps` (kontrakt [`launcher_app_at`]), a rysowanie
/// iteruje po liście po [`Launcher::filter_apps`] — porównujemy aplikacje, bo indeksy
/// obu list różnią się, gdy coś jest przypięte lub ostatnio używane.
#[cfg(test)]
pub(super) fn launcher_app_hovered(apps: &[App], hover: Option<usize>, app: &App) -> bool {
    hover
        .and_then(|index| apps.get(index))
        .is_some_and(|hovered| std::ptr::eq(hovered, app))
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn entries_and_chips_caches_reuse_rc_and_invalidate_on_state_change() {
        let apps = App::sample();
        let mut launcher = Launcher::new();

        let e1 = launcher.entries_cached(&apps);
        let e2 = launcher.entries_cached(&apps);
        assert!(Rc::ptr_eq(&e1, &e2), "repeated entries_cached must hit cache");

        let c1 = launcher.chips_cached(&apps);
        let c2 = launcher.chips_cached(&apps);
        assert!(Rc::ptr_eq(&c1, &c2), "repeated chips_cached must hit cache");

        launcher.search = "term".to_owned();
        let e3 = launcher.entries_cached(&apps);
        assert!(
            !Rc::ptr_eq(&e1, &e3),
            "search change must invalidate entries cache"
        );

        launcher.pinned.push(apps[0].key());
        let c3 = launcher.chips_cached(&apps);
        assert!(
            !Rc::ptr_eq(&c1, &c3),
            "pin change must invalidate chips cache"
        );
    }

    #[test]
    fn active_search_collapses_category_chips_to_expand_results_area() {
        let apps = App::sample();
        let mut launcher = Launcher::new();
        let area = Rect::from_xywh(0.0, 0.0, LAUNCHER_W, LAUNCHER_H);
        let theme = Theme::dark();
        let engine = libluna_render::TextEngine::system();

        let idle_content = launcher_content(&apps, &launcher, area, &theme, &engine);
        launcher.search = "term".to_owned();
        let search_content = launcher_content(&apps, &launcher, area, &theme, &engine);
        assert!(
            search_content.height() > idle_content.height() + 30.0,
            "search mode should hide category chips and give results more height"
        );
    }
}
