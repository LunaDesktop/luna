/// Powłoka Luny na żywo — pasek, launcher, tray, OSD, powiadomienia i wysuwane panele.
///
/// Interakcja:
/// - Klik w **burger** otwiera płynnie launcher (wysuwany z góry z przyciemnieniem tła).
///   **PPM na aplikacji** otwiera menu kontekstowe (ulubione, administrator, kopiowanie
///   polecenia, odinstalowanie przez Sklep); nowe pakiety pojawiają się bez restartu.
/// - Klik w **zegar** na środku paska otwiera wysuwany kalendarz oraz **centrum
///   powiadomień** (historia, „Wyczyść”, tryb „nie przeszkadzać”).
/// - Ikony **tray’a** (StatusNotifierItem) obsługują lewy/środkowy/prawy klik;
///   nadmiar ikon trafia do menu overflow `»`.
/// - Klik w **suwaki**, głośność lub baterię otwiera wspólny **Quick Panel**
///   (przełączniki, dźwięk, jasność, media, akcje sesji i Ustawienia).
/// - Klik w przełącznik **Wi-Fi** otwiera listę sieci (jedyne miejsce wyboru sieci).
/// - Kliknięcie **poza** aktywnym panelem/launcherem lub naciśnięcie **Esc** zamyka go płynnie.
use std::cell::RefCell;
use std::collections::HashMap;
use std::error::Error;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use libluna_core::civil::CivilDate;
use libluna_core::clock_state::{self, ClockActivity};
use libluna_core::{
    ButtonState, Event, IconSettings, PanelLook, PanelPosition, PanelSettings, PointerButton, Rect,
    Size, ThemePreference,
};
use libluna_i18n::LunaI18n;
use libluna_platform::{
    run, Anchor, AppConfig, Frame, InputRegion, Layer, LayerConfig, WakeHandle,
};
use libluna_plugins::Placement;
use libluna_render::SoftwareRenderer;
use libluna_widgets::{Hover, IconName, PaintCtx};
use luna::calendar;
use luna::clock_widget;
use luna::dbus_notifications::{Incoming, NotificationsBus};
use luna::notifications::{load_placement, Notification, Notifications};
use luna::osd::Osd;
use luna::panel::{
    self, ActivePopup, App, CalendarAction, IndicatorKind, Launcher, LauncherCategory,
    LauncherSidebarHit, PanelState, Toggle, ToggleAction, WifiAction, THICKNESS,
};
use luna::plugins::PluginHost;
use luna::theme_schedule::ThemeSchedule;
use luna_region::date_format::DateFormat;

/// Wysokość powierzchni „chrome” przy otwartych popupach/launcherze/OSD/toastach.
const CHROME_H: u32 = 740;
/// Szerokość powierzchni „chrome” dla pionowego panelu (mieści launcher i popupy).
const CHROME_W: u32 = 1000;
/// Kompaktowa grubość warstwy w spoczynku (sam pasek + zapas na cień pływającego paska).
const IDLE_CHROME_THICKNESS: u32 = THICKNESS as u32 + 16;
/// Krótka histereza przed zmniejszeniem powierzchni po zamknięciu popupu/menu
/// (eliminuje zbędne zmiany rozmiaru przy szybkim przełączaniu zakładek panelu).
const SHRINK_HYSTERESIS: Duration = Duration::from_millis(180);

/// Docelowy rozmiar powierzchni warstwowej `(w, h)` (0 wzdłuż zakotwiczonej osi).
/// Rozszerzenie następuje natychmiast, a powrót do kompaktowego paska po krótkiej histerezie.
fn desired_layer_size(
    position: PanelPosition,
    overlays_active: bool,
    currently_expanded: bool,
    shrink_deadline: &mut Option<Instant>,
    now: Instant,
) -> ((u32, u32), Option<Duration>) {
    let expanded_size = if position.is_horizontal() {
        (0, CHROME_H)
    } else {
        (CHROME_W, 0)
    };
    let compact_size = if position.is_horizontal() {
        (0, IDLE_CHROME_THICKNESS)
    } else {
        (IDLE_CHROME_THICKNESS, 0)
    };
    if overlays_active {
        *shrink_deadline = None;
        return (expanded_size, None);
    }
    if !currently_expanded {
        *shrink_deadline = None;
        return (compact_size, None);
    }
    let deadline = *shrink_deadline.get_or_insert_with(|| now + SHRINK_HYSTERESIS);
    if now >= deadline {
        *shrink_deadline = None;
        (compact_size, None)
    } else {
        (expanded_size, Some(deadline.saturating_duration_since(now)))
    }
}

fn shift_rect(rect: Rect, dx: f64, dy: f64) -> Rect {
    Rect::from_xywh(rect.x() + dx, rect.y() + dy, rect.width(), rect.height())
}

/// O ile pikseli przewijamy listę/siatkę launchera za jeden ząbek kółka.
/// ~64 px to około jeden wiersz listy — jedno kliknięcie kółka = jeden wiersz.
const LAUNCHER_SCROLL_PER_NOTCH: f64 = 64.0;

/// Recording is hidden from the screenshot menu until the capture/encode
/// pipeline is stable. The backend and `luna-control record` stay available
/// for development; only the user-facing entries are gone.
///
/// Nagrywanie jest ukryte w menu zrzutów do czasu ustabilizowania potoku.
/// Backend i `luna-control record` zostają do testów — znikają tylko pozycje
/// widoczne dla użytkownika.
const RECORDING_MENU_ENABLED: bool = false;

/// Suwak trzymany podczas przeciągania (quick panel / popup głośności).
#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderDrag {
    QuickVolume,
    QuickBrightness,
    PopupVolume,
}

/// Po lokalnej zmianie suwaka przez chwilę nie nadpisujemy wartości odczytem
/// z wątku odpytującego (`wpctl`/sysfs), dopóki nie potwierdzi nowej wartości.
/// Eliminuje to „cofanie się” suwaka, gdy stary odczyt dotrze w trakcie ruchu.
const LOCAL_SLIDER_HOLD: Duration = Duration::from_millis(3000);

/// Ustawia głośność od razu w UI i wysyła zmianę do PipeWire w tle.
fn local_volume(volume_pct: &mut u8, sync_until: &mut Option<Instant>, value: u8) {
    let value = value.min(100);
    luna::system::set_volume(value);
    *volume_pct = value;
    *sync_until = Some(Instant::now() + LOCAL_SLIDER_HOLD);
}

/// Zmienia głośność o `delta` punktów (kółko myszy / przyciski ±).
fn nudge_volume(volume_pct: &mut u8, sync_until: &mut Option<Instant>, delta: i8) {
    let next = (*volume_pct as i16 + delta as i16).clamp(0, 100) as u8;
    local_volume(volume_pct, sync_until, next);
}

/// Ustawia jasność od razu w UI i zapisuje ją do sysfs.
fn local_brightness(
    brightness_state: &mut Option<u8>,
    sync_until: &mut Option<Instant>,
    value: u8,
) {
    if brightness_state.is_some() {
        let value = value.min(100);
        luna::system::set_brightness(value);
        *brightness_state = Some(value);
        *sync_until = Some(Instant::now() + LOCAL_SLIDER_HOLD);
    }
}

/// Przełącza wyciszenie i chroni lokalny stan przed chwilowo nieaktualnym odczytem.
fn local_mute(volume_muted: &mut bool, sync_until: &mut Option<Instant>) {
    luna::system::toggle_mute();
    *volume_muted = !*volume_muted;
    *sync_until = Some(Instant::now() + LOCAL_SLIDER_HOLD);
}

fn main() -> Result<(), Box<dyn Error>> {
    // Język z Ustawień Luny (`~/.config/luna/locale.conf`) ma pierwszeństwo
    // przed `LANG`; powłoka ma własną instancję i18n przekazywaną panelowi.
    let i18n = Rc::new(RefCell::new(luna::i18n::from_config()));
    let title = i18n.borrow().tr("Luna Shell").to_owned();
    let poll_i18n = Rc::clone(&i18n);
    let system_dark = libluna_core::system_dark();
    // Położenie panelu jest znane przed utworzeniem powierzchni — warstwa musi
    // zarezerwować miejsce na właściwej krawędzi. Zmiana w Ustawieniach wymaga
    // ponownego uruchomienia powłoki (robimy to automatycznie, patrz niżej).
    let mut panel_settings = PanelSettings::load();
    let split_mode = panel_settings.look == PanelLook::Split;
    let panel_position = if split_mode {
        PanelPosition::Top
    } else {
        panel_settings.position
    };
    let dock_position = panel_settings.dock_position();
    let dock_bridge: Option<std::sync::Arc<DockBridge>> = if split_mode {
        let bridge = std::sync::Arc::new(DockBridge::new());
        spawn_dock_thread(dock_position, std::sync::Arc::clone(&bridge), system_dark);
        Some(bridge)
    } else {
        None
    };
    let dock_bridge_shutdown = dock_bridge.clone();
    let mut last_dock_sig: u64 = 0;
    let mut global_menu_client: Option<luna::global_menu::GlobalMenuClient> = None;
    let mut global_menu_open: Option<panel::GlobalMenuBarHit> = None;
    let mut global_menu_hover: Option<usize> = None;
    let layer = match panel_position {
        PanelPosition::Top => {
            LayerConfig::top_chrome("luna-shell", THICKNESS as u32, IDLE_CHROME_THICKNESS)
        }
        PanelPosition::Bottom => {
            LayerConfig::bottom_chrome("luna-shell", THICKNESS as u32, IDLE_CHROME_THICKNESS)
        }
        PanelPosition::Left => {
            LayerConfig::left_chrome("luna-shell", THICKNESS as u32, IDLE_CHROME_THICKNESS)
        }
        PanelPosition::Right => {
            LayerConfig::right_chrome("luna-shell", THICKNESS as u32, IDLE_CHROME_THICKNESS)
        }
    };
    let cfg = AppConfig::new(title)
        .poll(move || poll_i18n.borrow_mut().poll_config())
        .app_id("eu.paganlinux.Luna.Shell")
        .layer(layer)
        .transparent(true)
        .system_dark(system_dark)
        // Esc zamyka launcher/menu; nie może kończyć powłoki.
        .escape_to_exit(false);

    let mut state = PanelState::sample_with_i18n(Rc::clone(&i18n));
    // Zdjęcie profilowe użytkownika (odświeżane co ~2 s; zero dekodowania na klatkę).
    let mut avatar_cache = panel::AvatarCache::new();
    let mut avatar_login = String::new();
    let mut avatar_checked: Option<Instant> = None;
    let desktop = luna::apps::scan();
    let mut apps = if desktop.is_empty() {
        App::sample_with_i18n(Rc::clone(&i18n))
    } else {
        App::from_desktop_with_i18n(&desktop, Rc::clone(&i18n))
    };
    let mut launcher = Launcher::with_i18n(Rc::clone(&i18n));
    // Przypięte i ostatnio używane aplikacje przetrwają przelogowanie.
    luna::launcher_conf::load_into(&mut launcher);
    // Monitor prywatności: stan czytamy z pliku runtime (daemon `luna-security`).
    let mut security_snapshot = luna::security::load_snapshot();
    let mut security_stamp = luna::security::state_stamp();
    let mut security_check = Instant::now();
    // Prośby o zgodę pokazujemy jako powiadomienia z akcjami; mapa pamięta
    // stan przełącznika „zapamiętaj dla tej aplikacji” dla każdej prośby.
    let mut security_remember: HashMap<String, bool> = HashMap::new();
    // Okno szczegółów otwierane kliknięciem w chip wskaźników na pasku.
    let mut security_details = false;
    // Menu kontekstowe aplikacji w launcherze (PPM) — otwierane nad aktywnym launcherm.
    let mut app_menu: Option<AppMenuState> = None;
    let mut app_menu_hover: Option<usize> = None;
    // Znacznik katalogów `.desktop` — po instalacji pakietu lista aplikacji
    // odświeża się sama, bez restartu powłoki.
    let mut apps_stamp = luna::apps::stamp();
    let mut apps_checked = Instant::now();
    // Jedno miejsce śledzenia kursora dla paska, launchera i wszystkich popupów.
    let mut hover = Hover::new();
    // Wtyczki Lua (widgety) — ładowane z ~/.local/share/luna/plugins.
    let mut plugin_host = PluginHost::new();
    // Wstępne renderowanie widgetów popupów w tle (Quick Panel, kalendarz),
    // żeby karty pojawiały się od razu po otwarciu.
    let mut plugin_warm_next = Instant::now();

    // Język mógł zmienić się w Ustawieniach — odbuduj etykiety, które są cachowane.
    let mut animating_popup = ActivePopup::None;
    let mut anim_progress: f64 = 0.0;
    let mut target_progress: f64 = 0.0;
    // Aktywnie przeciągany suwak (głośność/jasność).
    let mut slider_drag: Option<SliderDrag> = None;
    // Faza migania kursora w polu wyszukiwania launchera.
    let mut caret_epoch = Instant::now();
    // Menu kontekstowe przycisku taskbara (PPM): zadanie, etykiety i akcje.
    let mut task_menu: Option<TaskMenuState> = None;
    let mut task_menu_hover: Option<usize> = None;
    // Stack okien jednej aplikacji: lista do wyboru pod przyciskiem taskbara.
    let mut task_stack: Option<TaskStackState> = None;
    let mut task_stack_hover: Option<usize> = None;
    // Menu kontekstowe ikony tray’a (DBusMenu).
    let mut tray_context: Option<TrayContextState> = None;
    // Wiersz centrum powiadomień pod kursorem (podświetlenie).
    let mut notify_hover: Option<usize> = None;
    let mut last_menu_sig = Default::default();
    // Diagnostyka (`LUNA_STATS=1`): zmiany otwartego popupu (launcher, sieć, dźwięk…).
    let mut logged_popup = ActivePopup::None;

    let mut ui_language = i18n.borrow().language_code().to_owned();

    // Data i kalendarz
    let mut cal_year = 2026i64;
    let mut cal_month = 10u32;
    let mut cal_selected: Option<u32> = None;
    // Wydarzenia z `luna-clock` (tylko odczyt; plik jest lokalny).
    let mut calendar_events = calendar::load_events();
    let mut calendar_stamp = calendar::stamp();
    let mut holiday_country = calendar::preferred_country();
    // Aktywny minutnik/stoper zapisany przez `luna-clock` — widget pod paskiem.
    let mut clock_activity: Option<ClockActivity> = ClockActivity::load();
    let mut clock_activity_stamp = clock_state::stamp();
    let mut clock_widget_hover = false;
    let mut notified_timer_end: Option<i64> = None;
    // Harmonogram motywu z `luna-clock` działa również przy zamkniętej aplikacji.
    let mut theme_schedule = ThemeSchedule::load();
    let mut theme_schedule_stamp = ThemeSchedule::stamp();

    // Data na pasku w formacie wybranym w Ustawieniach zegara (`clock.conf`).
    let mut date_format = DateFormat::load();
    let mut date_format_checked = Instant::now();

    // Dźwięk
    let mut volume_pct: u8 = 80;
    let mut volume_muted = false;
    // Do kiedy lokalna zmiana suwaka ma pierwszeństwo przed odczytem z tła.
    let mut volume_sync_until: Option<Instant> = None;
    // Wyjścia audio — odświeżane przy otwarciu panelu dźwięku (wpctl potrafi trwać).
    let mut sound_sources: Vec<luna::equalizer::Device> = Vec::new();

    // Wi-Fi (lista sieci pobierana w tle — `nmcli` potrafi trwać sekundy).
    let wifi_scan = luna::network::WifiScan::spawn();

    let mut osd = Osd::new(IconName::Volume, i18n.borrow().tr("Volume").to_owned(), 0.0);
    let mut notes = Notifications::new();
    notes.set_placement(load_placement());
    // Powiadomienia, których użytkownik jeszcze nie widział w centrum (kropka przy zegarze).
    let mut unseen = 0usize;
    let mut icon_theme = IconSettings::load().theme;
    let mut placement_check = Instant::now();

    // Daemon powiadomień D‑Bus — rejestrowany **w tle**, żeby pierwsza klatka panelu nie
    // czekała na magistralę (zbus potrafi blokować, gdy bus dopiero wstaje po zalogowaniu).
    let bus_slot: BusSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let bus_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut bus_started = false;
    let mut bus_retry = Instant::now();
    // System tray (StatusNotifierItem) — watcher/host rejestrujemy w tle, żeby
    // start panelu nie czekał na D-Bus.
    let tray_slot: TraySlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let tray_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tray_started = false;
    let mut tray_retry = Instant::now();

    let mut brightness_state: Option<u8> = None;
    let mut brightness_sync_until: Option<Instant> = None;
    let mut battery_state: Option<luna::system::BatteryStatus> = None;
    let mut bluetooth_state: Option<(bool, usize)> = None;
    let mut audio_sink: Option<String> = None;
    // Tryb „nie przeszkadzać” — trzymany w pliku, żeby przetrwał przelogowanie.
    let mut dnd = luna::system::dnd();
    // Night light (gamma LUT) i oszczędzanie energii.
    let mut night_light = luna::system::night_light_percent();
    let mut night_available = false;
    let mut night_checked: Option<Instant> = None;
    let mut night_sent = false;
    let mut power_saver = luna::system::power_saver();
    let mut power_sent = false;
    // Odtwarzacz MPRIS (tytuł/wykonawca w Quick Panelu).
    let media = luna::media::Media::spawn();
    // Lista okien: tworzymy ją w pierwszej klatce, gdy mamy już `waker` — zmiana
    // listy okien ma natychmiast odświeżyć panel (inaczej przycisk programu pojawiał
    // się dopiero przy zmianie zegara).
    let mut toplevels: Option<luna::toplevels::Toplevels> = None;
    let workspaces = luna::workspaces::Workspaces::spawn();
    let system = luna::system::spawn();
    let volume = luna::volume::VolumeWatcher::spawn();
    // Systemowy motyw (portal) → plik dla wszystkich procesów Luny (tryb Auto).
    luna::system::watch_system_theme();

    // Sygnatura klatki (typ wnioskowany z przypisania `last_sig = sig` niżej).
    let mut last_sig = Default::default();
    let mut launcher_scroll_target: f64 = 0.0;
    let mut prev_surface_size = Size::new(0.0, 0.0);
    let mut surface_expanded = false;
    let mut shrink_deadline: Option<Instant> = None;
    let mut vol_seq: Option<u64> = None;
    let mut last_ws: Option<usize> = None;
    let mut last_media: Option<luna::media::MediaInfo> = None;

    // Diagnostyka wydajności (`LUNA_STATS=1`): ile klatek na sekundę robi powłoka i ile
    // czasu spędza w swoim kodzie (budowa sceny + trafienia). Pozwala odróżnić koszt
    // powłoki od kosztu kompozytora i page-flipu.
    let stats = std::env::var("LUNA_STATS").is_ok();
    // Przez pierwsze sekundy po starcie budzimy powłokę częściej — kompozytor DRM
    // może jeszcze dopisywać flagę gamma, a zapisany night light trzeba zastosować.
    let startup = Instant::now();
    if stats {
        eprintln!(
            "luna-shell: profil={} (debug_assertions={}), wysokość chrome={} px",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            cfg!(debug_assertions),
            CHROME_H
        );
    }
    let mut stat_frames = 0u64;
    let mut stat_ms = 0.0f64;
    let mut stat_report = Instant::now();
    // Zmiana krawędzi panelu wymaga nowej powierzchni warstwowej — po zapisie
    // z Ustawień uruchamiamy nową powłokę i kończymy bieżącą.
    let restart = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let restart_flag = restart.clone();
    let mut panel_checked = Instant::now();

    // `Super+D` w Selene trafia tutaj przez gniazdo: wątek nasłuchu ustawia
    // flagę i budzi pętlę rysowania, a klatka przełącza launcher tym samym
    // kodem co klik w burger.
    //
    // `Super+D` in Selene arrives here over a socket: the listener thread sets
    // the flag and wakes the drawing loop, and the frame toggles the launcher
    // with the same code path as a burger click.
    let launcher_toggle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let launcher_listener_flag = launcher_toggle.clone();
    // Selene asks the shell to close the launcher when focus moves away.
    //
    // Selene prosi powłokę o zamknięcie launchera, gdy focus przechodzi gdzie indziej.
    let launcher_dismiss = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let launcher_dismiss_listener = launcher_dismiss.clone();
    let mut launcher_listener_started = false;
    let mut launcher_was_open = false;
    let mut popup_was_open = false;
    let mut launcher_dismissed_at: Option<Instant> = None;
    // Zrzuty zapisane przez Selene czekają tutaj na toast (gniazdo → wątek UI).
    //
    // Screenshots saved by Selene wait here for a toast (socket → UI thread).
    let screenshot_queue: ScreenshotQueue = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let screenshot_listener_queue = screenshot_queue.clone();
    // Skrót zrzutu w Selene prosi powłokę o otwarcie menu (pastylka pod panelem).
    //
    // The screenshot shortcut in Selene asks the shell to open the menu (a pill below the panel).
    let screenshot_menu_requested = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let screenshot_menu_listener = screenshot_menu_requested.clone();
    // Podglądy okien gotowe do zdekodowania (gniazdo → wątek UI).
    //
    // Window previews ready to be decoded (socket → UI thread).
    let preview_queue: PreviewQueue = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let preview_listener_queue = preview_queue.clone();
    // Zdarzenia nagrywania z Selene (start/stop/błąd) czekają tu na toast.
    //
    // Recording events from Selene (start/stop/error) wait here for a toast.
    let record_queue: RecordQueue = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record_listener_queue = record_queue.clone();
    // `launcher-search<TAB>text` — open the launcher with a prepared query.
    //
    // Otwiera launcher z gotowym zapytaniem (przydatne dla skrótów i testów).
    let launcher_search_slot: LauncherSearchSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let launcher_search_listener = launcher_search_slot.clone();
    // Stan nagrywania (plik runtime) — kafelek REC i licznik czasu.
    //
    // Recording state (runtime file) — the REC tile and its timer.
    let mut record_info: Option<luna::record::RecordInfo> = luna::record::load();
    let mut record_check = Instant::now();
    // Tokeny i obraz bieżącego podglądu; token odrzuca spóźnione odpowiedzi.
    //
    // Tokens and image of the current preview; the token drops late replies.
    let mut preview_nonce: u64 = 0;
    let mut preview_image: Option<(u64, std::sync::Arc<libluna_render::ImageData>)> = None;
    let mut last_preview_key: Option<(usize, String)> = None;
    // Zrzut czeka na zamknięcie menu i prezentację klatki bez niego.
    //
    // The screenshot waits for the menu to close and a menu-less frame to be
    // presented; `(command, ready_at)`.
    let mut pending_screenshot: Option<(String, Instant)> = None;

    let result = run(cfg, move |frame: &mut Frame| {
        // A screenshot command is sent only after the menu is gone and the
        // compositor has had time to show the menu-less frame.
        //
        // Polecenie zrzutu wysyłamy dopiero po zniknięciu menu i po tym, jak
        // kompozytor zdąży pokazać klatkę bez menu.
        if let Some((_, ready_at)) = &pending_screenshot {
            if Instant::now() >= *ready_at {
                let command = pending_screenshot
                    .take()
                    .map(|(command, _)| command)
                    .unwrap_or_default();
                control_send(&command);
            } else {
                let wait = ready_at.saturating_duration_since(Instant::now());
                frame.request_frame_after(wait.max(std::time::Duration::from_millis(8)));
            }
        }
        if !launcher_listener_started {
            launcher_listener_started = true;
            spawn_launcher_listener(
                launcher_listener_flag.clone(),
                launcher_dismiss_listener.clone(),
                frame.waker(),
                screenshot_listener_queue.clone(),
                screenshot_menu_listener.clone(),
                preview_listener_queue.clone(),
                record_listener_queue.clone(),
                launcher_search_listener.clone(),
            );
        }
        if let Ok(mut slot) = launcher_search_slot.lock() {
            if let Some(text) = slot.take() {
                launcher.search = text;
                launcher.category = LauncherCategory::All;
                launcher.scroll = 0.0;
                launcher.selected = Some(0);
                launcher.hover = None;
                launcher.caret_visible = true;
                caret_epoch = Instant::now();
                animating_popup = ActivePopup::Launcher;
                target_progress = 1.0;
            }
        }
        if launcher_toggle.swap(false, std::sync::atomic::Ordering::Relaxed) {
            if animating_popup == ActivePopup::Launcher {
                target_progress = 0.0;
            } else {
                animating_popup = ActivePopup::Launcher;
                caret_epoch = Instant::now();
                target_progress = 1.0;
            }
            frame.request_frame();
        }
        if launcher_dismiss.swap(false, std::sync::atomic::Ordering::Relaxed) {
            // Selene zgłasza kliknięcie poza powierzchnią powłoki — zamykamy
            // każdy otwarty popup (launcher, Quick Panel, Wi-Fi, kalendarz…).
            if animating_popup != ActivePopup::None && target_progress > 0.0 {
                target_progress = 0.0;
                launcher_dismissed_at = Some(Instant::now());
                frame.request_frame();
            }
        }
        if toplevels.is_none() {
            let plugin_wake = frame.waker();
            plugin_host.set_waker(move || plugin_wake.wake());
            toplevels = luna::toplevels::Toplevels::spawn(Some(frame.waker()));
            global_menu_client = Some(luna::global_menu::GlobalMenuClient::spawn(Some(
                frame.waker(),
            )));
            if let Some(bridge) = &dock_bridge {
                bridge.set_shell_waker(frame.waker());
            }
        }
        // Ustawienia panelu czytamy najwyżej raz na sekundę — wygląd zmienia się
        // od razu, a krawędź / przełączenie trybu Rozdzielony wymaga restartu powierzchni.
        if panel_checked.elapsed() >= std::time::Duration::from_secs(1) {
            panel_checked = Instant::now();
            let fresh = PanelSettings::load();
            let fresh_split = fresh.look == PanelLook::Split;
            let layout_changed = fresh_split != split_mode
                || (split_mode && fresh.dock_position() != dock_position)
                || (!split_mode && fresh.position != panel_position);
            if layout_changed {
                if let Some(bridge) = &dock_bridge {
                    bridge.shutdown();
                }
                restart_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                frame.close();
                return;
            }
            panel_settings.look = fresh.look;
            // Styl tray’a i Global Menu działają na żywo (bez restartu).
            panel_settings.tray = fresh.tray;
            panel_settings.global_menu = fresh.global_menu;
        }
        // A floating bar would overlap a maximized window. When anything is
        // maximized, fall back to the classic full-width Luna bar.
        //
        // Pływający pasek nachodziłby na zmaksymalizowane okno. Gdy cokolwiek
        // jest zmaksymalizowane, wracamy do klasycznego paska Luna na całą
        // szerokość.
        let any_maximized = state
            .tasks
            .iter()
            .any(|task| task.maximized && !task.minimized);
        let panel_look = if any_maximized && panel_settings.look == PanelLook::Floating {
            PanelLook::Luna
        } else {
            panel_settings.look
        };
        // Etykiety tray’a mają sens tylko na poziomym pasku (w pionie nie ma miejsca).
        state.tray_labels = panel_settings.tray.labels() && panel_position.is_horizontal();
        let dt = frame.delta_time();
        let t_frame = Instant::now();

        // Stan bezpieczeństwa czytamy najwyżej co 500 ms; plik jest mały, a mtime
        // pozwala pominąć odświeżanie, gdy daemon nic nie zmienił.
        if Instant::now() >= record_check {
            record_check = Instant::now() + std::time::Duration::from_millis(500);
            record_info = luna::record::load();
        }
        if Instant::now() >= security_check {
            security_check = Instant::now() + std::time::Duration::from_millis(500);
            let stamp = luna::security::state_stamp();
            if stamp != security_stamp {
                security_stamp = stamp;
                security_snapshot = luna::security::load_snapshot();
            }
        }
        // Prośby z `luna-security` są powiadomieniami toast z akcjami. Synchronicznie
        // dodajemy nowe, a po zniknięciu prośby (decyzja/CLI/koniec aktywności) sprzątamy toast.
        sync_security_notifications(
            &security_snapshot,
            &mut notes,
            &mut security_remember,
            &i18n.borrow(),
        );
        let security_row_count = security_snapshot
            .activities
            .iter()
            .map(|a| a.caps.len())
            .sum::<usize>();
        state.security = panel::SecurityIndicators {
            microphone: security_snapshot.active(luna::security::Capability::Microphone),
            camera: security_snapshot.active(luna::security::Capability::Camera),
            network: security_snapshot
                .prompts
                .iter()
                .any(|p| p.capability == luna::security::Capability::Network)
                || security_snapshot.activities.iter().any(|a| {
                    a.caps.contains(&luna::security::Capability::Network)
                        && a.status != luna::security::Status::Allowed
                }),
            alert: security_snapshot.alert(),
        };

        // Podświetlenie pozycji pod kursorem w launcherze/popupie wymaga reakcji na
        // ruch myszy. Włączamy to tylko, gdy coś jest otwarte — w spoczynku ruch
        // kursora nie wywołuje wtedy żadnych commitów bufora (patrz `libluna-platform`).
        frame.set_motion_redraw(
            (animating_popup != ActivePopup::None && target_progress > 0.0) || security_details,
        );

        if !bus_started {
            bus_started = true;
            let slot = std::sync::Arc::clone(&bus_slot);
            let ready = std::sync::Arc::clone(&bus_ready);
            let waker = frame.waker();
            std::thread::spawn(move || {
                let bus = NotificationsBus::spawn(waker);
                if let Ok(mut g) = slot.lock() {
                    *g = bus;
                }
                ready.store(true, std::sync::atomic::Ordering::Relaxed);
            });
        }
        // Nazwa mogła zostać zwolniona przez stary proces albo magistrala wstała
        // później niż powłoka — ponawiamy rejestrację co kilka sekund.
        if bus_ready.load(std::sync::atomic::Ordering::Relaxed) {
            let missing = bus_slot
                .lock()
                .map(|slot| slot.as_ref().map(|bus| !bus.is_connected()).unwrap_or(true))
                .unwrap_or(true);
            if missing && Instant::now() >= bus_retry {
                bus_retry = Instant::now() + std::time::Duration::from_secs(5);
                bus_ready.store(false, std::sync::atomic::Ordering::Relaxed);
                let slot = std::sync::Arc::clone(&bus_slot);
                let ready = std::sync::Arc::clone(&bus_ready);
                let waker = frame.waker();
                std::thread::spawn(move || {
                    let bus = NotificationsBus::spawn(waker);
                    if let Ok(mut g) = slot.lock() {
                        *g = bus;
                    }
                    ready.store(true, std::sync::atomic::Ordering::Relaxed);
                });
            }
        }
        if !tray_started {
            tray_started = true;
            let slot = std::sync::Arc::clone(&tray_slot);
            let ready = std::sync::Arc::clone(&tray_ready);
            let waker = frame.waker();
            std::thread::spawn(move || {
                let bus = luna::tray::TrayBus::spawn(waker);
                if let Ok(mut g) = slot.lock() {
                    *g = bus;
                }
                ready.store(true, std::sync::atomic::Ordering::Relaxed);
            });
        }
        // The watcher name can disappear when the session bus restarts or a
        // stale process releases it. Rebuild the watcher instead of leaving the
        // tray permanently empty.
        //
        // Nazwa watchera może zniknąć po restarcie magistrali albo zwolnieniu
        // przez stary proces. Odbudowujemy watcher zamiast pustego traya.
        if tray_ready.load(std::sync::atomic::Ordering::Relaxed) && Instant::now() >= tray_retry {
            // Check health at most once per five seconds; a D-Bus round trip per
            // frame would be far too expensive.
            //
            // Sprawdzamy zdrowie najwyżej raz na pięć sekund; zapytanie D-Bus
            // w każdej klatce byłoby zbyt kosztowne.
            tray_retry = Instant::now() + std::time::Duration::from_secs(5);
            let missing = tray_slot
                .lock()
                .map(|slot| slot.as_ref().map(|bus| !bus.is_healthy()).unwrap_or(true))
                .unwrap_or(true);
            if missing {
                tray_ready.store(false, std::sync::atomic::Ordering::Relaxed);
                let slot = std::sync::Arc::clone(&tray_slot);
                let ready = std::sync::Arc::clone(&tray_ready);
                let waker = frame.waker();
                std::thread::spawn(move || {
                    let bus = luna::tray::TrayBus::spawn(waker);
                    if let Ok(mut g) = slot.lock() {
                        *g = bus;
                    }
                    ready.store(true, std::sync::atomic::Ordering::Relaxed);
                });
            }
        }
        if tray_ready.load(std::sync::atomic::Ordering::Relaxed) {
            with_tray(&tray_slot, |b| state.tray = b.items());
        }
        if bus_ready.load(std::sync::atomic::Ordering::Relaxed) {
            with_notifications(&bus_slot, |b| {
                for inc in b.drain() {
                    if dnd {
                        // Tryb „nie przeszkadzać”: nie pokazujemy toasta, ale wpis
                        // zostaje w centrum powiadomień (klik w zegar).
                        let mut n = notification_from(inc);
                        let id = n.id;
                        // Sygnał zamknięcia leci od razu — wpis nie jest już „aktywny”.
                        n.closed = true;
                        notes.record(n);
                        unseen += 1;
                        b.signal_closed(id, 2);
                        if stats {
                            eprintln!("luna-shell: powiadomienie pominięte (DND)");
                        }
                    } else {
                        if stats {
                            eprintln!(
                                "luna-shell: powiadomienie [{}]: {}",
                                inc.app_name, inc.summary
                            );
                        }
                        notes.push(notification_from(inc));
                        unseen += 1;
                    }
                }
                // `CloseNotification` od aplikacji: usuwamy toast i wpis historii,
                // a nadawca dostaje `NotificationClosed` z powodem 3.
                for id in b.drain_closed() {
                    notes.remove_by_id(id);
                    b.signal_closed(id, 3);
                    if stats {
                        eprintln!("luna-shell: CloseNotification {id}");
                    }
                }
            });
        }

        // Zrzuty ekranu zapisane przez Selene: pokazujemy toast z nazwą pliku.
        // Nie zależymy od zewnętrznego `notify-send`, którego często nie ma.
        //
        // Screenshots saved by Selene: show a toast with the file name. We do not
        // rely on the external `notify-send`, which is often missing.
        if let Ok(mut pending) = screenshot_queue.lock() {
            for path in pending.drain(..) {
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or(path);
                let mut notification = Notification::new(
                    i18n.borrow().tr("Screenshot").to_owned(),
                    i18n.borrow().tr("Screenshot saved").to_owned(),
                    name,
                )
                .with_icon(IconName::Image);
                notification.timeout = 4.0;
                if dnd {
                    // „Nie przeszkadzać”: wpis trafia tylko do centrum powiadomień.
                    //
                    // Do Not Disturb: the entry only goes to the notification center.
                    notification.closed = true;
                    notes.record(notification);
                } else {
                    notes.push(notification);
                }
                unseen += 1;
            }
        }

        // Nagrywanie ekranu: start, zapis pliku albo błąd — wszystko jako toast.
        //
        // Screen recording: start, saved file or error — all as a toast.
        if let Ok(mut pending) = record_queue.lock() {
            for event in pending.drain(..) {
                let (summary, body, icon) = match event {
                    RecordEvent::Started(path) => (
                        i18n.borrow().tr("Recording started").to_owned(),
                        file_name(&path),
                        IconName::Record,
                    ),
                    RecordEvent::Stopped(path) => (
                        i18n.borrow().tr("Recording saved").to_owned(),
                        file_name(&path),
                        IconName::Video,
                    ),
                    RecordEvent::Error(message) => (
                        i18n.borrow().tr("Recording failed").to_owned(),
                        message,
                        IconName::Info,
                    ),
                };
                let mut notification = Notification::new(
                    i18n.borrow().tr("Screen recording").to_owned(),
                    summary,
                    body,
                )
                .with_icon(icon);
                notification.timeout = 4.0;
                if dnd {
                    notification.closed = true;
                    notes.record(notification);
                } else {
                    notes.push(notification);
                }
                unseen += 1;
            }
        }

        // Podglądy okien: dekodujemy tylko odpowiedź dla bieżącego żądania.
        //
        // Window previews: decode only the reply for the current request.
        if let Ok(mut pending) = preview_queue.lock() {
            // The preview file is reused, so only the newest reply that matches
            // the current token is read; older queued replies point at the same
            // file and must not delete it before the read.
            //
            // Plik podglądu jest wielokrotnie używany, więc czytamy tylko
            // najnowszą odpowiedź pasującą do bieżącego tokenu; starsze wpisy
            // wskazują ten sam plik i nie mogą go usunąć przed odczytem.
            let chosen = pending
                .iter()
                .rposition(|(nonce, _)| *nonce == preview_nonce)
                .map(|index| pending.remove(index));
            pending.clear();
            if let Some((nonce, path)) = chosen {
                if let Some(bytes) = read_preview_file(std::path::Path::new(&path)) {
                    if let Some(image) = libluna_render::wallpaper::decode_png(&bytes) {
                        preview_image = Some((nonce, std::sync::Arc::new(image)));
                    }
                }
                let _ = std::fs::remove_file(&path);
            }
        }

        let size = frame.size;
        if prev_surface_size.width > 0.0 && prev_surface_size != size {
            let (dx, dy) = match panel_position {
                PanelPosition::Bottom => (0.0, size.height - prev_surface_size.height),
                PanelPosition::Right => (size.width - prev_surface_size.width, 0.0),
                PanelPosition::Top | PanelPosition::Left => (0.0, 0.0),
            };
            if dx != 0.0 || dy != 0.0 {
                if let Some(menu) = &mut task_menu {
                    menu.rect = shift_rect(menu.rect, dx, dy);
                }
                if let Some(stack) = &mut task_stack {
                    stack.rect = shift_rect(stack.rect, dx, dy);
                    stack.anchor = shift_rect(stack.anchor, dx, dy);
                }
                if let Some(ctx) = &mut tray_context {
                    ctx.rect = shift_rect(ctx.rect, dx, dy);
                }
                if let Some(menu) = &mut app_menu {
                    menu.rect = shift_rect(menu.rect, dx, dy);
                }
            }
        }
        prev_surface_size = size;
        let theme = &frame.theme;
        let text = frame.text;
        let bar = if !any_maximized
            && theme
                .panel
                .float
                .unwrap_or(panel_look == PanelLook::Floating)
        {
            panel::floating_bar(size, THICKNESS, panel_position)
        } else {
            panel::bar_rect(size, THICKNESS, panel_position)
        };
        // Obszar bez paska: launcher, OSD, powiadomienia i widget zegara.
        let content = panel::content_rect(size, THICKNESS, panel_position);

        // Menu zrzutów: pastylka pod górnym panelem, otwierana skrótem z Selene.
        //
        // Screenshot menu: a pill below the top panel, opened by Selene's shortcut.
        if screenshot_menu_requested.swap(false, std::sync::atomic::Ordering::Relaxed) {
            // The same shortcut closes an already-open screenshot menu.
            //
            // Ten sam skrót zamyka już otwarte menu zrzutów.
            let already_open = task_menu.as_ref().is_some_and(|m| m.task == usize::MAX)
                && animating_popup == ActivePopup::TaskMenu
                && target_progress > 0.0;
            if already_open {
                task_menu = None;
                task_menu_hover = None;
                target_progress = 0.0;
            } else {
                let outputs = selene_outputs();
                let mut labels = vec![i18n.borrow().tr("Active screen").to_owned()];
                let mut actions = vec![panel::TaskMenuAction::ScreenshotActive];
                for (index, (name, geometry)) in outputs.iter().enumerate() {
                    // `geometry` is "x,y WxH"; show the resolution next to the name.
                    //
                    // `geometry` to "x,y WxH"; pokazujemy rozdzielczość obok nazwy.
                    let resolution = geometry.split(' ').nth(1).unwrap_or("");
                    let label = if resolution.is_empty() {
                        name.clone()
                    } else {
                        format!("{name} ({resolution})")
                    };
                    labels.push(label);
                    actions.push(panel::TaskMenuAction::ScreenshotOutput(index));
                }
                labels.push(i18n.borrow().tr("All screens").to_owned());
                actions.push(panel::TaskMenuAction::ScreenshotAll);
                labels.push(i18n.borrow().tr("Region").to_owned());
                actions.push(panel::TaskMenuAction::ScreenshotRegion);
                // Nagrywanie: jeden kafelek „Stop” albo trzy warianty startu.
                // Ukryte do czasu ustabilizowania potoku (RECORDING_MENU_ENABLED).
                //
                // Recording: one “Stop” tile, or ways to start. Hidden until the
                // pipeline is stable.
                if RECORDING_MENU_ENABLED {
                    if record_info.is_some() {
                        labels.push(i18n.borrow().tr("Stop recording").to_owned());
                        actions.push(panel::TaskMenuAction::RecordStop);
                    } else {
                        labels.push(i18n.borrow().tr("Record screen").to_owned());
                        actions.push(panel::TaskMenuAction::RecordStart);
                        labels.push(i18n.borrow().tr("Record with audio").to_owned());
                        actions.push(panel::TaskMenuAction::RecordStartAudio);
                        labels.push(i18n.borrow().tr("Record region").to_owned());
                        actions.push(panel::TaskMenuAction::RecordRegion);
                        labels.push(i18n.borrow().tr("Record region with audio").to_owned());
                        actions.push(panel::TaskMenuAction::RecordRegionAudio);
                    }
                }
                let rect =
                    panel::screenshot_pill_rect_at(bar, panel_position, &labels, theme, text);
                task_menu = Some(TaskMenuState {
                    task: usize::MAX,
                    title: String::new(),
                    rect,
                    labels,
                    actions,
                    outputs: outputs.into_iter().map(|(name, _)| name).collect(),
                });
                task_menu_hover = None;
                animating_popup = ActivePopup::TaskMenu;
                target_progress = 1.0;
            }
        }

        // Język mógł zmienić się w Ustawieniach — odbuduj etykiety, które są cachowane.
        let language = i18n.borrow().language_code().to_owned();
        if language != ui_language {
            ui_language = language;
            // Nazwy aplikacji pochodzą z `Name[lang]` w plikach `.desktop` —
            // po zmianie języka trzeba je wczytać ponownie.
            if reload_apps(&mut apps, &mut launcher, true, &i18n) {
                apps_stamp = luna::apps::stamp();
                app_menu = None;
                app_menu_hover = None;
            }
        }

        // Instalacja pakietu w Sklepie dopisuje plik `.desktop` — porównujemy tani
        // znacznik katalogów i przebudowujemy listę bez restartu powłoki. Sprawdzamy
        // najwyżej raz na sekundę, żeby nie statować setek plików co klatkę.
        if Instant::now() >= apps_checked {
            apps_checked = Instant::now() + std::time::Duration::from_secs(1);
            let stamp = luna::apps::stamp();
            if stamp != apps_stamp {
                apps_stamp = stamp;
                if reload_apps(&mut apps, &mut launcher, false, &i18n) {
                    app_menu = None;
                    app_menu_hover = None;
                    if stats {
                        eprintln!(
                            "luna-shell: odświeżono listę aplikacji ({} pozycji)",
                            apps.len()
                        );
                    }
                }
            }
        }

        // Zegar i data — format z Ustawień zegara (ten sam `clock.conf`).
        if date_format_checked.elapsed() >= std::time::Duration::from_secs(2) {
            date_format_checked = Instant::now();
            date_format = DateFormat::load();
        }
        let (clock, date, today_year, today_month, today_day) =
            now_clock_full(&date_format, &i18n.borrow());
        state.clock = clock;
        state.date = date;

        // Aplikacja `luna-clock` mogła dodać/zmienić wydarzenia — odśwież plan dnia.
        let events_stamp = calendar::stamp();
        if events_stamp != calendar_stamp {
            calendar_stamp = events_stamp;
            calendar_events = calendar::load_events();
        }

        let activity_stamp = clock_state::stamp();
        if activity_stamp != clock_activity_stamp {
            clock_activity_stamp = activity_stamp;
            clock_activity = ClockActivity::load();
        }
        let clock_now = clock_state::now_unix();
        let clock_widget_rect = if animating_popup == ActivePopup::None || target_progress <= 0.0 {
            clock_activity
                .as_ref()
                .and_then(|activity| clock_widget::visible_rect_in(content, activity, clock_now))
        } else {
            None
        };

        // Minutnik zamkniętej aplikacji właśnie się skończył — pokaż lokalne powiadomienie.
        // Zakończony minutnik znika z widgetu (trafia do historii powiadomień).
        if clock_activity
            .as_ref()
            .is_some_and(|activity| !activity.is_app_running())
        {
            if let Some(timer) = clock_activity.as_ref().and_then(|a| a.timer.as_ref()) {
                if timer.running
                    && timer.end_unix <= clock_now
                    && notified_timer_end != Some(timer.end_unix)
                {
                    let notification = Notification::new(
                        "Luna Clock",
                        i18n.borrow().tr("Timer finished").to_owned(),
                        "",
                    )
                    .with_icon(IconName::Clock);
                    if dnd {
                        notes.record(notification);
                    } else {
                        notes.push(notification);
                    }
                    if calendar::timer_sound_enabled() {
                        libluna_core::sound::play_timer_alarm();
                    }
                    notified_timer_end = Some(timer.end_unix);
                }
            }

            // Zakończony minutnik znika także ze stanu widgetu — zostaje w powiadomieniach.
            if let Some(activity) = clock_activity.as_mut() {
                if activity
                    .timer
                    .as_ref()
                    .is_some_and(|timer| timer.is_finished(clock_now))
                {
                    activity.timer = None;
                    let _ = activity.save();
                }
            }
        }

        let schedule_stamp = ThemeSchedule::stamp();
        if schedule_stamp != theme_schedule_stamp {
            theme_schedule_stamp = schedule_stamp;
            theme_schedule = ThemeSchedule::load();
            // Ten sam `clock.conf` wybiera kraj świąt w panelu.
            holiday_country = calendar::preferred_country();
        }
        theme_schedule.apply(luna::theme_schedule::current_hour());

        state.title.clear();
        if let Some(tl) = &toplevels {
            let tasks = tl.tasks();
            if stats && tasks.len() != state.tasks.len() {
                eprintln!(
                    "luna-shell: taskbar: {} okien: {}",
                    tasks.len(),
                    tasks
                        .iter()
                        .map(|t| t.title.as_str())
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
            }
            state.tasks = tasks;
        } else {
            state.tasks.clear();
        }

        // Stan systemu
        if let Ok(sys) = system.lock() {
            state.user = sys.user.clone();
            state.toggles = build_toggles(&sys, &i18n.borrow());
            battery_state = sys.battery;
            bluetooth_state = sys.bluetooth;
            audio_sink = sys.audio_sink.clone();
            let sync_now = Instant::now();
            let dragging_volume = matches!(
                slider_drag,
                Some(SliderDrag::QuickVolume | SliderDrag::PopupVolume)
            );
            let dragging_brightness = matches!(slider_drag, Some(SliderDrag::QuickBrightness));
            if let Some((v, m)) = sys.volume {
                let pending = volume_sync_until.is_some_and(|t| sync_now < t);
                let matches_local = v == volume_pct && m == volume_muted;
                if !dragging_volume && (!pending || matches_local) {
                    volume_pct = v;
                    volume_muted = m;
                    volume_sync_until = None;
                }
            } else if !dragging_volume && volume_sync_until.is_some_and(|t| sync_now >= t) {
                volume_sync_until = None;
            }
            let brightness_pending = brightness_sync_until.is_some_and(|t| sync_now < t);
            if !dragging_brightness && (!brightness_pending || sys.brightness == brightness_state) {
                brightness_state = sys.brightness;
                brightness_sync_until = None;
            }
            if let Some(profile) = &sys.power_profile {
                power_saver = profile == "power-saver";
            }
        }
        // Awatar: reakcja na zmianę w Ustawieniach bez restartu powłoki.
        if avatar_login != state.user
            || avatar_checked.map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(2))
        {
            avatar_login = state.user.clone();
            avatar_checked = Some(Instant::now());
            avatar_cache.refresh(&state.user);
            state.avatar = avatar_cache.image();
        }
        // Jednorazowe zastosowanie zapisanego trybu oszczędzania. Preferujemy
        // `power-profiles-daemon`; bez niego ograniczamy tempo prezentacji kompozytora.
        if !power_sent {
            power_sent = true;
            if luna::system::ppd_available() {
                if power_saver {
                    luna::system::set_power_profile("power-saver");
                }
            } else if power_saver {
                control_send("power-saver 1");
            }
        }
        // Dostępność night lightu ogłasza kompozytor plikiem `luna-gamma`.
        if night_checked.map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(1)) {
            night_checked = Some(Instant::now());
            night_available = std::env::var_os("XDG_RUNTIME_DIR")
                .map(|rt| std::path::Path::new(&rt).join("luna-gamma"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| s.trim() == "1")
                .unwrap_or(false);
            if night_available && !night_sent {
                night_sent = true;
                if stats {
                    eprintln!("luna-shell: night light → {night_light}%");
                }
                control_send(&format!("night-light {night_light}"));
            }
        }
        // Lista sieci z wątku skanującego jest czytana bezpośrednio przy rysowaniu
        // i obsłudze kliknięć (świeża po `refresh()` przy otwarciu popupu).

        // Przestrzenie robocze
        match &workspaces {
            Some(ws) => {
                let list = ws.list();
                state.workspaces = list.len();
                state.current_ws = list.iter().position(|w| w.active).unwrap_or(0);
            }
            None => {
                state.workspaces = 0;
                state.current_ws = 0;
            }
        }

        // OSD głośności
        let (vseq, vvol) = volume.current();
        if let (Some(prev), Some((pct, muted))) = (vol_seq, vvol) {
            if vseq != prev {
                let sync_now = Instant::now();
                let dragging_volume = matches!(
                    slider_drag,
                    Some(SliderDrag::QuickVolume | SliderDrag::PopupVolume)
                );
                let pending = volume_sync_until.is_some_and(|t| sync_now < t);
                let matches_local = pct == volume_pct && muted == volume_muted;
                if !dragging_volume && (!pending || matches_local) {
                    volume_pct = pct;
                    volume_muted = muted;
                    volume_sync_until = None;
                    osd.icon = IconName::Volume;
                    osd.show(
                        luna::volume::label(&i18n.borrow(), muted),
                        pct as f64 / 100.0,
                    );
                }
            }
        }
        vol_seq = Some(vseq);

        // OSD przestrzeni roboczych
        if state.workspaces > 0 {
            if let Some(prev) = last_ws {
                if prev != state.current_ws {
                    osd.icon = IconName::Grid;
                    let frac = (state.current_ws + 1) as f64 / state.workspaces as f64;
                    osd.show(
                        i18n.borrow().tr_args(
                            "Workspace {n}",
                            &[("n", &(state.current_ws + 1).to_string())],
                        ),
                        frac,
                    );
                }
            }
            last_ws = Some(state.current_ws);
        }

        // Otwieranie/zamykanie **bez animacji wysuwania**: przy software'owym
        // kompozytorze „slide” wyglądał jak szarpanie (popup przesuwał się o 28 px
        // bez zanikania, po czym nagle znikał). Stan jest teraz natychmiastowy;
        // `anim_progress` zostaje jako stan 0/1 dla rysowania poniżej.
        let _ = anim_progress;
        anim_progress = target_progress;
        if anim_progress == 0.0 {
            animating_popup = ActivePopup::None;
        }
        state.active_indicator = match (animating_popup, target_progress > 0.0) {
            (ActivePopup::Volume, true) => Some(IndicatorKind::Volume),
            (ActivePopup::Wifi, true) => Some(IndicatorKind::Network),
            (ActivePopup::Notifications, true) => Some(IndicatorKind::Notifications),
            (ActivePopup::Quick, true) => Some(IndicatorKind::User),
            _ => None,
        };
        // Obsługa poleceń z pływającego Docka (tryb Rozdzielony).
        if let Some(bridge) = &dock_bridge {
            for cmd in bridge.take_commands() {
                match cmd {
                    DockCommand::ToggleLauncher => {
                        let just_dismissed = launcher_dismissed_at
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(180));
                        if animating_popup == ActivePopup::Launcher && target_progress > 0.0 {
                            target_progress = 0.0;
                        } else if !just_dismissed {
                            animating_popup = ActivePopup::Launcher;
                            caret_epoch = Instant::now();
                            target_progress = 1.0;
                        }
                    }
                    DockCommand::ActivateTask(idx) => {
                        if let Some(tl) = &toplevels {
                            tl.activate(idx);
                        }
                    }
                    DockCommand::LaunchApp(idx) => {
                        if let Some(app) = apps.get(idx) {
                            launch_app_entry(&mut launcher, app);
                        }
                    }
                }
            }
            let dsig = dock_sync_signature(apps_stamp, &launcher.pinned, &state.tasks);
            if dsig != last_dock_sig {
                last_dock_sig = dsig;
                let launcher_lbl = i18n.borrow().tr("Applications").to_owned();
                let dock_items =
                    panel::build_dock_items(&apps, &launcher.pinned, &state.tasks, &launcher_lbl);
                bridge.set_items(dock_items);
            }
        }
        // Global Menu na górnym pasku (zawsze w trybie Rozdzielony lub gdy włączone w Ustawieniach).
        let active_global_menu =
            if panel_settings.shows_global_menu() && panel_position.is_horizontal() {
                let active = global_menu_client.as_ref().and_then(|c| c.current());
                let gm = active
                    .as_ref()
                    .map(|a| a.menu.clone())
                    .unwrap_or_else(|| libluna_core::GlobalMenu::new("Luna"));
                state.global_menu = Some(gm);
                if animating_popup != ActivePopup::GlobalMenu || target_progress <= 0.0 {
                    global_menu_open = None;
                    global_menu_hover = None;
                }
                state.global_menu_open = global_menu_open;
                active
            } else {
                state.global_menu = None;
                state.global_menu_open = None;
                global_menu_open = None;
                global_menu_hover = None;
                None
            };
        launcher.caret_visible =
            ((Instant::now().duration_since(caret_epoch).as_millis() / 530) % 2) == 0;

        // Launcher trzyma się krawędzi, przy której stoi panel (góra/dół/lewo/prawo)
        // i jest wyśrodkowany wzdłuż niej.
        let larea = panel::launcher_rect_for(content, panel_position);

        // Prostokąty przycisków paska
        let burger = panel::burger_rect_at(bar, panel_position, &frame.theme);
        let clock_r = panel::clock_rect_at(bar, panel_position, &frame.theme, text, &state);

        // Tekst do schowka z menu aplikacji — kopiujemy **po** zdarzeniach, żeby nie
        // kolidować z pożyczonym motywem/sceną bieżącej klatki.
        let mut clipboard_pending: Option<String> = None;

        // ── Obsługa zdarzeń wejścia ──
        for ev in frame.events {
            hover.handle_event(ev);
            match ev {
                // Utrata fokusu klawiatury (`wl_keyboard.leave`) po kliknięciu innego okna
                // lub pulpitu zamyka otwarty launcher niezależnie od kanału `luna-shell.sock`.
                Event::Window(libluna_core::WindowEvent::Focused(false)) => {
                    if animating_popup == ActivePopup::Launcher && target_progress > 0.0 {
                        target_progress = 0.0;
                    }
                }
                // Kursor opuścił powierzchnię — czyścimy też hover listy aplikacji.
                Event::PointerLeave => {
                    launcher.hover = None;
                    app_menu_hover = None;
                    clock_widget_hover = false;
                }
                // ESC zamyka okno szczegółów / menu / launcher. Prośby o zgodę
                // są powiadomieniami — wybiera się je akcjami na toaście.
                Event::Key(ke) if ke.state == ButtonState::Pressed && ke.keysym == 0xff1b => {
                    if security_details {
                        security_details = false;
                    } else if app_menu.is_some() {
                        app_menu = None;
                        app_menu_hover = None;
                    } else if task_stack.is_some() {
                        task_stack = None;
                    } else if animating_popup == ActivePopup::Launcher
                        && !launcher.search.is_empty()
                    {
                        launcher.clear_search();
                        launcher_scroll_target = 0.0;
                    } else if animating_popup != ActivePopup::None {
                        target_progress = 0.0;
                    }
                }

                // Gdy otwarte są szczegóły bezpieczeństwa, klawiatura nie steruje
                // launcherem pod spodem.
                Event::Key(ke) if ke.state == ButtonState::Pressed && security_details => {
                    let _ = ke;
                }

                // Klawiatura w menu kontekstowym aplikacji: strzałki wybierają
                // pozycję, Enter ją uruchamia, Esc (wyżej) zamyka menu.
                Event::Key(ke)
                    if ke.state == ButtonState::Pressed
                        && app_menu.is_some()
                        && target_progress > 0.0 =>
                {
                    match ke.keysym {
                        0xff52 | 0xff54 => {
                            let step = if ke.keysym == 0xff52 { -1 } else { 1 };
                            if let Some(menu) = &app_menu {
                                app_menu_hover = app_menu_step(&menu.rows, app_menu_hover, step);
                            }
                        }
                        0xff0d | 0xff8d => {
                            if let (Some(menu), Some(row)) = (&app_menu, app_menu_hover) {
                                if let (Some(action), Some(app)) = (
                                    menu.rows.get(row).and_then(|r| r.action),
                                    apps.get(menu.app),
                                ) {
                                    match perform_app_menu(action, app, &mut launcher) {
                                        AppMenuEffect::CopyCommand(text) => {
                                            clipboard_pending = Some(text)
                                        }
                                        AppMenuEffect::CloseLauncher => target_progress = 0.0,
                                        AppMenuEffect::None => {}
                                    }
                                }
                            }
                            app_menu = None;
                            app_menu_hover = None;
                        }
                        // Każdy inny klawisz zamyka menu i nie wpada do wyszukiwania.
                        _ => {
                            app_menu = None;
                            app_menu_hover = None;
                        }
                    }
                }

                // Nawigacja klawiaturą i wyszukiwanie w launcherze
                Event::Key(ke)
                    if ke.state == ButtonState::Pressed
                        && animating_popup == ActivePopup::Launcher
                        && target_progress > 0.0 =>
                {
                    match ke.keysym {
                        0xff08 => {
                            // BackSpace — usuwa znak z pola wyszukiwania
                            launcher.search.pop();
                            launcher.category = LauncherCategory::All;
                            launcher.scroll = 0.0;
                            launcher_scroll_target = 0.0;
                            launcher.selected = Some(0);
                            launcher.hover = None;
                        }
                        0xff1b => {
                            // Escape zamyka launcher — tak samo jak klik poza kartą.
                            // Escape closes the launcher, just like clicking outside.
                            target_progress = 0.0;
                        }
                        0xff52 | 0xff54 | 0xff55 | 0xff56 => {
                            let dy = match ke.keysym {
                                0xff52 => -1,
                                0xff54 => 1,
                                0xff55 => -5, // PageUp
                                _ => 5,       // PageDown
                            };
                            let entries = launcher.entries_cached(&apps);
                            launcher.navigate_entries(&entries, dy);
                            panel::ensure_selection_visible(
                                &apps,
                                &mut launcher,
                                larea,
                                &frame.theme,
                                text,
                            );
                            launcher_scroll_target = launcher.scroll;
                        }
                        0xff51 | 0xff53 => {
                            // Lewo/prawo przełącza chipy kategorii (gdy pasek chipów jest widoczny).
                            //
                            // Left/right cycle the category chips while the chip row is visible.
                            if launcher.search.trim().is_empty() {
                                let dx = if ke.keysym == 0xff51 { -1 } else { 1 };
                                launcher.cycle_category(&apps, dx);
                                launcher_scroll_target = 0.0;
                            }
                        }
                        0xff0d | 0xff8d => {
                            let entries = launcher.entries_cached(&apps);
                            if let Some(index) = launcher.selected_entry_index(&entries) {
                                let close = activate_launcher_entry(
                                    &mut launcher,
                                    &apps,
                                    &entries[index],
                                    &mut clipboard_pending,
                                );
                                if close {
                                    target_progress = 0.0;
                                }
                            }
                        }
                        _ => {
                            // Najpierw **tekst z xkb** (obsługuje Shift, AltGr, martwe
                            // klawisze i kompozycję): „ ”, —, €, ą… Wcześniejsze mapowanie
                            // keysym→znak znało tylko ASCII/Latin-1/Extended-A, więc np.
                            // cudzysłowy drukarskie (keysym 0x0ad2) były po cichu gubione.
                            if ke.modifiers.logo || ke.modifiers.ctrl {
                                continue;
                            }
                            let mut typed = false;
                            if let Some(text) = &ke.text {
                                for c in text.chars().filter(|c| !c.is_control()) {
                                    launcher.search.push(c);
                                    typed = true;
                                }
                            } else if let Some(c) = keysym_to_char(ke.keysym) {
                                launcher.search.push(c);
                                typed = true;
                            }
                            if typed {
                                launcher.category = LauncherCategory::All;
                                launcher.scroll = 0.0;
                                launcher_scroll_target = 0.0;
                                launcher.selected = Some(0);
                                launcher.hover = None;
                                if stats {
                                    eprintln!("luna-shell: szukaj: {:?}", launcher.search);
                                }
                            }
                        }
                    }
                }

                // 1) Przewijanie listy lub kart w launcherze.
                // `se.notches_y()` przelicza piksele z platformy na „ząbki” kółka.
                // Lista/siatka przewija się płynnie w pikselach; karuzela skacze o kartę.
                Event::Scroll(se) => {
                    // Okno szczegółów bezpieczeństwa blokuje przewijanie treści pod spodem.
                    if security_details {
                        let _ = se;
                        continue;
                    }
                    // Przewinięcie listy zmienia położenie kafli — menu PPM traci kotwicę.
                    if app_menu.is_some() {
                        app_menu = None;
                        app_menu_hover = None;
                    }
                    let notches = se.notches_y();
                    let vertical = se.dy.abs() >= se.dx.abs();
                    let dir = if vertical { se.dy } else { se.dx };
                    if animating_popup == ActivePopup::Launcher && target_progress > 0.0 {
                        if larea.contains(se.position) {
                            let max = panel::launcher_scroll_max(
                                &apps,
                                &launcher,
                                larea,
                                &frame.theme,
                                text,
                            );
                            // Kółko w górę (dy < 0) → płynnie przewijamy listę w górę.
                            let step = notches * LAUNCHER_SCROLL_PER_NOTCH;
                            if frame.theme.reduce_motion {
                                launcher.scroll_by_notches(notches, LAUNCHER_SCROLL_PER_NOTCH, max);
                                launcher_scroll_target = launcher.scroll;
                            } else {
                                launcher_scroll_target =
                                    (launcher_scroll_target + step).clamp(0.0, max);
                            }
                            // Po przewinięciu zawartość pod kursorem mogła się zmienić.
                            launcher.hover = hover.position().and_then(|p| {
                                if larea.contains(p) {
                                    panel::launcher_entry_at(
                                        &apps,
                                        &launcher,
                                        larea,
                                        &frame.theme,
                                        text,
                                        p,
                                    )
                                } else {
                                    None
                                }
                            });
                        }
                    } else if animating_popup == ActivePopup::Calendar && target_progress > 0.0 {
                        // 2) Kółko nad kalendarzem zmienia miesiąc (w górę = następny).
                        let crect = panel::calendar_popup_rect_at(
                            bar,
                            panel_position,
                            &frame.theme,
                            text,
                            &state,
                        );
                        if crect.contains(se.position) && dir != 0.0 {
                            // W dół (dodatnie) → następny miesiąc.
                            if dir > 0.0 {
                                if cal_month == 12 {
                                    cal_month = 1;
                                    cal_year += 1;
                                } else {
                                    cal_month += 1;
                                }
                            } else {
                                if cal_month == 1 {
                                    cal_month = 12;
                                    cal_year -= 1;
                                } else {
                                    cal_month -= 1;
                                }
                            }
                        }
                    } else {
                        // 3) Kółko nad pigułką głośności na pasku reguluje dźwięk
                        let toggles =
                            panel::toggle_rects_at(bar, panel_position, &frame.theme, text, &state);
                        let vol_idx = state
                            .toggles
                            .iter()
                            .position(|t| t.action == ToggleAction::Volume);
                        let is_vol_pill = vol_idx
                            .and_then(|i| toggles.get(i))
                            .map(|r| r.contains(se.position))
                            .unwrap_or(false);
                        if is_vol_pill && dir != 0.0 {
                            // W górę (ujemne) → głośniej; w dół → ciszej.
                            let delta = if dir < 0.0 { 5 } else { -5 };
                            nudge_volume(&mut volume_pct, &mut volume_sync_until, delta);
                        }

                        // 3b) Kółko nad suwakami w Quick Panelu (góra = więcej, dół = mniej).
                        if animating_popup == ActivePopup::Quick
                            && target_progress > 0.0
                            && vertical
                            && se.dy != 0.0
                        {
                            let quick_sections = panel::QuickSections {
                                has_brightness: brightness_state.is_some(),
                                has_media: media.current().is_some(),
                            };
                            let qrect = panel::quick_panel_rect_for(
                                bar,
                                panel_position,
                                &frame.theme,
                                quick_sections,
                            );
                            let ql = panel::quick_layout_for(qrect, &frame.theme, quick_sections);
                            let delta = if se.dy < 0.0 { 5 } else { -5 };
                            if panel::quick_slider_hit_rect(ql.volume).contains(se.position) {
                                nudge_volume(&mut volume_pct, &mut volume_sync_until, delta);
                            } else if let Some(current) = brightness_state {
                                if panel::quick_slider_hit_rect(ql.brightness).contains(se.position)
                                {
                                    let next = (current as i16 + delta as i16).clamp(0, 100) as u8;
                                    local_brightness(
                                        &mut brightness_state,
                                        &mut brightness_sync_until,
                                        next,
                                    );
                                }
                            }
                        }

                        // 3c) Kółko nad suwakiem w popupie głośności.
                        if animating_popup == ActivePopup::Volume
                            && target_progress > 0.0
                            && vertical
                            && se.dy != 0.0
                        {
                            let vrect = panel::volume_popup_rect_at(
                                bar,
                                panel_position,
                                &frame.theme,
                                sound_sources.len(),
                            );
                            if panel::volume_popup_slider_rect(vrect, &frame.theme)
                                .contains(se.position)
                            {
                                let delta = if se.dy < 0.0 { 5 } else { -5 };
                                nudge_volume(&mut volume_pct, &mut volume_sync_until, delta);
                            }
                        }

                        // 4) Kółko nad kropkami przestrzeni roboczych przełącza pulpit
                        let ws_rects = panel::workspace_rects_at(
                            bar,
                            panel_position,
                            &frame.theme,
                            text,
                            &state,
                        );
                        let is_ws_area = ws_rects.iter().any(|r| r.contains(se.position));
                        if is_ws_area && dir != 0.0 {
                            if let Some(ws) = &workspaces {
                                // W dół (dodatnie) → następna przestrzeń.
                                if dir > 0.0 && state.current_ws + 1 < state.workspaces {
                                    ws.activate(state.current_ws + 1);
                                } else if dir < 0.0 && state.current_ws > 0 {
                                    ws.activate(state.current_ws - 1);
                                }
                            }
                        }
                    }
                }

                // Przeciąganie suwaków: wartość z osi X, także gdy kursor
                // wyjedzie pionowo poza tor.
                Event::PointerMotion { position, .. } if slider_drag.is_some() => {
                    match slider_drag {
                        Some(SliderDrag::QuickVolume)
                            if animating_popup == ActivePopup::Quick && target_progress > 0.0 =>
                        {
                            let quick_sections = panel::QuickSections {
                                has_brightness: brightness_state.is_some(),
                                has_media: media.current().is_some(),
                            };
                            let qrect = panel::quick_panel_rect_for(
                                bar,
                                panel_position,
                                &frame.theme,
                                quick_sections,
                            );
                            let value = panel::quick_volume_value_for(
                                qrect,
                                &frame.theme,
                                quick_sections,
                                *position,
                            );
                            local_volume(&mut volume_pct, &mut volume_sync_until, value);
                        }
                        Some(SliderDrag::QuickBrightness)
                            if animating_popup == ActivePopup::Quick && target_progress > 0.0 =>
                        {
                            let quick_sections = panel::QuickSections {
                                has_brightness: brightness_state.is_some(),
                                has_media: media.current().is_some(),
                            };
                            let qrect = panel::quick_panel_rect_for(
                                bar,
                                panel_position,
                                &frame.theme,
                                quick_sections,
                            );
                            let value = panel::quick_brightness_value_for(
                                qrect,
                                &frame.theme,
                                quick_sections,
                                *position,
                            );
                            local_brightness(
                                &mut brightness_state,
                                &mut brightness_sync_until,
                                value,
                            );
                        }
                        Some(SliderDrag::PopupVolume)
                            if animating_popup == ActivePopup::Volume && target_progress > 0.0 =>
                        {
                            let vrect = panel::volume_popup_rect_at(
                                bar,
                                panel_position,
                                &frame.theme,
                                sound_sources.len(),
                            );
                            let value = panel::volume_popup_level(vrect, &frame.theme, *position);
                            local_volume(&mut volume_pct, &mut volume_sync_until, value);
                        }
                        // Popup zamknięty w trakcie przeciągania — koniec gestu.
                        Some(_) => slider_drag = None,
                        None => {}
                    }
                }

                // Hover-scrubbing między pozycjami Global Menu na górnym pasku + podświetlenie listy.
                Event::PointerMotion { position, .. }
                    if animating_popup == ActivePopup::GlobalMenu && target_progress > 0.0 =>
                {
                    if let Some(gm) = &state.global_menu {
                        if let Some(bar_hit) =
                            panel::global_menu_bar_hit(bar, theme, text, &state, gm, *position)
                        {
                            if global_menu_open != Some(bar_hit) {
                                global_menu_open = Some(bar_hit);
                                state.global_menu_open = global_menu_open;
                                global_menu_hover = None;
                            }
                        } else if let Some(target) = global_menu_open {
                            let items = global_menu_items_for(
                                gm,
                                target,
                                active_global_menu.as_ref(),
                                &state.tasks,
                                &i18n.borrow(),
                            );
                            if let Some(anchor) =
                                panel::global_menu_anchor_rect(bar, theme, text, &state, gm, target)
                            {
                                let bounds = Rect::from_size(size);
                                let drop_r = panel::global_menu_dropdown_rect(
                                    anchor, &items, bounds, theme, text,
                                );
                                global_menu_hover =
                                    panel::global_menu_dropdown_hit(drop_r, &items, *position);
                            }
                        }
                    }
                }

                // Ruch kursora nad menu aplikacji — podświetlamy pozycję.
                Event::PointerMotion { position, .. } if app_menu.is_some() => {
                    if let Some(menu) = &app_menu {
                        app_menu_hover = panel::app_menu_item_at(menu.rect, &menu.rows, *position);
                    }
                }

                // Ruch kursora nad launcherem — podświetlamy pozycję pod wskaźnikiem.
                // Hover jest **niezależny** od zaznaczenia klawiatury (`selected`), więc
                // strzałki nie przeskakują, gdy tylko przesuniemy mysz.
                Event::PointerMotion { position, .. }
                    if animating_popup == ActivePopup::Launcher && target_progress > 0.0 =>
                {
                    launcher.hover = if larea.contains(*position) {
                        panel::launcher_entry_at(
                            &apps,
                            &launcher,
                            larea,
                            &frame.theme,
                            text,
                            *position,
                        )
                    } else {
                        None
                    };
                }

                // Podświetlenie pozycji menu kontekstowego taskbara.
                Event::PointerMotion { position, .. }
                    if animating_popup == ActivePopup::TaskMenu && target_progress > 0.0 =>
                {
                    if let Some(menu) = &task_menu {
                        task_menu_hover = if menu.task == usize::MAX {
                            panel::screenshot_chip_at(
                                menu.rect,
                                &menu.labels,
                                theme,
                                text,
                                *position,
                            )
                        } else {
                            panel::task_menu_item_at(menu.rect, menu.labels.len(), *position)
                        };
                    }
                }

                // Podświetlenie wiersza w centrum powiadomień (dzwonek na pasku).
                Event::PointerMotion { position, .. }
                    if animating_popup == ActivePopup::Notifications && target_progress > 0.0 =>
                {
                    let nrect = panel::notification_center_rect_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        notes.history_len(),
                    );
                    notify_hover = match panel::notification_center_hit(
                        nrect,
                        &frame.theme,
                        notes.history_len(),
                        *position,
                    ) {
                        Some(panel::NotificationHit::Row(row)) => Some(row),
                        _ => None,
                    };
                }

                // PPM na aplikacji w launcherze — menu kontekstowe (ulubione, administrator,
                // Sklep/odinstalowanie, kopiowanie polecenia). Launcher zostaje otwarty.
                // **Musi być przed** ogólnym PPM taskbara (ten zamyka każdy popup).
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Pressed
                        && pe.button == PointerButton::Right
                        && animating_popup == ActivePopup::Launcher
                        && target_progress > 0.0 =>
                {
                    if let Some(entry_index) = panel::launcher_entry_at(
                        &apps,
                        &launcher,
                        larea,
                        &frame.theme,
                        text,
                        pe.position,
                    ) {
                        let entries = launcher.entries_cached(&apps);
                        if let Some(panel::LauncherEntry::App { index }) = entries.get(entry_index)
                        {
                            let app_index = *index;
                            if let Some(anchor) = panel::launcher_entry_rect(
                                &apps,
                                &launcher,
                                larea,
                                &frame.theme,
                                text,
                                entry_index,
                            ) {
                                let rows = app_menu_rows(
                                    &apps[app_index],
                                    launcher.is_pinned(&apps[app_index]),
                                );
                                let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
                                let rect =
                                    panel::app_menu_rect(anchor, &rows, bounds, &frame.theme);
                                app_menu = Some(AppMenuState {
                                    app: app_index,
                                    rect,
                                    rows,
                                });
                                app_menu_hover = None;
                                if stats {
                                    eprintln!(
                                        "luna-shell: menu aplikacji {:?}",
                                        apps[app_index].name
                                    );
                                }
                            }
                        } else {
                            app_menu = None;
                            app_menu_hover = None;
                        }
                    } else if larea.contains(pe.position) {
                        // PPM na pustym tle launchera tylko zamyka menu.
                        app_menu = None;
                        app_menu_hover = None;
                    } else {
                        // PPM poza launcherem zamyka menu i launcher.
                        app_menu = None;
                        app_menu_hover = None;
                        target_progress = 0.0;
                    }
                }

                // PPM na przycisku okna — menu kontekstowe (pokaż/zamknij/przenieś).
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Pressed && pe.button == PointerButton::Right =>
                {
                    if let Some(hit) = panel::tray_at_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        text,
                        &state,
                        pe.position,
                    ) {
                        match hit {
                            panel::TrayHit::Overflow => {
                                animating_popup = ActivePopup::Tray;
                                target_progress = 1.0;
                            }
                            panel::TrayHit::Icon(i) => {
                                if let Some(item) = state.tray.get(i).cloned() {
                                    let anchor = panel::tray_layout_at(
                                        bar,
                                        panel_position,
                                        &frame.theme,
                                        text,
                                        &state,
                                    )
                                    .icons
                                    .iter()
                                    .find(|(_, index)| *index == i)
                                    .map(|(rect, _)| *rect)
                                    .unwrap_or_else(|| {
                                        Rect::from_xywh(
                                            pe.position.x - 11.0,
                                            bar.y(),
                                            panel::TRAY_ICON,
                                            THICKNESS,
                                        )
                                    });
                                    if let Some(rows) = tray_menu_for(&tray_slot, &item) {
                                        let rect = panel::tray_context_rect_at(
                                            anchor,
                                            panel_position,
                                            &rows,
                                            &frame.theme,
                                        );
                                        tray_context = Some(TrayContextState { item, rows, rect });
                                        animating_popup = ActivePopup::TrayContext;
                                        target_progress = 1.0;
                                    } else {
                                        // Aplikacja bez DBusMenu — próbujemy jej własne menu.
                                        with_tray(&tray_slot, |bus| {
                                            bus.context_menu(
                                                &item,
                                                pe.position.x as i32,
                                                pe.position.y as i32,
                                            )
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        let idx = panel::task_at_at(
                            bar,
                            panel_position,
                            &frame.theme,
                            text,
                            &state,
                            pe.position,
                        );
                        if let Some(i) = idx {
                            if let Some(task) = state.tasks.get(i) {
                                let first = if task.minimized {
                                    panel::TaskMenuAction::Show
                                } else {
                                    panel::TaskMenuAction::Minimize
                                };
                                let mut actions = vec![first];
                                // Maksymalizacja/przywrócenie ma sens tylko dla widocznego okna.
                                if !task.minimized {
                                    actions.push(if task.maximized {
                                        panel::TaskMenuAction::Restore
                                    } else {
                                        panel::TaskMenuAction::Maximize
                                    });
                                }
                                actions.push(panel::TaskMenuAction::Close);
                                // Pozycje „przenieś” tylko gdy kompozytor zgłasza przestrzenie.
                                for ws in 0..state.workspaces {
                                    actions.push(panel::TaskMenuAction::MoveTo(ws));
                                }
                                let labels: Vec<String> = actions
                                    .iter()
                                    .map(|a| match a {
                                        panel::TaskMenuAction::Show => {
                                            i18n.borrow().tr("Show").to_owned()
                                        }
                                        panel::TaskMenuAction::Minimize => {
                                            i18n.borrow().tr("Hide").to_owned()
                                        }
                                        panel::TaskMenuAction::Maximize => {
                                            i18n.borrow().tr("Maximize").to_owned()
                                        }
                                        panel::TaskMenuAction::Restore => {
                                            i18n.borrow().tr("Restore").to_owned()
                                        }
                                        panel::TaskMenuAction::Close => {
                                            i18n.borrow().tr("Close").to_owned()
                                        }
                                        panel::TaskMenuAction::MoveTo(ws) => i18n.borrow().tr_args(
                                            "Move to workspace {n}",
                                            &[("n", &(ws + 1).to_string())],
                                        ),
                                        panel::TaskMenuAction::ScreenshotActive
                                        | panel::TaskMenuAction::ScreenshotAll
                                        | panel::TaskMenuAction::ScreenshotOutput(_)
                                        | panel::TaskMenuAction::ScreenshotRegion
                                        | panel::TaskMenuAction::RecordStart
                                        | panel::TaskMenuAction::RecordStartAudio
                                        | panel::TaskMenuAction::RecordRegion
                                        | panel::TaskMenuAction::RecordRegionAudio
                                        | panel::TaskMenuAction::RecordStop => String::new(),
                                    })
                                    .collect();
                                if stats {
                                    eprintln!(
                                        "luna-shell: task menu {:?} → {:?} {:?}",
                                        task.title, actions, labels
                                    );
                                }
                                let rects = panel::task_rects_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    text,
                                    &state,
                                );
                                let anchor = rects.get(i).copied().unwrap_or_else(|| {
                                    Rect::from_xywh(
                                        pe.position.x - 40.0,
                                        bar.y(),
                                        80.0,
                                        bar.height(),
                                    )
                                });
                                let rect = panel::task_menu_rect_at(
                                    anchor,
                                    bar,
                                    panel_position,
                                    actions.len(),
                                    &frame.theme,
                                );
                                task_menu = Some(TaskMenuState {
                                    task: i,
                                    title: task.title.clone(),
                                    rect,
                                    labels,
                                    actions,
                                    outputs: Vec::new(),
                                });
                                task_menu_hover = None;
                                animating_popup = ActivePopup::TaskMenu;
                                target_progress = 1.0;
                            }
                        } else {
                            task_menu = None;
                            task_menu_hover = None;
                            target_progress = 0.0;
                        }
                    }
                }

                // Zwolnienie lewego przycisku kołczy przeciąganie suwaka.
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Released && pe.button == PointerButton::Left =>
                {
                    slider_drag = None;
                }

                // Dowolny inny przycisk (prawy/środkowy) zamyka otwarty popup/launcher.
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Pressed
                        && pe.button != PointerButton::Left
                        && animating_popup != ActivePopup::None
                        && target_progress > 0.0 =>
                {
                    target_progress = 0.0;
                }

                Event::PointerMotion { position, .. } => {
                    clock_widget_hover =
                        clock_widget_rect.is_some_and(|rect| rect.contains(*position));
                }

                // Lewy przycisk myszy
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Pressed && pe.button == PointerButton::Left =>
                {
                    let pos = pe.position;
                    // Widget aktywnego licznika otwiera aplikację na właściwej stronie.
                    if let Some(rect) = clock_widget_rect {
                        if rect.contains(pos) {
                            if let Some(activity) = &clock_activity {
                                open_clock_activity(activity, clock_now);
                            }
                            continue;
                        }
                    }
                    // Okno szczegółów bezpieczeństwa: zamyka je przycisk albo klik poza kartą.
                    if security_details {
                        let layout =
                            panel::security_details_layout(size, &frame.theme, security_row_count);
                        if layout.closes_at(pos) {
                            security_details = false;
                        }
                        continue;
                    }
                    let in_bar = if panel_position.is_vertical() {
                        pos.x >= bar.x() && pos.x <= bar.right()
                    } else {
                        pos.y >= bar.y() && pos.y <= bar.bottom()
                    };
                    let is_burger = in_bar
                        && if panel_position.is_vertical() {
                            pos.y >= burger.y() - 4.0 && pos.y <= burger.bottom() + 4.0
                        } else {
                            pos.x >= bar.x() && pos.x <= burger.right() + 8.0
                        };
                    let is_clock = in_bar
                        && if panel_position.is_vertical() {
                            pos.y >= clock_r.y() - 4.0 && pos.y <= clock_r.bottom() + 4.0
                        } else {
                            pos.x >= clock_r.x() - 4.0 && pos.x <= clock_r.right() + 4.0
                        };
                    let clicked_indicator = in_bar
                        .then(|| panel::indicator_at_at(bar, panel_position, theme, pos))
                        .flatten();
                    let security_chip =
                        panel::security_chip_rect_at(bar, panel_position, theme, text, &state);
                    let is_security = in_bar && security_chip.is_some_and(|r| r.contains(pos));
                    let clicked_global_menu = (in_bar && panel_position.is_horizontal())
                        .then(|| {
                            state.global_menu.as_ref().and_then(|gm| {
                                panel::global_menu_bar_hit(bar, theme, text, &state, gm, pos)
                            })
                        })
                        .flatten();

                    // Gdy któreś menu jest otwarte (lub animowane)
                    if animating_popup != ActivePopup::None && target_progress > 0.0 {
                        let mut handled = false;

                        match animating_popup {
                            ActivePopup::TaskMenu => {
                                if let Some(menu) = task_menu.take() {
                                    let hit = if menu.task == usize::MAX {
                                        panel::screenshot_chip_at(
                                            menu.rect,
                                            &menu.labels,
                                            theme,
                                            text,
                                            pos,
                                        )
                                    } else {
                                        panel::task_menu_item_at(menu.rect, menu.labels.len(), pos)
                                    };
                                    if let Some(k) = hit {
                                        match menu.actions.get(k) {
                                            Some(panel::TaskMenuAction::Show) => {
                                                if let Some(tl) = &toplevels {
                                                    tl.show(menu.task);
                                                }
                                            }
                                            Some(panel::TaskMenuAction::Minimize) => {
                                                if let Some(tl) = &toplevels {
                                                    tl.minimize(menu.task);
                                                }
                                            }
                                            Some(panel::TaskMenuAction::Maximize) => {
                                                if let Some(tl) = &toplevels {
                                                    tl.set_maximized(menu.task, true);
                                                }
                                            }
                                            Some(panel::TaskMenuAction::Restore) => {
                                                if let Some(tl) = &toplevels {
                                                    tl.set_maximized(menu.task, false);
                                                }
                                            }
                                            Some(panel::TaskMenuAction::Close) => {
                                                if let Some(tl) = &toplevels {
                                                    tl.close(menu.task);
                                                }
                                            }
                                            Some(panel::TaskMenuAction::MoveTo(ws)) => {
                                                control_send(&format!(
                                                    "move-to-workspace {} {}",
                                                    ws,
                                                    one_line(&menu.title)
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::ScreenshotActive) => {
                                                pending_screenshot = Some((
                                                    "screenshot".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::ScreenshotAll) => {
                                                pending_screenshot = Some((
                                                    "screenshot all".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::ScreenshotRegion) => {
                                                pending_screenshot = Some((
                                                    "screenshot region".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::ScreenshotOutput(
                                                index,
                                            )) => {
                                                if let Some(name) = menu.outputs.get(*index) {
                                                    pending_screenshot = Some((
                                                        format!("screenshot output {name}"),
                                                        Instant::now()
                                                            + std::time::Duration::from_millis(120),
                                                    ));
                                                }
                                            }
                                            Some(panel::TaskMenuAction::RecordStop) => {
                                                pending_screenshot = Some((
                                                    "record stop".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::RecordStart) => {
                                                pending_screenshot = Some((
                                                    "record start".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::RecordStartAudio) => {
                                                pending_screenshot = Some((
                                                    "record start audio".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::RecordRegion) => {
                                                pending_screenshot = Some((
                                                    "record region".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            Some(panel::TaskMenuAction::RecordRegionAudio) => {
                                                pending_screenshot = Some((
                                                    "record region audio".to_owned(),
                                                    Instant::now()
                                                        + std::time::Duration::from_millis(120),
                                                ));
                                            }
                                            None => {}
                                        }
                                    }
                                }
                                task_menu_hover = None;
                                target_progress = 0.0;
                                handled = true;
                            }
                            ActivePopup::Tray => {
                                if let Some(index) = panel::tray_menu_hit_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    text,
                                    &state,
                                    pos,
                                ) {
                                    if let Some(item) = state.tray.get(index).cloned() {
                                        with_tray(&tray_slot, |bus| {
                                            bus.activate(&item, pos.x as i32, pos.y as i32)
                                        });
                                    }
                                    target_progress = 0.0;
                                } else if panel::tray_menu_rect_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    text,
                                    &state,
                                )
                                .contains(pos)
                                {
                                    // Klik w puste miejsce karty overflow nie zamyka
                                    // panelu (spójnie z menu taskbara).
                                    handled = true;
                                }
                            }
                            ActivePopup::TrayContext => {
                                if let Some(ctx) = &tray_context {
                                    if let Some(row) =
                                        panel::tray_context_hit(ctx.rect, &ctx.rows, pos)
                                    {
                                        let item = ctx.item.clone();
                                        let id = ctx.rows[row].id;
                                        with_tray(&tray_slot, |bus| bus.menu_event(&item, id));
                                        target_progress = 0.0;
                                    } else if ctx.rect.contains(pos) {
                                        handled = true;
                                    }
                                }
                            }
                            ActivePopup::GlobalMenu => {
                                if let Some(hit) = clicked_global_menu {
                                    if global_menu_open == Some(hit) {
                                        target_progress = 0.0;
                                    } else {
                                        global_menu_open = Some(hit);
                                        state.global_menu_open = global_menu_open;
                                        global_menu_hover = None;
                                    }
                                    handled = true;
                                } else if let (Some(gm), Some(target)) =
                                    (&state.global_menu, global_menu_open)
                                {
                                    let items = global_menu_items_for(
                                        gm,
                                        target,
                                        active_global_menu.as_ref(),
                                        &state.tasks,
                                        &i18n.borrow(),
                                    );
                                    if let Some(anchor) = panel::global_menu_anchor_rect(
                                        bar, theme, text, &state, gm, target,
                                    ) {
                                        let drop_r = panel::global_menu_dropdown_rect(
                                            anchor,
                                            &items,
                                            Rect::from_size(size),
                                            theme,
                                            text,
                                        );
                                        if let Some(row) =
                                            panel::global_menu_dropdown_hit(drop_r, &items, pos)
                                        {
                                            if let Some(libluna_core::GlobalMenuItem::Action {
                                                id,
                                                ..
                                            }) = items.get(row)
                                            {
                                                if target == panel::GlobalMenuBarHit::AppName {
                                                    run_builtin_global_menu_action(
                                                        id,
                                                        &state.tasks,
                                                        toplevels.as_ref(),
                                                        &mut animating_popup,
                                                        &mut target_progress,
                                                        &mut caret_epoch,
                                                    );
                                                } else if let (Some(client), Some(active)) = (
                                                    global_menu_client.as_ref(),
                                                    active_global_menu.as_ref(),
                                                ) {
                                                    client.activate(&active.source, id);
                                                    target_progress = 0.0;
                                                } else {
                                                    target_progress = 0.0;
                                                }
                                            }
                                            handled = true;
                                        } else if drop_r.contains(pos) {
                                            handled = true;
                                        }
                                    }
                                }
                            }
                            ActivePopup::Quick => {
                                let quick_sections = panel::QuickSections {
                                    has_brightness: brightness_state.is_some(),
                                    has_media: media.current().is_some(),
                                };
                                let qrect = panel::quick_panel_rect_for(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    quick_sections,
                                );
                                let locale = i18n.borrow().language_code().to_owned();
                                let plugin_hit = popup_widget_at(
                                    &mut plugin_host,
                                    &locale,
                                    Placement::PopupSettings,
                                    qrect,
                                    frame.size,
                                    pos,
                                );
                                if let Some(id) = plugin_hit {
                                    open_plugin_view(&id);
                                    target_progress = 0.0;
                                    handled = true;
                                } else if let Some(hit) =
                                    panel::quick_hit_for(qrect, &frame.theme, quick_sections, pos)
                                {
                                    if stats {
                                        eprintln!("luna-shell: quick {:?}", hit);
                                    }
                                    slider_drag = None;
                                    match hit {
                                        panel::QuickHit::Settings => {
                                            luna::power::perform(
                                                luna::power::PowerAction::Settings,
                                            );
                                            target_progress = 0.0;
                                        }
                                        panel::QuickHit::Theme => {
                                            let mut s = libluna_core::ThemeSettings::load();
                                            let i = ThemePreference::ALL
                                                .iter()
                                                .position(|p| *p == s.preference())
                                                .unwrap_or(2);
                                            s.set_preference(
                                                ThemePreference::ALL
                                                    [(i + 1) % ThemePreference::ALL.len()],
                                            );
                                            let _ = s.save();
                                        }
                                        panel::QuickHit::Wifi => {
                                            // Kafelek pokazuje tylko bieżącą sieć — kliknięcie
                                            // otwiera listę sieci (radio wyłączamy z popupu).
                                            wifi_scan.refresh();
                                            animating_popup = ActivePopup::Wifi;
                                            target_progress = 1.0;
                                        }
                                        panel::QuickHit::Bluetooth => {
                                            if let Some((on, _)) = bluetooth_state {
                                                luna::system::set_bluetooth(!on);
                                            }
                                        }
                                        panel::QuickHit::Airplane => {
                                            let wifi_on = state
                                                .toggles
                                                .iter()
                                                .find(|t| t.action == ToggleAction::Wifi)
                                                .map(|t| t.active)
                                                .unwrap_or(true);
                                            let bt_on = matches!(bluetooth_state, Some((true, _)));
                                            let airplane = !wifi_on && !bt_on;
                                            luna::system::set_airplane(!airplane);
                                        }
                                        panel::QuickHit::Dnd => {
                                            dnd = !dnd;
                                            luna::system::set_dnd(dnd);
                                            if dnd {
                                                // Chowamy widoczne toasty (zamykając je po
                                                // stronie nadawcy); historia zostaje w centrum.
                                                for n in notes.clear_toasts() {
                                                    if n.id != 0 {
                                                        with_notifications(&bus_slot, |b| {
                                                            b.signal_closed(n.id, 2)
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                        panel::QuickHit::NightLight => {
                                            if night_available {
                                                night_light = if night_light > 0 { 0 } else { 60 };
                                                luna::system::set_night_light_percent(night_light);
                                                // Trzymamy też wspólny zapis dla Ustawień.
                                                let mut displays =
                                                    libluna_core::DisplaySettings::load();
                                                displays.night_light = night_light;
                                                let _ = displays.save();
                                                control_send(&format!("night-light {night_light}"));
                                            }
                                        }
                                        panel::QuickHit::PowerSaver => {
                                            power_saver = !power_saver;
                                            luna::system::set_power_saver(power_saver);
                                            if luna::system::ppd_available() {
                                                luna::system::set_power_profile(if power_saver {
                                                    "power-saver"
                                                } else {
                                                    "balanced"
                                                });
                                            } else {
                                                control_send(&format!(
                                                    "power-saver {}",
                                                    u8::from(power_saver)
                                                ));
                                            }
                                        }
                                        panel::QuickHit::Output => {
                                            luna::power::perform(
                                                luna::power::PowerAction::Settings,
                                            );
                                            target_progress = 0.0;
                                        }
                                        panel::QuickHit::Mute => {
                                            local_mute(&mut volume_muted, &mut volume_sync_until);
                                        }
                                        panel::QuickHit::Volume(v) => {
                                            local_volume(
                                                &mut volume_pct,
                                                &mut volume_sync_until,
                                                v,
                                            );
                                            slider_drag = Some(SliderDrag::QuickVolume);
                                        }
                                        panel::QuickHit::Brightness(v) => {
                                            // Suwak jest aktywny tylko przy realnym podświetleniu.
                                            if brightness_state.is_some() {
                                                local_brightness(
                                                    &mut brightness_state,
                                                    &mut brightness_sync_until,
                                                    v,
                                                );
                                                slider_drag = Some(SliderDrag::QuickBrightness);
                                            }
                                        }
                                        panel::QuickHit::MediaPrevious => {
                                            if let Some(m) = media.current() {
                                                luna::media::send(&m.player, "Previous");
                                            }
                                        }
                                        panel::QuickHit::MediaPlayPause => {
                                            if let Some(m) = media.current() {
                                                luna::media::send(&m.player, "PlayPause");
                                            }
                                        }
                                        panel::QuickHit::MediaNext => {
                                            if let Some(m) = media.current() {
                                                luna::media::send(&m.player, "Next");
                                            }
                                        }
                                        panel::QuickHit::Lock => {
                                            luna::power::perform(luna::power::PowerAction::Lock);
                                            target_progress = 0.0;
                                        }
                                        panel::QuickHit::Logout => {
                                            luna::power::perform(luna::power::PowerAction::Logout);
                                            target_progress = 0.0;
                                        }
                                        panel::QuickHit::Reboot => {
                                            luna::power::perform(luna::power::PowerAction::Reboot);
                                            target_progress = 0.0;
                                        }
                                        panel::QuickHit::PowerOff => {
                                            luna::power::perform(
                                                luna::power::PowerAction::PowerOff,
                                            );
                                            target_progress = 0.0;
                                        }
                                    }
                                    handled = true;
                                } else if qrect.contains(pos) {
                                    // Klik we wnętrze panelu nie zamyka go — dopiero klik poza.
                                    handled = true;
                                }
                            }
                            ActivePopup::Launcher => {
                                if let Some(menu) = app_menu.take() {
                                    app_menu_hover = None;
                                    let inside_menu = menu.rect.contains(pos);
                                    let mut clicked = false;
                                    if let Some(row) =
                                        panel::app_menu_item_at(menu.rect, &menu.rows, pos)
                                    {
                                        if let (Some(action), Some(app)) =
                                            (menu.rows[row].action, apps.get(menu.app))
                                        {
                                            clicked = true;
                                            match perform_app_menu(action, app, &mut launcher) {
                                                AppMenuEffect::CopyCommand(text) => {
                                                    clipboard_pending = Some(text)
                                                }
                                                AppMenuEffect::CloseLauncher => {
                                                    target_progress = 0.0
                                                }
                                                AppMenuEffect::None => {}
                                            }
                                        }
                                    }
                                    // Klik poza menu i poza launcherem zamyka całość.
                                    if !clicked && !inside_menu && !larea.contains(pos) {
                                        target_progress = 0.0;
                                    }
                                    handled = true;
                                } else if let Some(hit) = if launcher.search.trim().is_empty() {
                                    let chips = launcher.chips_cached(&apps);
                                    panel::launcher_sidebar_at(
                                        larea,
                                        &frame.theme,
                                        text,
                                        &chips,
                                        pos,
                                        &i18n.borrow(),
                                    )
                                } else {
                                    None
                                } {
                                    match hit {
                                        LauncherSidebarHit::Category(category) => {
                                            launcher.category = category;
                                            launcher.scroll = 0.0;
                                            launcher_scroll_target = 0.0;
                                            launcher.selected = Some(0);
                                            launcher.hover = None;
                                        }
                                        LauncherSidebarHit::PowerOff => {
                                            luna::power::perform(
                                                luna::power::PowerAction::PowerOff,
                                            );
                                            target_progress = 0.0;
                                        }
                                        LauncherSidebarHit::Logout => {
                                            luna::power::perform(luna::power::PowerAction::Logout);
                                            target_progress = 0.0;
                                        }
                                    }
                                    handled = true;
                                } else if !launcher.search.is_empty()
                                    && panel::launcher_search_clear_at(larea, pos)
                                {
                                    launcher.clear_search();
                                    launcher_scroll_target = 0.0;
                                    handled = true;
                                } else if panel::launcher_search_rect(larea).contains(pos) {
                                    // Klik w pole wyszukiwania tylko ustawia fokus —
                                    // nigdy nie zamyka launchera; kursor mruga od nowa.
                                    caret_epoch = Instant::now();
                                    launcher.caret_visible = true;
                                    handled = true;
                                } else if let Some(entry_index) = panel::launcher_entry_at(
                                    &apps,
                                    &launcher,
                                    larea,
                                    &frame.theme,
                                    text,
                                    pos,
                                ) {
                                    let entries = launcher.entries_cached(&apps);
                                    if let Some(entry) = entries.get(entry_index) {
                                        let close = activate_launcher_entry(
                                            &mut launcher,
                                            &apps,
                                            entry,
                                            &mut clipboard_pending,
                                        );
                                        if close {
                                            target_progress = 0.0;
                                        }
                                    }
                                    handled = true;
                                } else if larea.contains(pos) {
                                    // Kliknięcie we wnętrze launchera (puste tło) nie zamyka go
                                    handled = true;
                                }
                            }
                            ActivePopup::Wifi => {
                                let wrect = panel::wifi_popup_rect_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    text,
                                    &state,
                                );
                                if wrect.contains(pos) {
                                    let conn = state
                                        .toggles
                                        .iter()
                                        .find(|t| t.action == ToggleAction::Wifi && t.active)
                                        .map(|t| t.label.as_str());
                                    if let Some(act) = panel::wifi_popup_hit(
                                        wrect,
                                        &frame.theme,
                                        pos,
                                        conn,
                                        &wifi_scan.current(),
                                    ) {
                                        match act {
                                            WifiAction::TogglePower => {
                                                let on = state
                                                    .toggles
                                                    .iter()
                                                    .find(|t| t.action == ToggleAction::Wifi)
                                                    .map(|t| t.active)
                                                    .unwrap_or(true);
                                                luna::system::set_wifi(!on);
                                                wifi_scan.refresh();
                                            }
                                            WifiAction::SelectNetwork(ssid) => {
                                                let snapshot = wifi_scan.snapshot();
                                                if let Some(net) = snapshot
                                                    .wifi
                                                    .iter()
                                                    .find(|net| net.ssid == ssid)
                                                {
                                                    let device = net.device.clone();
                                                    let security = net.security;
                                                    let known = snapshot.is_known(&ssid);
                                                    if security.needs_password() && !known {
                                                        // Bez hasła w popupie — otwieramy Ustawienia.
                                                        open_network_settings();
                                                    } else {
                                                        let ssid = ssid.clone();
                                                        std::thread::spawn(move || {
                                                            if luna::network::connect_wifi(
                                                                &device, &ssid, security, None,
                                                                false,
                                                            )
                                                            .is_err()
                                                            {
                                                                open_network_settings();
                                                            }
                                                        });
                                                    }
                                                    wifi_scan.refresh();
                                                }
                                            }
                                        }
                                    }
                                    handled = true;
                                }
                            }
                            ActivePopup::Calendar => {
                                let crect = panel::calendar_popup_rect_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    text,
                                    &state,
                                );
                                let locale = i18n.borrow().language_code().to_owned();
                                let plugin_hit = popup_widget_at(
                                    &mut plugin_host,
                                    &locale,
                                    Placement::PopupCalendar,
                                    crect,
                                    frame.size,
                                    pos,
                                );
                                if let Some(id) = plugin_hit {
                                    open_plugin_view(&id);
                                    target_progress = 0.0;
                                    handled = true;
                                } else if crect.contains(pos) {
                                    if let Some(act) = panel::calendar_popup_hit(
                                        crect,
                                        &frame.theme,
                                        pos,
                                        cal_year,
                                        cal_month,
                                    ) {
                                        match act {
                                            CalendarAction::PrevMonth => {
                                                if cal_month == 1 {
                                                    cal_month = 12;
                                                    cal_year -= 1;
                                                } else {
                                                    cal_month -= 1;
                                                }
                                            }
                                            CalendarAction::NextMonth => {
                                                if cal_month == 12 {
                                                    cal_month = 1;
                                                    cal_year += 1;
                                                } else {
                                                    cal_month += 1;
                                                }
                                            }
                                            CalendarAction::SelectDay(d) => {
                                                cal_selected = Some(d);
                                            }
                                            CalendarAction::OpenApp => {
                                                let day = cal_selected.or_else(|| {
                                                    (cal_year == today_year
                                                        && cal_month == today_month)
                                                        .then_some(today_day)
                                                });
                                                open_calendar_app(cal_year, cal_month, day);
                                                target_progress = 0.0;
                                            }
                                        }
                                    }
                                    handled = true;
                                }
                            }
                            ActivePopup::Notifications => {
                                let nrect = panel::notification_center_rect_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    notes.history_len(),
                                );
                                if nrect.contains(pos) {
                                    match panel::notification_center_hit(
                                        nrect,
                                        &frame.theme,
                                        notes.history_len(),
                                        pos,
                                    ) {
                                        Some(panel::NotificationHit::ClearAll) => {
                                            let ids: Vec<u32> = notes
                                                .history()
                                                .iter()
                                                .filter(|n| !n.closed && n.id != 0)
                                                .map(|n| n.id)
                                                .collect();
                                            for id in ids {
                                                with_notifications(&bus_slot, |b| {
                                                    b.signal_closed(id, 2)
                                                });
                                            }
                                            notes.clear_history();
                                        }
                                        Some(panel::NotificationHit::Row(row)) => {
                                            let idx = notes.history_len().saturating_sub(1 + row);
                                            let mut open = None;
                                            if let Some(n) = notes.history_get(idx) {
                                                let id = n.id;
                                                if id != 0 && !n.closed {
                                                    with_notifications(&bus_slot, |b| {
                                                        b.signal_closed(id, 2)
                                                    });
                                                }
                                                open = Some((
                                                    n.desktop_entry.clone(),
                                                    n.app.clone(),
                                                    n.luna_page.clone(),
                                                ));
                                            }
                                            if let Some((entry, name, page)) = open {
                                                open_notification_source(
                                                    entry.as_deref(),
                                                    &name,
                                                    page.as_deref(),
                                                    toplevels.as_ref(),
                                                    &apps,
                                                );
                                            }
                                            notes.remove_history(idx);
                                        }
                                        None => {}
                                    }
                                    handled = true;
                                }
                            }
                            ActivePopup::Volume => {
                                let vrect = panel::volume_popup_rect_at(
                                    bar,
                                    panel_position,
                                    &frame.theme,
                                    sound_sources.len(),
                                );
                                if let Some(act) = panel::volume_popup_hit(
                                    vrect,
                                    &frame.theme,
                                    pos,
                                    sound_sources.len(),
                                ) {
                                    slider_drag = None;
                                    match act {
                                        panel::VolumeAction::SetLevel(v) => {
                                            local_volume(
                                                &mut volume_pct,
                                                &mut volume_sync_until,
                                                v,
                                            );
                                            slider_drag = Some(SliderDrag::PopupVolume);
                                        }
                                        panel::VolumeAction::StepDown => {
                                            nudge_volume(
                                                &mut volume_pct,
                                                &mut volume_sync_until,
                                                -5,
                                            );
                                        }
                                        panel::VolumeAction::StepUp => {
                                            nudge_volume(
                                                &mut volume_pct,
                                                &mut volume_sync_until,
                                                5,
                                            );
                                        }
                                        panel::VolumeAction::ToggleMute => {
                                            local_mute(&mut volume_muted, &mut volume_sync_until);
                                        }
                                        panel::VolumeAction::SelectSource(index) => {
                                            if let Some(device) = sound_sources.get(index) {
                                                luna::equalizer::set_default(device.id);
                                                sound_sources = luna::equalizer::status()
                                                    .hardware_sinks()
                                                    .cloned()
                                                    .collect();
                                            }
                                        }
                                    }
                                    handled = true;
                                } else if vrect.contains(pos) {
                                    // Klik we wnętrze panelu (poza kontrolkami) go nie zamyka.
                                    handled = true;
                                }
                            }
                            ActivePopup::None => {}
                        }

                        if !handled {
                            // Klik w wiersz listy stacku wybiera konkretne okno.
                            let stack_member = task_stack.as_ref().and_then(|stack| {
                                panel::task_stack_row_at(stack.rect, stack.members.len(), pos)
                                    .map(|row| stack.members[row])
                            });
                            // Sprawdzamy, czy kliknięto przycisk na pasku (przełączenie lub zamknięcie)
                            if let Some(member) = stack_member {
                                if let Some(tl) = &toplevels {
                                    tl.activate(member);
                                }
                                task_stack = None;
                            } else if is_security {
                                security_details = true;
                                target_progress = 0.0;
                            } else if is_burger {
                                if animating_popup == ActivePopup::Launcher {
                                    target_progress = 0.0;
                                } else {
                                    animating_popup = ActivePopup::Launcher;
                                    caret_epoch = Instant::now();
                                    target_progress = 1.0;
                                }
                            } else if let Some(hit) = clicked_global_menu {
                                animating_popup = ActivePopup::GlobalMenu;
                                global_menu_open = Some(hit);
                                state.global_menu_open = global_menu_open;
                                global_menu_hover = None;
                                target_progress = 1.0;
                            } else if is_clock {
                                if animating_popup == ActivePopup::Calendar {
                                    target_progress = 0.0;
                                } else {
                                    cal_year = today_year;
                                    cal_month = today_month;
                                    cal_selected = Some(today_day);
                                    animating_popup = ActivePopup::Calendar;
                                    target_progress = 1.0;
                                    // Otwarcie centrum = powiadomienia uznane za obejrzane.
                                    unseen = 0;
                                }
                            } else if let Some(kind) = clicked_indicator {
                                match kind {
                                    IndicatorKind::Volume => {
                                        sound_sources = luna::equalizer::status()
                                            .hardware_sinks()
                                            .cloned()
                                            .collect();
                                        if animating_popup == ActivePopup::Volume {
                                            target_progress = 0.0;
                                        } else {
                                            animating_popup = ActivePopup::Volume;
                                            target_progress = 1.0;
                                        }
                                    }
                                    IndicatorKind::Network => {
                                        wifi_scan.refresh();
                                        if animating_popup == ActivePopup::Wifi {
                                            target_progress = 0.0;
                                        } else {
                                            animating_popup = ActivePopup::Wifi;
                                            target_progress = 1.0;
                                        }
                                    }
                                    IndicatorKind::Notifications => {
                                        if animating_popup == ActivePopup::Notifications {
                                            target_progress = 0.0;
                                        } else {
                                            animating_popup = ActivePopup::Notifications;
                                            target_progress = 1.0;
                                            unseen = 0;
                                        }
                                    }
                                    IndicatorKind::User => {
                                        if animating_popup == ActivePopup::Quick {
                                            target_progress = 0.0;
                                        } else {
                                            animating_popup = ActivePopup::Quick;
                                            target_progress = 1.0;
                                        }
                                    }
                                }
                            } else if let Some(hit) = panel::tray_at_at(
                                bar,
                                panel_position,
                                &frame.theme,
                                text,
                                &state,
                                pos,
                            ) {
                                match hit {
                                    panel::TrayHit::Overflow => {
                                        animating_popup = ActivePopup::Tray;
                                        target_progress = 1.0;
                                    }
                                    panel::TrayHit::Icon(i) => {
                                        if let Some(item) = state.tray.get(i).cloned() {
                                            with_tray(&tray_slot, |bus| {
                                                bus.activate(&item, pos.x as i32, pos.y as i32)
                                            });
                                        }
                                    }
                                }
                            } else if let Some(i) = panel::task_at_at(
                                bar,
                                panel_position,
                                &frame.theme,
                                text,
                                &state,
                                pos,
                            ) {
                                if let Some(tl) = &toplevels {
                                    tl.activate(i);
                                }
                                task_stack = None;
                                target_progress = 0.0;
                            } else if let Some(i) = panel::workspace_at_at(
                                bar,
                                panel_position,
                                &frame.theme,
                                text,
                                &state,
                                pos,
                            ) {
                                if let Some(ws) = &workspaces {
                                    ws.activate(i);
                                }
                                target_progress = 0.0;
                            } else {
                                // Kliknięcie gdziekolwiek poza otwartym popupem/launcherem — ZAMYKA GO!
                                target_progress = 0.0;
                            }
                        }
                    } else {
                        // Żaden popup nie jest otwarty — standardowa obsługa paska
                        if is_security {
                            security_details = true;
                        } else if is_burger {
                            let max = panel::launcher_scroll_max(
                                &apps,
                                &launcher,
                                larea,
                                &frame.theme,
                                text,
                            );
                            launcher.scroll = launcher.scroll.clamp(0.0, max);
                            launcher_scroll_target = launcher.scroll;
                            animating_popup = ActivePopup::Launcher;
                            caret_epoch = Instant::now();
                            target_progress = 1.0;
                        } else if let Some(hit) = clicked_global_menu {
                            animating_popup = ActivePopup::GlobalMenu;
                            global_menu_open = Some(hit);
                            state.global_menu_open = global_menu_open;
                            global_menu_hover = None;
                            target_progress = 1.0;
                        } else if is_clock {
                            cal_year = today_year;
                            cal_month = today_month;
                            cal_selected = Some(today_day);
                            animating_popup = ActivePopup::Calendar;
                            target_progress = 1.0;
                            unseen = 0;
                        } else if let Some(kind) = clicked_indicator {
                            match kind {
                                IndicatorKind::Volume => {
                                    sound_sources = luna::equalizer::status()
                                        .hardware_sinks()
                                        .cloned()
                                        .collect();
                                    animating_popup = ActivePopup::Volume;
                                    target_progress = 1.0;
                                }
                                IndicatorKind::Network => {
                                    wifi_scan.refresh();
                                    animating_popup = ActivePopup::Wifi;
                                    target_progress = 1.0;
                                }
                                IndicatorKind::Notifications => {
                                    animating_popup = ActivePopup::Notifications;
                                    target_progress = 1.0;
                                    unseen = 0;
                                }
                                IndicatorKind::User => {
                                    animating_popup = ActivePopup::Quick;
                                    target_progress = 1.0;
                                }
                            }
                        } else if let Some(hit) =
                            panel::tray_at_at(bar, panel_position, &frame.theme, text, &state, pos)
                        {
                            match hit {
                                panel::TrayHit::Overflow => {
                                    animating_popup = ActivePopup::Tray;
                                    target_progress = 1.0;
                                }
                                panel::TrayHit::Icon(i) => {
                                    if let Some(item) = state.tray.get(i).cloned() {
                                        with_tray(&tray_slot, |bus| {
                                            bus.activate(&item, pos.x as i32, pos.y as i32)
                                        });
                                    }
                                }
                            }
                        } else if let Some(i) =
                            panel::task_at_at(bar, panel_position, &frame.theme, text, &state, pos)
                        {
                            if let Some(tl) = &toplevels {
                                tl.activate(i);
                            }
                        } else if let Some(i) = panel::workspace_at_at(
                            bar,
                            panel_position,
                            &frame.theme,
                            text,
                            &state,
                            pos,
                        ) {
                            if let Some(ws) = &workspaces {
                                ws.activate(i);
                            }
                        } else {
                            // Obsługa toastów powiadomień
                            let area = Rect::from_xywh(
                                content.x(),
                                content.y() + 8.0,
                                content.width(),
                                content.height().max(1.0),
                            );
                            if let Some((item, ak)) = notes.action_at(area, pos, &frame.theme, text)
                            {
                                let action_key = notes
                                    .get(item)
                                    .and_then(|n| n.actions.get(ak).map(|(key, _)| key.clone()));
                                let prompt_id =
                                    notes.get(item).and_then(|n| n.security_prompt.clone());
                                let mut open = None;
                                let mut keep = false;
                                let mut removed = false;
                                if let Some(prompt_id) = prompt_id {
                                    match action_key.as_deref() {
                                        Some("security-remember") => {
                                            let remember = !security_remember
                                                .get(&prompt_id)
                                                .copied()
                                                .unwrap_or(false);
                                            security_remember.insert(prompt_id.clone(), remember);
                                            let actions =
                                                security_prompt_actions(remember, &i18n.borrow());
                                            notes.set_security_actions(&prompt_id, actions);
                                            keep = true;
                                        }
                                        Some("security-allow") | Some("security-deny") => {
                                            let allow =
                                                action_key.as_deref() == Some("security-allow");
                                            let remember = security_remember
                                                .remove(&prompt_id)
                                                .unwrap_or(false);
                                            let _ = luna::security::decide_with_remember(
                                                &prompt_id, allow, remember,
                                            );
                                            security_snapshot
                                                .prompts
                                                .retain(|prompt| prompt.id != prompt_id);
                                            notes.remove_security_prompt(&prompt_id);
                                            removed = true;
                                        }
                                        _ => {}
                                    }
                                } else if let Some(n) = notes.get(item) {
                                    if let Some(key) = action_key {
                                        let id = n.id;
                                        if key == "default" {
                                            open = Some((
                                                n.desktop_entry.clone(),
                                                n.app.clone(),
                                                n.luna_page.clone(),
                                            ));
                                        }
                                        with_notifications(&bus_slot, |b| {
                                            b.signal_action(id, &key);
                                            b.signal_closed(id, 2);
                                        });
                                    } else {
                                        let id = n.id;
                                        with_notifications(&bus_slot, |b| b.signal_closed(id, 2));
                                    }
                                }
                                if !keep && !removed {
                                    if let Some((entry, name, page)) = open {
                                        open_notification_source(
                                            entry.as_deref(),
                                            &name,
                                            page.as_deref(),
                                            toplevels.as_ref(),
                                            &apps,
                                        );
                                    }
                                    if notes.get(item).is_some_and(|n| n.security_prompt.is_none())
                                    {
                                        notes.dismiss(item);
                                    }
                                }
                            } else if let Some(i) = notes.hit(area, pos) {
                                // Prośby bezpieczeństwa wymagają wyboru akcji — klik w tło
                                // nie zamyka toasta i nie podejmuje przypadkowej decyzji.
                                if !notes.get(i).is_some_and(|n| n.security_prompt.is_some()) {
                                    let mut open = None;
                                    if let Some(n) = notes.get(i) {
                                        let id = n.id;
                                        if n.desktop_entry.is_some() {
                                            // Luna ma wpis `.desktop` — otwieramy/aktywujemy
                                            // aplikację lokalnie (aplikacje Luny nieobsługują
                                            // `ActionInvoked`, więc sam sygnał by nie zadziałał).
                                            open = Some((
                                                n.desktop_entry.clone(),
                                                n.app.clone(),
                                                n.luna_page.clone(),
                                            ));
                                            with_notifications(&bus_slot, |b| {
                                                b.signal_closed(id, 2)
                                            });
                                        } else if n.actions.iter().any(|(k, _)| k == "default") {
                                            with_notifications(&bus_slot, |b| {
                                                b.signal_action(id, "default");
                                                b.signal_closed(id, 2);
                                            });
                                        } else {
                                            with_notifications(&bus_slot, |b| {
                                                b.signal_closed(id, 2)
                                            });
                                        }
                                    }
                                    if let Some((entry, name, page)) = open {
                                        open_notification_source(
                                            entry.as_deref(),
                                            &name,
                                            page.as_deref(),
                                            toplevels.as_ref(),
                                            &apps,
                                        );
                                    }
                                    notes.dismiss(i);
                                }
                            }
                        }
                    }
                }

                // Środkowy klik na zadaniu w pasku — zamyka okno
                Event::PointerButton(pe)
                    if pe.state == ButtonState::Pressed && pe.button == PointerButton::Middle =>
                {
                    if let Some(panel::TrayHit::Icon(i)) = panel::tray_at_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        text,
                        &state,
                        pe.position,
                    ) {
                        if let Some(item) = state.tray.get(i).cloned() {
                            with_tray(&tray_slot, |bus| {
                                bus.secondary_activate(
                                    &item,
                                    pe.position.x as i32,
                                    pe.position.y as i32,
                                )
                            });
                        }
                    } else if let Some(i) = panel::task_at_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        text,
                        &state,
                        pe.position,
                    ) {
                        if let Some(tl) = &toplevels {
                            tl.close(i);
                        }
                    }
                }
                _ => {}
            }
        }

        // Zaplanuj klatkę, w której wyślemy odłożone polecenie zrzutu (po tym,
        // jak menu zniknie z ekranu). Termin ustawiamy później, gdy `ctx`/`theme`
        // przestaną pożyczać `frame`.
        //
        // Schedule the frame that sends the deferred screenshot command (after
        // the menu has left the screen). The deadline is set later, once `ctx`
        // and `theme` stop borrowing `frame`.

        // Launcher zapomina frazę po zamknięciu — każde otwarcie pokazuje pełną listę.
        let launcher_closed = animating_popup != ActivePopup::Launcher || target_progress <= 0.0;
        let mut launcher_scroll_animating = false;
        if launcher_closed {
            app_menu = None;
            app_menu_hover = None;
            launcher.hover = None;
            launcher_scroll_target = launcher.scroll;
            if !launcher.search.is_empty() {
                launcher.clear_search();
            }
        } else {
            // Jeśli kliknięcie kategorii lub wyszukiwanie wyzerowało `launcher.scroll`,
            // zsynchronizuj cel; w przeciwnym razie płynnie doganiaj `launcher_scroll_target`.
            let max = panel::launcher_scroll_max(&apps, &launcher, larea, theme, text);
            launcher_scroll_target = launcher_scroll_target.clamp(0.0, max);
            if (launcher_scroll_target - launcher.scroll).abs() >= 0.35 {
                let factor = 1.0 - (-dt.clamp(0.0, 0.05) * 18.0).exp();
                launcher.scroll += (launcher_scroll_target - launcher.scroll) * factor;
                if (launcher_scroll_target - launcher.scroll).abs() < 0.35 {
                    launcher.scroll = launcher_scroll_target;
                } else {
                    launcher_scroll_animating = true;
                }
            } else {
                launcher.scroll = launcher_scroll_target;
            }
        }

        // Natychmiastowa synchronizacja stanu otwarcia/zamknięcia **po** obsłudze
        // wszystkich zdarzeń w tej klatce, żeby:
        // 1) zamknięcie launchera/popupu było widoczne od razu (bez 250 ms opóźnienia),
        // 2) Selene dostał `launcher-opened` na tej samej klatce, na której otworzono
        //    launcher (bez okna wyścigu, gdy użytkownik szybko kliknie poza kartą).
        anim_progress = target_progress;
        if anim_progress == 0.0 {
            animating_popup = ActivePopup::None;
        }
        state.active_indicator = match (animating_popup, target_progress > 0.0) {
            (ActivePopup::Volume, true) => Some(IndicatorKind::Volume),
            (ActivePopup::Wifi, true) => Some(IndicatorKind::Network),
            (ActivePopup::Notifications, true) => Some(IndicatorKind::Notifications),
            (ActivePopup::Quick, true) => Some(IndicatorKind::User),
            _ => None,
        };
        let popup_active_now = animating_popup != ActivePopup::None && target_progress > 0.0;
        if popup_active_now != popup_was_open {
            control_send(if popup_active_now {
                "panel-popup-opened"
            } else {
                "panel-popup-closed"
            });
            if popup_active_now {
                // Zmiany w Ustawieniach (włączenie/wyłączenie wtyczki w popupie)
                // muszą być widoczne od razu przy otwarciu, bez czekania na throttling.
                plugin_host.reload_if_changed_now();
            }
            popup_was_open = popup_active_now;
        }
        let launcher_active_now = animating_popup == ActivePopup::Launcher && target_progress > 0.0;
        if launcher_active_now != launcher_was_open {
            control_send(if launcher_active_now {
                "launcher-opened"
            } else {
                "launcher-closed"
            });
            launcher_was_open = launcher_active_now;
        }

        // Popupy (quick panel, Wi-Fi, tray) przechwytują całą powierzchnię, żeby
        // klik poza obrysem je zamykał. Inaczej jest z **launcherem**: to nakładka
        // wyszukiwania, więc wskaźnik musi móc wyjść poza kartę i złapać okno
        // aplikacji pod spodem (przeciąganie przy otwartej wyszukiwarce).
        //
        // Popups grab the whole surface so an outside click closes them. The
        // launcher is different: it is a search overlay, so the pointer must be
        // able to leave the card and grab a window underneath.
        let popup_open =
            (animating_popup != ActivePopup::None && target_progress > 0.0) || security_details;
        let launcher_input = animating_popup == ActivePopup::Launcher && target_progress > 0.0;
        let security_grab = security_details;
        let clock_widget_rect_now = if popup_open {
            None
        } else {
            clock_activity
                .as_ref()
                .and_then(|activity| clock_widget::visible_rect_in(content, activity, clock_now))
        };
        if clock_widget_rect_now.is_none() {
            clock_widget_hover = false;
        }
        if std::env::var("LUNA_STATS").is_ok() && animating_popup != logged_popup {
            eprintln!(
                "luna-shell: popup {:?} → {:?} (cel {:.0})",
                logged_popup, animating_popup, target_progress
            );
            logged_popup = animating_popup;
        }
        frame.set_input_region(if security_grab {
            // Zgoda/bezpieczeństwo to prawdziwy modal — cały ekran należy do powłoki.
            //
            // Security consent/details is a real modal — the whole screen belongs to the shell.
            InputRegion::Rects(vec![Rect::from_xywh(
                0.0,
                0.0,
                frame.size.width,
                frame.size.height,
            )])
        } else if launcher_input {
            // Tylko pasek, karta launchera i jej menu łapią wskaźnik. Reszta ekranu
            // przechodzi do kompozytora, więc okno pod spodem można złapać i przesunąć
            // mimo otwartej wyszukiwarki. Karta wjeżdża z góry — margines obejmuje animację.
            //
            // Only the bar, the launcher card and its menu capture the pointer. The rest
            // reaches the compositor, so a window underneath can be grabbed and moved
            // while the search is open. The card slides in from above, hence the margin.
            let mut rects = launcher_input_rects(bar, larea);
            if let Some(menu) = &app_menu {
                rects.push(Rect::from_xywh(
                    menu.rect.x() - 4.0,
                    menu.rect.y() - 4.0,
                    menu.rect.width() + 8.0,
                    menu.rect.height() + 8.0,
                ));
            }
            if notes.visible() {
                let area = Rect::from_xywh(
                    content.x(),
                    content.y() + 8.0,
                    content.width(),
                    content.height().max(1.0),
                );
                rects.push(notes.stack_rect(area));
            }
            InputRegion::Rects(rects)
        } else if popup_open {
            InputRegion::Rects(vec![Rect::from_xywh(
                0.0,
                0.0,
                frame.size.width,
                frame.size.height,
            )])
        } else {
            // Powierzchnia powłoki jest wyższa niż pasek (mieści popupy), więc
            // region wejścia musi obejmować **tylko** pasek i ewentualne toasty.
            // Bez tego przezroczysty pas do 680 px pożerał kliknięcia okien pod nim
            // (nieklikalne menu Zed, przyciski tytułu Firefoksa itd.).
            let mut rects = vec![bar];
            // Lista stacku okien leży pod paskiem — musi być w regionie wejścia,
            // inaczej kliknięcia i hover trafiają do okna pod spodem.
            if let Some(stack) = &task_stack {
                let left = stack.rect.x().min(stack.anchor.x()) - 4.0;
                let right = stack.rect.right().max(stack.anchor.right()) + 4.0;
                let top = stack.anchor.y().min(stack.rect.y());
                let bottom = stack.anchor.bottom().max(stack.rect.bottom());
                rects.push(Rect::from_xywh(left, top, right - left, bottom - top));
            }
            if let Some(widget) = clock_widget_rect_now {
                rects.push(widget);
            }
            if notes.visible() {
                let area = Rect::from_xywh(
                    content.x(),
                    content.y() + 8.0,
                    content.width(),
                    content.height().max(1.0),
                );
                rects.push(notes.stack_rect(area));
            }
            InputRegion::Rects(rects)
        });

        osd.advance(dt);
        // Miejsce toastów i tryb „nie przeszkadzać” mogą zmienić Ustawienia;
        // sprawdzamy pliki raz na sekundę.
        if Instant::now() >= placement_check {
            let placement = load_placement();
            if placement != notes.placement() {
                notes.set_placement(placement);
            }
            let file_dnd = luna::system::dnd();
            if file_dnd != dnd {
                dnd = file_dnd;
                if dnd {
                    for n in notes.clear_toasts() {
                        if n.id != 0 {
                            with_notifications(&bus_slot, |b| b.signal_closed(n.id, 2));
                        }
                    }
                }
            }
            let icons = IconSettings::load();
            if icons.theme != icon_theme {
                icon_theme = icons.theme;
            }
            placement_check = Instant::now() + std::time::Duration::from_secs(1);
        }
        for expired in notes.advance(dt) {
            if expired.id != 0 {
                with_notifications(&bus_slot, |b| b.signal_closed(expired.id, 1));
            }
        }
        state.notifications = notes.history_len();
        if animating_popup == ActivePopup::Calendar && target_progress > 0.0 {
            // Otwarte centrum pokazuje nowe wpisy od razu — kropka nie jest potrzebna.
            unseen = 0;
        }
        state.unseen = unseen;
        if animating_popup != ActivePopup::Calendar || target_progress <= 0.0 {
            notify_hover = None;
        }

        // Sygnatura stanu — liczymy ją **przed** rysowaniem, żeby dało się pominąć całą
        // klatkę, gdy nic się nie zmieniło (np. sam ruch kursora nad tym samym kafelkiem).
        let mut th: u64 = state.tasks.len() as u64;
        for t in &state.tasks {
            th = th.wrapping_mul(1_099_511_628_211).wrapping_add(
                u64::from(t.active)
                    ^ (u64::from(t.minimized) << 1)
                    ^ (u64::from(t.maximized) << 2)
                    ^ t.title.len() as u64,
            );
        }
        for tg in &state.toggles {
            let mut lh: u64 = 0;
            for b in tg.label.bytes() {
                lh = lh.wrapping_mul(31).wrapping_add(u64::from(b));
            }
            th = th
                .wrapping_mul(1_099_511_628_211)
                .wrapping_add(u64::from(tg.active) ^ lh);
        }
        th = th
            .wrapping_mul(1_099_511_628_211)
            .wrapping_add(state.user.len() as u64);
        th = th
            .wrapping_mul(1_099_511_628_211)
            .wrapping_add(state.workspaces as u64 ^ ((state.current_ws as u64) << 8));
        // Historia powiadomień zmienia się niezależnie od toastów.
        th = th
            .wrapping_mul(1_099_511_628_211)
            .wrapping_add(notes.history_len() as u64 ^ ((u64::from(dnd)) << 16));
        if let Some(n) = notes.history().last() {
            for b in n.title.bytes() {
                th = th.wrapping_mul(31).wrapping_add(u64::from(b));
            }
        }

        // Stan hoveru wchodzi do sygnatury klatki — bez tego szybka ścieżka
        // „tylko ruch kursora” pomijałaby podświetlenie nowego elementu.
        let hp = hover.position();
        let panel_hover = (
            hp.is_some_and(|p| burger.contains(p)),
            hp.is_some_and(|p| clock_r.contains(p)),
            hp.is_some_and(|p| panel::indicator_at_at(bar, panel_position, theme, p).is_some()),
            hp.and_then(|p| panel::task_at_at(bar, panel_position, theme, text, &state, p)),
            hp.and_then(|p| panel::workspace_at_at(bar, panel_position, theme, text, &state, p)),
            hp.and_then(|p| panel::indicator_at_at(bar, panel_position, theme, p)),
            hp.and_then(|p| panel::tray_at_at(bar, panel_position, theme, text, &state, p)),
        );
        let launcher_open = animating_popup == ActivePopup::Launcher && target_progress > 0.0;
        // Hover chipu kategorii wymusza przerysowanie (stary przełącznik widoków
        // zastąpiły chipy).
        //
        // Category-chip hover forces a repaint (the old view switcher is gone).
        let launcher_view_hover = if launcher_open && launcher.search.trim().is_empty() {
            let chips = launcher.chips_cached(&apps);
            hp.and_then(|p| {
                panel::launcher_sidebar_at(larea, theme, text, &chips, p, &i18n.borrow())
            })
            .and_then(|hit| match hit {
                LauncherSidebarHit::Category(category) => {
                    chips.iter().position(|candidate| *candidate == category)
                }
                _ => None,
            })
        } else {
            None
        };
        let launcher_clear_hover = launcher_open
            && !launcher.search.is_empty()
            && hp.is_some_and(|p| panel::launcher_search_clear_at(larea, p));
        let quick_hover: Option<panel::QuickHit> =
            if animating_popup == ActivePopup::Quick && target_progress > 0.0 {
                let quick_sections = panel::QuickSections {
                    has_brightness: brightness_state.is_some(),
                    has_media: media.current().is_some(),
                };
                hp.and_then(|p| {
                    panel::quick_hit_for(
                        panel::quick_panel_rect_for(bar, panel_position, theme, quick_sections),
                        theme,
                        quick_sections,
                        p,
                    )
                })
            } else {
                None
            };
        let tray_hover: Option<usize> = if animating_popup == ActivePopup::Tray
            && target_progress > 0.0
        {
            hp.and_then(|p| panel::tray_menu_hit_at(bar, panel_position, theme, text, &state, p))
        } else {
            None
        };
        let tray_context_hover: Option<usize> =
            if animating_popup == ActivePopup::TrayContext && target_progress > 0.0 {
                tray_context.as_ref().and_then(|ctx| {
                    hp.and_then(|p| panel::tray_context_hit(ctx.rect, &ctx.rows, p))
                })
            } else {
                None
            };
        let wifi_hover: Option<WifiAction> =
            if animating_popup == ActivePopup::Wifi && target_progress > 0.0 {
                let wrect = panel::wifi_popup_rect_at(bar, panel_position, theme, text, &state);
                let conn = state
                    .toggles
                    .iter()
                    .find(|t| t.action == ToggleAction::Wifi && t.active)
                    .map(|t| t.label.as_str());
                hp.and_then(|p| panel::wifi_popup_hit(wrect, theme, p, conn, &wifi_scan.current()))
            } else {
                None
            };
        let security_chip_hover = hp.is_some_and(|p| {
            panel::security_chip_rect_at(bar, panel_position, theme, text, &state)
                .is_some_and(|r| r.contains(p))
        });
        let security_details_hover = if security_details {
            let layout = panel::security_details_layout(size, theme, security_row_count);
            hp.is_some_and(|p| layout.close.contains(p))
        } else {
            false
        };
        let global_menu_bar_hover = if panel_position.is_horizontal() {
            state.global_menu.as_ref().and_then(|gm| {
                hp.and_then(|p| panel::global_menu_bar_hit(bar, theme, text, &state, gm, p))
            })
        } else {
            None
        };
        let global_menu_sig = (
            state.global_menu.as_ref().map(|g| g.app_name.clone()),
            state.global_menu.as_ref().map(|g| g.menus.len()),
            global_menu_open,
            global_menu_bar_hover,
            global_menu_hover,
        );
        let hover_targets = (
            panel_hover,
            launcher_view_hover,
            launcher_clear_hover,
            launcher.hover,
            quick_hover,
            wifi_hover,
            tray_hover,
            tray_context_hover,
            // Stack okien: otwarcie/zamknięcie i podświetlony wiersz muszą
            // wymuszać przerysowanie (sama zmiana wiersza to też nowa klatka).
            task_stack.as_ref().map(|s| s.group + 1).unwrap_or(0),
            task_stack_hover.map(|row| row + 1).unwrap_or(0),
        );

        // ── Stack okien: przy grupie >1 okna pokazujemy listę do wyboru. ──
        //
        // Group stack picker: a group with more than one window opens a list
        // under the taskbar button; the pointer can move into that list.
        let groups = panel::task_groups(&state.tasks);
        let group_hover = if popup_open {
            None
        } else {
            hp.and_then(|p| panel::task_group_at_at(bar, panel_position, theme, text, &state, p))
        };
        if let Some(stack) = &task_stack {
            // „Mostek” między przyciskiem a listą — wąska szczelina nie może
            // zamykać stacku, gdy kursor przesuwa się w dół do listy.
            let left = stack.rect.x().min(stack.anchor.x()) - 4.0;
            let right = stack.rect.right().max(stack.anchor.right()) + 4.0;
            let top = stack.anchor.y().min(stack.rect.y());
            let bottom = stack.anchor.bottom().max(stack.rect.bottom());
            let bridge = Rect::from_xywh(left, top, right - left, bottom - top);
            let keep = hp.is_some_and(|p| bridge.contains(p)) || group_hover == Some(stack.group);
            if popup_open || !keep {
                task_stack = None;
            }
        }
        if !popup_open {
            if let Some(group) = group_hover {
                if groups.get(group).is_some_and(|g| g.len() > 1) {
                    let rects =
                        panel::task_group_rects_at(bar, panel_position, theme, text, &state);
                    if let Some(anchor) = rects.get(group).copied() {
                        let members = groups[group].indices.clone();
                        let recreate = task_stack
                            .as_ref()
                            .map(|s| s.group != group || s.members != members)
                            .unwrap_or(true);
                        if recreate {
                            let rect = panel::task_stack_rect_at(
                                anchor,
                                bar,
                                panel_position,
                                members.len(),
                            );
                            task_stack = Some(TaskStackState {
                                group,
                                anchor,
                                rect,
                                members,
                            });
                        }
                    }
                }
            }
        }
        task_stack_hover = task_stack
            .as_ref()
            .and_then(|s| hp.and_then(|p| panel::task_stack_row_at(s.rect, s.members.len(), p)));
        let stacked = group_hover
            .and_then(|group| groups.get(group))
            .map(|group| group.len() > 1)
            .unwrap_or(false)
            || task_stack.is_some();

        // Podgląd okna pod przyciskiem aplikacji: żądanie wysyłamy raz na zmianę
        // celu, a obraz pokazujemy tylko, gdy wrócił z tym samym tokenem.
        //
        // Window preview under an app button: request once per target change and
        // show the image only when it comes back with the same token.
        let hovered_task = if stacked {
            None
        } else {
            hp.and_then(|p| panel::task_at_at(bar, panel_position, theme, text, &state, p))
        };
        let hovered_title = if popup_open {
            None
        } else {
            hovered_task
                .and_then(|index| state.tasks.get(index))
                .map(|task| wire_line(task.title.trim()))
                .filter(|title| !title.is_empty())
        };
        let preview_key = hovered_task.zip(hovered_title);
        if preview_key != last_preview_key {
            last_preview_key = preview_key;
            preview_nonce = preview_nonce.wrapping_add(1);
            preview_image = None;
            if let Some((index, title)) = &last_preview_key {
                if let Some(task) = state.tasks.get(*index) {
                    let app_id = wire_line(&task.app_id);
                    control_send(&format!(
                        "preview\t{}\t{}\t{}",
                        preview_nonce, app_id, title
                    ));
                }
            }
        }
        let preview_sig = (
            preview_nonce,
            preview_image
                .as_ref()
                .map(|(nonce, _)| *nonce)
                .unwrap_or(u64::MAX),
            last_preview_key
                .as_ref()
                .map(|(index, _)| index + 1)
                .unwrap_or(0),
        );

        let sig = (
            animating_popup as usize,
            (anim_progress * 1000.0) as u32,
            launcher.scroll as i64,
            launcher.search.len(),
            launcher.view as usize,
            launcher.selected.unwrap_or(usize::MAX),
            state.clock.clone(),
            volume_pct,
            volume_muted,
            (
                th,
                notes.placement() as usize,
                icon_theme as usize,
                hover_targets,
                clock_widget_hover,
            ),
            preview_sig,
            // Styl tray’a, wygląd paska i zawartość tray’a (ikony/etykiety/stany)
            // muszą wchodzić do sygnatury — inaczej zmiana z Ustawień nie wymusza
            // przerysowania paska.
            (
                usize::from(state.tray_labels),
                usize::from(panel_look == PanelLook::Floating),
                usize::from(panel_position.is_horizontal()),
                tray_signature(&state.tray),
            ),
        );
        let menu_sig = (
            task_menu
                .as_ref()
                .map(|m| m.task.wrapping_add(1))
                .unwrap_or(0),
            task_menu_hover.map(|i| i + 1).unwrap_or(0),
            notify_hover.map(|i| i + 1).unwrap_or(0),
            app_menu.as_ref().map(|m| m.app + 1).unwrap_or(0),
            app_menu_hover.map(|i| i + 1).unwrap_or(0),
            apps_stamp,
            security_stamp,
            usize::from(security_details),
            usize::from(security_chip_hover),
            usize::from(security_details_hover),
            (size.width.round() as u32, size.height.round() as u32),
            global_menu_sig,
        );

        // Dynamiczny rozmiar powierzchni powłoki: sam pasek (56 px) w spoczynku,
        // natychmiastowe rozszerzenie do CHROME_H/W przy dowolnym popupie/menu/OSD/toaście/podglądzie.
        let overlays_active = anim_progress > 0.001
            || popup_open
            || task_menu.is_some()
            || task_stack.is_some()
            || app_menu.is_some()
            || tray_context.is_some()
            || osd.visible()
            || notes.visible()
            || clock_widget_rect_now.is_some()
            || last_preview_key.is_some()
            || preview_image.is_some();
        let ((want_w, want_h), shrink_wait) = desired_layer_size(
            panel_position,
            overlays_active,
            surface_expanded,
            &mut shrink_deadline,
            Instant::now(),
        );
        surface_expanded = if panel_position.is_horizontal() {
            want_h > IDLE_CHROME_THICKNESS
        } else {
            want_w > IDLE_CHROME_THICKNESS
        };
        frame.set_layer_size(want_w, want_h);
        let changed = sig != last_sig || menu_sig != last_menu_sig;
        let animating = osd.visible()
            || notes.visible()
            || launcher_scroll_animating
            || (anim_progress - target_progress).abs() > 0.002;
        let interactive = frame
            .events
            .iter()
            .any(|e| !matches!(e, Event::PointerMotion { .. }));
        let motion_only = !frame.events.is_empty()
            && frame
                .events
                .iter()
                .all(|e| matches!(e, Event::PointerMotion { .. } | Event::PointerLeave));

        // Szybka ścieżka: wyłącznie ruch kursora i nic się nie zmieniło → nie rysujemy
        // ani nie wysyłamy bufora. Bez tego ruch myszy nad otwartym launcherem zajmował
        // procesor na okrągło (odczuwalne jako „zamrożenie” i 5 FPS).
        if motion_only && !animating && !changed {
            // Nie gubimy terminu odświeżania (zegar, odczyt `panel.conf`, histereza zwężenia):
            // `return` kasował zaplanowaną klatkę.
            let next_wait = shrink_wait
                .map(|w| w.min(std::time::Duration::from_millis(500)))
                .unwrap_or(std::time::Duration::from_millis(500));
            frame.request_frame_after(next_wait);
            last_sig = sig;
            last_menu_sig = menu_sig;
            return;
        }

        // Diagnostyka/zrzuty: pliki w `$XDG_RUNTIME_DIR` otwierają lub zamykają
        // odpowiedni panel bez wstrzykiwania wejścia.
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
            for (name, popup) in [
                ("luna-shell-launcher", ActivePopup::Launcher),
                ("luna-shell-quick", ActivePopup::Quick),
            ] {
                let trigger = std::path::Path::new(&rt).join(name);
                if trigger.exists() {
                    let _ = std::fs::remove_file(&trigger);
                    if target_progress == 0.0 {
                        animating_popup = popup;
                        target_progress = 1.0;
                    } else {
                        target_progress = 0.0;
                    }
                    // Stan jest natychmiastowy — kolejna klatka (timer powłoki) go pokaże.
                    anim_progress = target_progress;
                }
            }
            // Diagnostyka: aktywuj pierwszą ikonę tray’a.
            let trigger = std::path::Path::new(&rt).join("luna-shell-tray-activate");
            if trigger.exists() {
                let _ = std::fs::remove_file(&trigger);
                if let Some(item) = state.tray.first().cloned() {
                    with_tray(&tray_slot, |bus| bus.activate(&item, 0, 0));
                }
            }
            // Diagnostyka: kliknij pierwszą akcję menu kontekstowego tray’a.
            let trigger = std::path::Path::new(&rt).join("luna-shell-tray-menu-click");
            if trigger.exists() {
                let _ = std::fs::remove_file(&trigger);
                if let Some(item) = state.tray.first().cloned() {
                    if let Some(rows) = tray_menu_for(&tray_slot, &item) {
                        if let Some(row) = rows.iter().find(|r| r.enabled && !r.separator) {
                            let id = row.id;
                            with_tray(&tray_slot, |bus| bus.menu_event(&item, id));
                        }
                    }
                }
            }
            // Diagnostyka: otwórz menu kontekstowe pierwszej ikony tray’a.
            let trigger = std::path::Path::new(&rt).join("luna-shell-tray-menu");
            if trigger.exists() {
                let _ = std::fs::remove_file(&trigger);
                if let Some(item) = state.tray.first().cloned() {
                    if let Some(rows) = tray_menu_for(&tray_slot, &item) {
                        let anchor =
                            panel::tray_layout_at(bar, panel_position, theme, text, &state)
                                .icons
                                .first()
                                .map(|(r, _)| *r)
                                .unwrap_or_else(|| {
                                    Rect::from_xywh(
                                        bar.right() - 80.0,
                                        bar.y(),
                                        panel::TRAY_ICON,
                                        THICKNESS,
                                    )
                                });
                        let rect =
                            panel::tray_context_rect_at(anchor, panel_position, &rows, theme);
                        tray_context = Some(TrayContextState { item, rows, rect });
                        animating_popup = ActivePopup::TrayContext;
                        target_progress = 1.0;
                        anim_progress = 1.0;
                    }
                }
            }
        }

        // ── Rysowanie sceny ──
        let preference = frame.preference();
        let plugin_locale = i18n.borrow().language_code().to_owned();
        if Instant::now() >= plugin_warm_next {
            plugin_warm_next = Instant::now() + std::time::Duration::from_secs(2);
            plugin_host.warm(
                &[
                    Placement::PopupSettings,
                    Placement::PopupCalendar,
                    Placement::PopupNotifications,
                ],
                &plugin_locale,
            );
        }
        let calendar_widgets = if animating_popup == ActivePopup::Calendar && anim_progress > 0.001
        {
            plugin_host.render(Placement::PopupCalendar, &plugin_locale)
        } else {
            Vec::new()
        };
        let quick_widgets = if animating_popup == ActivePopup::Quick && anim_progress > 0.001 {
            plugin_host.render(Placement::PopupSettings, &plugin_locale)
        } else {
            Vec::new()
        };
        let mut ctx = PaintCtx::new(frame.scene, theme, text);

        // Uwaga: **nie rysujemy przygaszonego tła**. Powierzchnia powłoki ma wysokość
        // chrome (680 px), więc takie przygaszenie kończyło się twardą krawędzią
        // w połowie ekranu („cień na pół ekranu”). Pełnoekranowe przygaszenie wymaga
        // powierzchni na cały ekran — do zrobienia osobno.

        if panel_position.is_vertical() {
            panel::paint_panel_vertical(&state, &hover, &mut ctx, bar, panel_look);
        } else {
            panel::paint_panel_styled(&state, &hover, &mut ctx, bar, panel_look);
        }

        // Podgląd okna przy najechaniu na przycisk aplikacji (statyczny obraz
        // wyrenderowany przez kompozytor). Rysujemy tylko, gdy obraz odpowiada
        // bieżącemu żądaniu i żaden popup nie jest otwarty.
        //
        // Window preview on taskbar hover (a static image rendered by the
        // compositor). Draw only when the image matches the current request and
        // no popup is open.
        if let (Some((index, title)), Some((nonce, image))) =
            (last_preview_key.as_ref(), &preview_image)
        {
            if *nonce == preview_nonce && !popup_open {
                if let Some(task) = state.tasks.get(*index) {
                    // The task list may have changed since the request: only draw
                    // when the window at this index is still the same one.
                    //
                    // Lista zadań mogła się zmienić od żądania: rysujemy tylko,
                    // gdy pod tym indeksem nadal jest to samo okno.
                    if wire_line(task.title.trim()) == *title {
                        let rects = panel::task_rects_at(bar, panel_position, theme, text, &state);
                        if let Some(anchor) = rects.get(*index).copied() {
                            panel::paint_task_preview(
                                &mut ctx,
                                image.clone(),
                                title,
                                anchor,
                                bar,
                                panel_position,
                            );
                        }
                    }
                }
            }
        }

        // Lista okien stacku — pod przyciskiem taskbara, bez animacji.
        if !popup_open {
            if let Some(stack) = &task_stack {
                panel::paint_task_stack(
                    &mut ctx,
                    stack.rect,
                    &state.tasks,
                    &stack.members,
                    task_stack_hover,
                );
            }
        }

        // Rysowanie wysuniętego popupu/launchera z płynnym ruchem (slide)
        if anim_progress > 0.001 {
            match animating_popup {
                ActivePopup::Launcher => {
                    let slide = (1.0 - anim_progress) * -28.0;
                    let cur_larea = Rect::from_xywh(
                        larea.x(),
                        larea.y() + slide,
                        larea.width(),
                        larea.height(),
                    );
                    panel::paint_launcher(
                        &apps, &launcher, &hover, icon_theme, &mut ctx, cur_larea,
                    );
                    if let Some(menu) = &app_menu {
                        panel::paint_app_menu(&mut ctx, menu.rect, &menu.rows, app_menu_hover);
                    }
                }
                ActivePopup::Wifi => {
                    let slide = (1.0 - anim_progress) * -12.0;
                    let wrect =
                        panel::wifi_popup_rect_at(bar, panel_position, &frame.theme, text, &state);
                    let cur_wrect = Rect::from_xywh(
                        wrect.x(),
                        wrect.y() + slide,
                        wrect.width(),
                        wrect.height(),
                    );
                    let wifi_on = state
                        .toggles
                        .iter()
                        .find(|t| t.action == ToggleAction::Wifi)
                        .map(|t| t.active)
                        .unwrap_or(true);
                    let conn_ssid = state
                        .toggles
                        .iter()
                        .find(|t| t.action == ToggleAction::Wifi && t.active)
                        .map(|t| t.label.as_str());
                    panel::paint_wifi_popup(
                        &mut ctx,
                        cur_wrect,
                        wifi_on,
                        conn_ssid,
                        &wifi_scan.current(),
                        &hover,
                        &i18n.borrow(),
                    );
                }
                ActivePopup::Calendar => {
                    let slide = (1.0 - anim_progress) * -12.0;
                    let crect = panel::calendar_popup_rect_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        text,
                        &state,
                    );
                    let cur_crect = Rect::from_xywh(
                        crect.x(),
                        crect.y() + slide,
                        crect.width(),
                        crect.height(),
                    );
                    panel::paint_calendar_popup_with_events(
                        &mut ctx,
                        cur_crect,
                        &state.clock,
                        &state.date,
                        cal_year,
                        cal_month,
                        today_year,
                        today_month,
                        today_day,
                        cal_selected,
                        &calendar_events,
                        holiday_country.unwrap_or(""),
                        true,
                        &i18n.borrow(),
                    );
                    luna::plugins::paint_popup_stack(
                        &mut ctx,
                        cur_crect,
                        frame.size,
                        &calendar_widgets,
                    );
                }
                ActivePopup::Notifications => {
                    let slide = (1.0 - anim_progress) * -10.0;
                    let nrect = panel::notification_center_rect_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        notes.history_len(),
                    );
                    let cur = Rect::from_xywh(
                        nrect.x(),
                        nrect.y() + slide,
                        nrect.width(),
                        nrect.height(),
                    );
                    panel::paint_notification_center(
                        &mut ctx,
                        cur,
                        notes.history(),
                        dnd,
                        notify_hover,
                        &i18n.borrow(),
                    );
                }
                ActivePopup::Volume => {
                    let slide = (1.0 - anim_progress) * -10.0;
                    let vrect = panel::volume_popup_rect_at(
                        bar,
                        panel_position,
                        &frame.theme,
                        sound_sources.len(),
                    );
                    let cur = Rect::from_xywh(
                        vrect.x(),
                        vrect.y() + slide,
                        vrect.width(),
                        vrect.height(),
                    );
                    let names: Vec<String> = sound_sources
                        .iter()
                        .map(|d| d.description.clone())
                        .collect();
                    let active = sound_sources.iter().position(|d| d.is_default);
                    panel::paint_volume_popup(
                        &mut ctx,
                        cur,
                        volume_pct,
                        volume_muted,
                        &names,
                        active,
                        &hover,
                        &i18n.borrow(),
                    );
                }
                ActivePopup::Quick => {
                    let now_playing = media.current();
                    if stats && now_playing != last_media {
                        match &now_playing {
                            Some(m) => eprintln!("luna-shell: media: {} — {}", m.title, m.artist),
                            None => eprintln!("luna-shell: media: brak odtwarzacza"),
                        }
                        last_media = now_playing.clone();
                    }
                    let quick_sections = panel::QuickSections {
                        has_brightness: brightness_state.is_some(),
                        has_media: now_playing.is_some(),
                    };
                    let slide = (1.0 - anim_progress) * -10.0;
                    let qrect = panel::quick_panel_rect_for(
                        bar,
                        panel_position,
                        &frame.theme,
                        quick_sections,
                    );
                    let cur = Rect::from_xywh(
                        qrect.x(),
                        qrect.y() + slide,
                        qrect.width(),
                        qrect.height(),
                    );
                    let wifi_on = state
                        .toggles
                        .iter()
                        .find(|t| t.action == ToggleAction::Wifi)
                        .map(|t| t.active)
                        .unwrap_or(true);
                    let ssid = state
                        .toggles
                        .iter()
                        .find(|t| t.action == ToggleAction::Wifi && t.active)
                        .map(|t| t.label.as_str());
                    let media_info = now_playing.as_ref().map(|m| panel::QuickMedia {
                        title: &m.title,
                        artist: &m.artist,
                        playing: m.playing,
                        position_secs: m.position_secs,
                        duration_secs: m.duration_secs,
                    });
                    let data = panel::QuickData {
                        user: &state.user,
                        avatar: state.avatar.as_ref(),
                        preference,
                        dark: frame.theme.appearance == libluna_core::style::Appearance::Dark,
                        wifi_on,
                        ssid,
                        bluetooth: bluetooth_state,
                        airplane: !wifi_on && !matches!(bluetooth_state, Some((true, _))),
                        dnd,
                        night_light,
                        gamma_available: night_available,
                        power_saver,
                        power_fallback: !luna::system::ppd_available(),
                        volume: volume_pct,
                        muted: volume_muted,
                        brightness: brightness_state,
                        sink: audio_sink.as_deref(),
                        battery: battery_state,
                        media: media_info,
                    };
                    panel::paint_quick_panel(&mut ctx, cur, &data, &hover, &i18n.borrow());
                    luna::plugins::paint_popup_stack(&mut ctx, cur, frame.size, &quick_widgets);
                }
                ActivePopup::TaskMenu => {
                    if let Some(menu) = &task_menu {
                        if menu.task == usize::MAX {
                            // The REC tile shows a live timer while recording.
                            //
                            // Kafelek REC pokazuje licznik podczas nagrywania.
                            let labels: Vec<String> = match &record_info {
                                Some(info) => menu
                                    .labels
                                    .iter()
                                    .enumerate()
                                    .map(|(index, label)| {
                                        if matches!(
                                            menu.actions.get(index),
                                            Some(panel::TaskMenuAction::RecordStop)
                                        ) {
                                            format!(
                                                "{label} · {}",
                                                luna::record::format_elapsed(
                                                    luna::record::elapsed_ms(info)
                                                )
                                            )
                                        } else {
                                            label.clone()
                                        }
                                    })
                                    .collect(),
                                None => menu.labels.clone(),
                            };
                            panel::paint_screenshot_menu(
                                &mut ctx,
                                menu.rect,
                                &labels,
                                &menu.actions,
                                task_menu_hover,
                                &i18n.borrow(),
                            );
                        } else {
                            let slide = (1.0 - anim_progress) * -8.0;
                            let cur = Rect::from_xywh(
                                menu.rect.x(),
                                menu.rect.y() + slide,
                                menu.rect.width(),
                                menu.rect.height(),
                            );
                            panel::paint_task_menu(
                                &mut ctx,
                                cur,
                                &menu.labels,
                                &menu.actions,
                                task_menu_hover,
                            );
                        }
                    }
                }
                ActivePopup::Tray => {
                    let slide = (1.0 - anim_progress) * -8.0;
                    let rect =
                        panel::tray_menu_rect_at(bar, panel_position, &frame.theme, text, &state);
                    let cur =
                        Rect::from_xywh(rect.x(), rect.y() + slide, rect.width(), rect.height());
                    panel::paint_tray_menu(&mut ctx, cur, &state, tray_hover);
                }
                ActivePopup::TrayContext => {
                    if let Some(menu) = &tray_context {
                        let slide = (1.0 - anim_progress) * -8.0;
                        let cur = Rect::from_xywh(
                            menu.rect.x(),
                            menu.rect.y() + slide,
                            menu.rect.width(),
                            menu.rect.height(),
                        );
                        panel::paint_tray_context_menu(
                            &mut ctx,
                            cur,
                            &menu.rows,
                            tray_context_hover,
                        );
                    }
                }
                ActivePopup::GlobalMenu => {
                    if let (Some(gm), Some(target)) = (&state.global_menu, global_menu_open) {
                        let items = global_menu_items_for(
                            gm,
                            target,
                            active_global_menu.as_ref(),
                            &state.tasks,
                            &i18n.borrow(),
                        );
                        if let Some(anchor) = panel::global_menu_anchor_rect(
                            bar,
                            &frame.theme,
                            text,
                            &state,
                            gm,
                            target,
                        ) {
                            let drop_r = panel::global_menu_dropdown_rect(
                                anchor,
                                &items,
                                Rect::from_size(size),
                                &frame.theme,
                                text,
                            );
                            panel::paint_global_menu_dropdown(
                                &mut ctx,
                                drop_r,
                                &items,
                                global_menu_hover,
                            );
                        }
                    }
                }
                ActivePopup::None => {}
            }
        }

        if osd.visible() {
            let w = 340.0;
            osd.paint(
                &mut ctx,
                Rect::from_xywh(
                    content.x() + (content.width() - w) / 2.0,
                    content.y() + 16.0,
                    w,
                    72.0,
                ),
            );
        }
        if !popup_open {
            if let (Some(rect), Some(activity)) = (clock_widget_rect_now, clock_activity.as_ref()) {
                clock_widget::paint(
                    &mut ctx,
                    rect,
                    activity,
                    clock_now,
                    clock_widget_hover,
                    &i18n.borrow(),
                );
            }
        }
        notes.paint(
            &mut ctx,
            Rect::from_xywh(
                content.x(),
                content.y() + 8.0,
                content.width(),
                content.height().max(1.0),
            ),
        );

        // Szczegóły bezpieczeństwa — tylko informacyjnie.
        if security_details {
            let rows = security_detail_rows(&security_snapshot, &frame.theme, &i18n.borrow());
            let layout = panel::security_details_layout(size, &frame.theme, rows.len());
            let views: Vec<panel::SecurityDetailRow<'_>> = rows
                .iter()
                .map(|row| panel::SecurityDetailRow {
                    icon: row.icon,
                    app: &row.app,
                    capability: &row.capability,
                    remote: row.remote.as_deref(),
                    status: &row.status,
                    color: row.color,
                })
                .collect();
            let no_activity = i18n.borrow().tr("No activity").to_owned();
            let dismiss = i18n.borrow().tr("Dismiss").to_owned();
            panel::paint_security_details(
                &mut ctx,
                &layout,
                &views,
                &no_activity,
                &dismiss,
                security_details_hover,
                &i18n.borrow(),
            );
        }

        // Schowek aktualizujemy dopiero tutaj: wcześniej `theme`/`ctx` pożyczają
        // `frame`, a `copy_to_clipboard` potrzebuje wyłącznego dostępu.
        drop(ctx);
        if let Some(text) = clipboard_pending.take() {
            frame.copy_to_clipboard(text);
        }

        // Odświeżanie na sam ruch kursora ustawiamy jeszcze raz na końcu klatki:
        // menu otwarte w tej klatce (np. pastylka zrzutów) musi od razu reagować
        // na najechanie chipów. Pasek wymaga też żywego hoveru, a widoczny podgląd
        // okna musi zniknąć, gdy tylko kursor zjedzie z przycisku.
        //
        // Refresh-on-motion is set again at the end of the frame: a menu opened
        // in this frame (e.g. the screenshot pill) must react to chip hover
        // immediately. The bar also needs live hover feedback, and a visible
        // task preview must disappear as soon as the pointer leaves its button.
        let over_bar = hover.position().is_some_and(|p| bar.contains(p));
        frame.set_motion_redraw(
            (animating_popup != ActivePopup::None && target_progress > 0.0)
                || security_details
                || over_bar
                || last_preview_key.is_some(),
        );

        // Odłożony zrzut: ustawiamy termin klatki, w której wyślemy polecenie.
        //
        // Deferred screenshot: schedule the frame that sends the command.
        if let Some((_, ready_at)) = &pending_screenshot {
            let wait = ready_at.saturating_duration_since(Instant::now());
            frame.request_frame_after(wait.max(std::time::Duration::from_millis(8)));
        }

        // Diagnostyka: plik `$XDG_RUNTIME_DIR/luna-shell-panel-dump` zapisuje
        // bieżącą scenę paska do PNG (ten sam układ, który trafia na ekran).
        //
        // Diagnostic: the trigger file saves the current panel scene as a PNG
        // (the same layout that is presented on screen).
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
            let trigger = std::path::Path::new(&rt).join("luna-shell-panel-dump");
            if trigger.exists() {
                let _ = std::fs::remove_file(&trigger);
                let width = (size.width * frame.scale).round().max(1.0) as u32;
                let height = (size.height * frame.scale).round().max(1.0) as u32;
                let mut renderer = SoftwareRenderer::new(width, height);
                renderer.draw(&*frame.scene, frame.scale, frame.theme.colors.window_bg);
                if let Some(png) = renderer.encode_png() {
                    let _ =
                        std::fs::write(std::path::Path::new(&rt).join("luna-shell-panel.png"), png);
                }
            }
        }

        // Sygnatura była policzona przed rysowaniem (`sig`, `changed`, `animating`,
        // `interactive`) — tutaj tylko podejmujemy decyzję o kolejnej klatce.
        if let Some(wait) = shrink_wait {
            frame.request_frame_after(wait);
        }
        if interactive || animating || changed {
            frame.request_frame();
        }
        // Zegar i stan systemu odświeżają się także bez ruchu myszy.
        // Gdy widoczny jest widget licznika, odświeżamy go płynniej.
        let widget_live = clock_widget_rect_now.is_some_and(|_| {
            clock_activity.as_ref().is_some_and(|activity| {
                activity
                    .timer
                    .as_ref()
                    .is_some_and(|timer| timer.running && timer.remaining_at(clock_now) > 0)
                    || activity
                        .stopwatch
                        .as_ref()
                        .is_some_and(|stopwatch| stopwatch.running)
            })
        });
        let activity_exists = clock_activity
            .as_ref()
            .is_some_and(|activity| activity.has_activity(clock_now));
        let keep_alive = if widget_live {
            std::time::Duration::from_millis(250)
        } else if security_details {
            // Okno szczegółów: podświetlenie przycisku i szybka reakcja.
            std::time::Duration::from_millis(250)
        } else if activity_exists {
            // Aplikacja może właśnie zamknąć się z aktywnym licznikiem.
            std::time::Duration::from_millis(500)
        } else if startup.elapsed() < std::time::Duration::from_secs(8) {
            std::time::Duration::from_millis(500)
        } else if animating_popup == ActivePopup::Launcher {
            // Migający kursor wyszukiwania (faza 530 ms).
            std::time::Duration::from_millis(250)
        } else if animating_popup != ActivePopup::None && target_progress > 0.0 {
            // Otwarty panel/menu: szybciej wykrywamy zmiany i odświeżamy podświetlenia.
            std::time::Duration::from_millis(500)
        } else {
            // Instalacja pakietu ma pojawić się w launcherze bez restartu powłoki —
            // 2 s to kompromis między czasem reakcji a bezczynnym wybudzaniem.
            std::time::Duration::from_secs(2)
        };
        frame.request_frame_after(keep_alive);
        last_sig = sig;
        last_menu_sig = menu_sig;

        if stats {
            stat_frames += 1;
            stat_ms += t_frame.elapsed().as_secs_f64() * 1000.0;
            let secs = stat_report.elapsed().as_secs_f64();
            if secs >= 2.0 {
                eprintln!(
                    "luna-shell: {:.1} klatek/s | kod powłoki {:.2} ms/klatke",
                    stat_frames as f64 / secs,
                    stat_ms / stat_frames.max(1) as f64
                );
                stat_frames = 0;
                stat_ms = 0.0;
                stat_report = Instant::now();
            }
        }
    });
    if let Some(bridge) = &dock_bridge_shutdown {
        bridge.shutdown();
    }
    if restart.load(std::sync::atomic::Ordering::Relaxed) {
        // Pod nadzorcą sesji (`luna-session`) oddajemy sterowanie jemu — kod 75
        // oznacza „restart bez kary” i nie duplikujemy powłoki. Poza sesją
        // (ręczne uruchomienie) zachowujemy dotychczasowe samoodtworzenie.
        if std::env::var_os("LUNA_SESSION_SUPERVISED").is_some() {
            std::process::exit(75);
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
    }
    result
}

/// Polecenia wysyłane z pływającego Docka (osobny wątek `wlr-layer-shell`) do głównej pętli powłoki.
#[derive(Debug, Clone, Copy)]
enum DockCommand {
    ToggleLauncher,
    ActivateTask(usize),
    LaunchApp(usize),
}

struct DockBridge {
    items: std::sync::Mutex<Vec<panel::DockItem>>,
    commands: std::sync::Mutex<Vec<DockCommand>>,
    dock_waker: std::sync::Mutex<Option<WakeHandle>>,
    shell_waker: std::sync::Mutex<Option<WakeHandle>>,
    shutdown: std::sync::atomic::AtomicBool,
}

impl DockBridge {
    fn new() -> Self {
        Self {
            items: std::sync::Mutex::new(Vec::new()),
            commands: std::sync::Mutex::new(Vec::new()),
            dock_waker: std::sync::Mutex::new(None),
            shell_waker: std::sync::Mutex::new(None),
            shutdown: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn set_shell_waker(&self, waker: WakeHandle) {
        if let Ok(mut guard) = self.shell_waker.lock() {
            *guard = Some(waker);
        }
    }

    fn set_dock_waker(&self, waker: WakeHandle) {
        if let Ok(mut guard) = self.dock_waker.lock() {
            *guard = Some(waker);
        }
    }

    fn set_items(&self, items: Vec<panel::DockItem>) {
        if let Ok(mut guard) = self.items.lock() {
            *guard = items;
        }
        if let Ok(guard) = self.dock_waker.lock() {
            if let Some(w) = guard.as_ref() {
                w.wake();
            }
        }
    }

    fn snapshot_items(&self) -> Vec<panel::DockItem> {
        self.items.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn push_command(&self, cmd: DockCommand) {
        if let Ok(mut guard) = self.commands.lock() {
            guard.push(cmd);
        }
        if let Ok(guard) = self.shell_waker.lock() {
            if let Some(w) = guard.as_ref() {
                w.wake();
            }
        }
    }

    fn take_commands(&self) -> Vec<DockCommand> {
        self.commands
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    fn shutdown(&self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Ok(guard) = self.dock_waker.lock() {
            if let Some(w) = guard.as_ref() {
                w.wake();
            }
        }
    }

    fn is_shutdown(&self) -> bool {
        self.shutdown.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn dock_sync_signature(apps_stamp: u64, pinned: &[String], tasks: &[luna::toplevels::Task]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    apps_stamp.hash(&mut h);
    pinned.hash(&mut h);
    tasks.len().hash(&mut h);
    for t in tasks {
        t.app_id.hash(&mut h);
        t.title.hash(&mut h);
        t.active.hash(&mut h);
        t.minimized.hash(&mut h);
    }
    h.finish()
}

fn spawn_dock_thread(
    position: PanelPosition,
    bridge: std::sync::Arc<DockBridge>,
    system_dark: bool,
) {
    let _ = std::thread::Builder::new()
        .name("luna-dock".into())
        .spawn(move || {
            let (anchor, size) = match position {
                PanelPosition::Left => (
                    Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
                    (panel::DOCK_SURFACE_THICKNESS, 0),
                ),
                PanelPosition::Right => (
                    Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM,
                    (panel::DOCK_SURFACE_THICKNESS, 0),
                ),
                _ => (
                    Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    (0, panel::DOCK_SURFACE_THICKNESS),
                ),
            };
            let layer = LayerConfig {
                namespace: "luna-dock".to_owned(),
                layer: Layer::Top,
                anchor,
                size,
                margin: (0, 0, 0, 0),
                exclusive_zone: panel::DOCK_EXCLUSIVE_ZONE,
                keyboard: false,
                keyboard_exclusive: false,
                compact_when_empty: false,
            };
            let cfg = AppConfig::new("Luna Dock")
                .app_id("eu.paganlinux.Luna.Dock")
                .layer(layer)
                .transparent(true)
                .system_dark(system_dark)
                .escape_to_exit(false);

            let mut waker_set = false;
            let mut hovered: Option<usize> = None;
            let _ = run(cfg, move |frame: &mut Frame| {
                if !waker_set {
                    waker_set = true;
                    bridge.set_dock_waker(frame.waker());
                }
                if bridge.is_shutdown() {
                    frame.close();
                    return;
                }
                let items = bridge.snapshot_items();
                for ev in frame.events {
                    match ev {
                        Event::PointerMotion { position: p, .. } => {
                            hovered = panel::dock_hit(frame.size, position, &items, *p);
                        }
                        Event::PointerLeave => {
                            hovered = None;
                        }
                        Event::PointerButton(pe)
                            if pe.state == ButtonState::Pressed
                                && pe.button == PointerButton::Left =>
                        {
                            if let Some(idx) =
                                panel::dock_hit(frame.size, position, &items, pe.position)
                            {
                                if let Some(item) = items.get(idx) {
                                    match item {
                                        panel::DockItem::Launcher { .. } => {
                                            bridge.push_command(DockCommand::ToggleLauncher);
                                        }
                                        panel::DockItem::App {
                                            task_index: Some(ti),
                                            ..
                                        } => {
                                            bridge.push_command(DockCommand::ActivateTask(*ti));
                                        }
                                        panel::DockItem::App {
                                            app_index: Some(ai),
                                            ..
                                        } => {
                                            bridge.push_command(DockCommand::LaunchApp(*ai));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let dock = panel::dock_rect(frame.size, position, items.len());
                frame.set_input_region(InputRegion::Rects(vec![dock]));
                frame.set_motion_redraw(hovered.is_some());
                let mut ctx = PaintCtx::new(frame.scene, &frame.theme, frame.text);
                panel::paint_dock(&mut ctx, frame.size, position, &items, hovered);
            });
        });
}

fn launch_app_entry(launcher: &mut Launcher, app: &App) {
    launch_from_launcher(launcher, app);
}

fn global_menu_items_for(
    gm: &libluna_core::GlobalMenu,
    target: panel::GlobalMenuBarHit,
    active: Option<&luna::global_menu::ActiveGlobalMenu>,
    tasks: &[luna::toplevels::Task],
    i18n: &LunaI18n,
) -> Vec<libluna_core::GlobalMenuItem> {
    use libluna_core::GlobalMenuItem as Item;
    match target {
        panel::GlobalMenuBarHit::Menu(idx) => gm
            .menus
            .get(idx)
            .map(|m| m.items.clone())
            .unwrap_or_default(),
        panel::GlobalMenuBarHit::AppName => {
            let active_task = tasks.iter().find(|t| t.active);
            if let Some(task) = active_task {
                let mut items = Vec::new();
                if let Some(a) = active {
                    if !a.title.is_empty() {
                        items.push(Item::section(a.title.clone()));
                    }
                }
                items.push(Item::action("builtin.minimize", i18n.tr("Minimize")));
                items.push(Item::action(
                    "builtin.maximize",
                    if task.maximized {
                        i18n.tr("Restore")
                    } else {
                        i18n.tr("Maximize")
                    },
                ));
                items.push(Item::separator());
                items.push(Item::action("builtin.close", i18n.tr("Close")));
                items
            } else {
                vec![
                    Item::action("builtin.launcher", i18n.tr("Applications")),
                    Item::action("builtin.settings", i18n.tr("Settings")),
                    Item::separator(),
                    Item::action("builtin.lock", i18n.tr("Lock")),
                ]
            }
        }
    }
}

fn run_builtin_global_menu_action(
    id: &str,
    tasks: &[luna::toplevels::Task],
    toplevels: Option<&luna::toplevels::Toplevels>,
    animating_popup: &mut ActivePopup,
    target_progress: &mut f64,
    caret_epoch: &mut Instant,
) {
    let active_idx = tasks.iter().position(|t| t.active);
    match id {
        "builtin.minimize" => {
            if let (Some(tl), Some(idx)) = (toplevels, active_idx) {
                tl.minimize(idx);
            }
            *target_progress = 0.0;
        }
        "builtin.maximize" => {
            if let (Some(tl), Some(idx)) = (toplevels, active_idx) {
                let max = tasks.get(idx).is_some_and(|t| t.maximized);
                tl.set_maximized(idx, !max);
            }
            *target_progress = 0.0;
        }
        "builtin.close" => {
            if let (Some(tl), Some(idx)) = (toplevels, active_idx) {
                tl.close(idx);
            }
            *target_progress = 0.0;
        }
        "builtin.launcher" => {
            *animating_popup = ActivePopup::Launcher;
            *caret_epoch = Instant::now();
            *target_progress = 1.0;
        }
        "builtin.settings" => {
            luna::power::perform(luna::power::PowerAction::Settings);
            *target_progress = 0.0;
        }
        "builtin.lock" => {
            luna::power::perform(luna::power::PowerAction::Lock);
            *target_progress = 0.0;
        }
        _ => {
            *target_progress = 0.0;
        }
    }
}

/// Uchwyt do usługi powiadomień, wypełniany raz w wątku tła (patrz `main`).
type BusSlot = std::sync::Arc<std::sync::Mutex<Option<NotificationsBus>>>;
/// Ścieżki zrzutów zapisanych przez Selene, czekające na toast.
///
/// Paths of screenshots written by Selene, waiting for a toast.
type ScreenshotQueue = std::sync::Arc<std::sync::Mutex<Vec<String>>>;
/// Recording events from Selene, waiting for a toast.
///
/// Zdarzenia nagrywania z Selene, czekające na toast.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordEvent {
    Started(String),
    Stopped(String),
    Error(String),
}
type RecordQueue = std::sync::Arc<std::sync::Mutex<Vec<RecordEvent>>>;
/// Prepared launcher query from `launcher-search<TAB>text`.
///
/// Gotowe zapytanie launchera z `launcher-search<TAB>tekst`.
type LauncherSearchSlot = std::sync::Arc<std::sync::Mutex<Option<String>>>;
/// Gotowe podglądy okien: `(nonce, ścieżka PNG)`.
///
/// Finished window previews, waiting to be decoded: `(nonce, PNG path)`.
type PreviewQueue = std::sync::Arc<std::sync::Mutex<Vec<(u64, String)>>>;
type TraySlot = std::sync::Arc<std::sync::Mutex<Option<luna::tray::TrayBus>>>;

/// Menu kontekstowe przycisku okna w taskbarze.
struct TaskMenuState {
    task: usize,
    title: String,
    rect: Rect,
    labels: Vec<String>,
    actions: Vec<panel::TaskMenuAction>,
    /// Output names for the screenshot menu (`ScreenshotOutput(index)`).
    ///
    /// Nazwy wyjść dla menu zrzutów (`ScreenshotOutput(index)`).
    outputs: Vec<String>,
}

/// Lista okien jednej aplikacji (stack) pokazywana pod przyciskiem taskbara.
struct TaskStackState {
    /// Indeks grupy w `panel::task_groups`.
    group: usize,
    /// Prostokąt przycisku, pod którym wisi lista.
    anchor: Rect,
    rect: Rect,
    members: Vec<usize>,
}

/// Otwarte menu kontekstowe ikony tray’a.
struct TrayContextState {
    item: luna::tray::TrayItem,
    rows: Vec<luna::tray::TrayMenuRow>,
    rect: Rect,
}

/// Otwarte menu kontekstowe aplikacji w launcherze.
struct AppMenuState {
    /// Indeks w `apps` z chwili otwarcia menu.
    app: usize,
    rect: Rect,
    rows: Vec<panel::AppMenuRow>,
}

/// Efekt wybranej akcji menu aplikacji.
enum AppMenuEffect {
    None,
    /// Po uruchomieniu/odinstalowaniu zamknij launcher.
    CloseLauncher,
    /// Skopiuj polecenie do schowka (launcher zostaje otwarty).
    CopyCommand(String),
}

/// Pozycje menu kontekstowego aplikacji (PPM w launcherze).
fn app_menu_rows(app: &App, pinned: bool) -> Vec<panel::AppMenuRow> {
    use panel::{AppMenuAction, AppMenuRow};
    let has_exec = app.exec.is_some();
    let installed = app.desktop_path.is_some();
    let favorite = if pinned {
        app.tr("Remove from favorites")
    } else {
        app.tr("Add to favorites")
    };
    vec![
        AppMenuRow {
            label: app.tr("Open"),
            action: Some(AppMenuAction::Launch),
            enabled: has_exec,
            danger: false,
        },
        AppMenuRow {
            label: favorite,
            action: Some(AppMenuAction::ToggleFavorite),
            enabled: true,
            danger: false,
        },
        AppMenuRow {
            label: app.tr("Add to desktop"),
            action: Some(AppMenuAction::AddToDesktop),
            enabled: installed,
            danger: false,
        },
        AppMenuRow::separator(),
        AppMenuRow {
            label: app.tr("Open as administrator"),
            action: Some(AppMenuAction::OpenAsAdmin),
            enabled: has_exec,
            danger: false,
        },
        AppMenuRow {
            label: app.tr("Copy launch command"),
            action: Some(AppMenuAction::CopyCommand),
            enabled: has_exec,
            danger: false,
        },
        AppMenuRow::separator(),
        AppMenuRow {
            label: app.tr("Uninstall"),
            action: Some(AppMenuAction::Uninstall),
            enabled: installed,
            danger: true,
        },
    ]
}

/// Przesuwa podświetlenie menu o `delta`, pomijając separatory i wyłączone wpisy.
fn app_menu_step(
    rows: &[panel::AppMenuRow],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let selectable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.enabled && row.action.is_some())
        .map(|(i, _)| i)
        .collect();
    if selectable.is_empty() {
        return None;
    }
    let Some(pos) = current.and_then(|i| selectable.iter().position(|&r| r == i)) else {
        return if delta < 0 {
            selectable.last().copied()
        } else {
            selectable.first().copied()
        };
    };
    let last = selectable.len() as isize - 1;
    let next = (pos as isize + delta).clamp(0, last) as usize;
    Some(selectable[next])
}

/// Wykonuje akcję z menu kontekstowego aplikacji.
fn perform_app_menu(
    action: panel::AppMenuAction,
    app: &App,
    launcher: &mut Launcher,
) -> AppMenuEffect {
    use panel::AppMenuAction as A;
    match action {
        A::Launch => {
            launch_from_launcher(launcher, app);
            AppMenuEffect::CloseLauncher
        }
        A::ToggleFavorite => {
            launcher.toggle_pin(app);
            luna::launcher_conf::save_from(launcher);
            AppMenuEffect::None
        }
        A::AddToDesktop => {
            if let Some(path) = &app.desktop_path {
                // Pierwszy katalog z Ustawień, a gdy go brak — standardowy pulpit.
                let settings = libluna_core::desktop::DesktopSettings::load();
                let folder = settings
                    .folders
                    .first()
                    .cloned()
                    .unwrap_or_else(libluna_core::desktop::desktop_dir);
                let _ = libluna_core::desktop::add_shortcut_to(path, &folder);
            }
            // Launcher zostaje otwarty — użytkownik może dodać kolejne skróty.
            AppMenuEffect::None
        }
        A::OpenAsAdmin => {
            launch_app_as_admin(app);
            AppMenuEffect::CloseLauncher
        }
        A::CopyCommand => app
            .exec
            .clone()
            .map(AppMenuEffect::CopyCommand)
            .unwrap_or(AppMenuEffect::None),
        A::Uninstall => {
            open_store_package(app);
            AppMenuEffect::CloseLauncher
        }
    }
}

/// Przebudowuje listę aplikacji po instalacji pakietu lub zmianie języka.
///
/// Zwraca `true`, gdy lista została zastąpiona. Przy `reset` czyścimy pozycję
/// i przewinięcie (zmiana języka); przy odświeżeniu po instalacji zachowujemy
/// miejsce, w którym użytkownik był, i tylko ograniczamy zaznaczenie do listy.
fn reload_apps(
    apps: &mut Vec<App>,
    launcher: &mut Launcher,
    reset: bool,
    i18n: &Rc<RefCell<LunaI18n>>,
) -> bool {
    let desktop = luna::apps::scan();
    if desktop.is_empty() {
        return false;
    }
    luna::apps::refresh_icon_names();
    *apps = App::from_desktop_with_i18n(&desktop, Rc::clone(i18n));
    launcher.hover = None;
    if !launcher.chips(apps).contains(&launcher.category) {
        launcher.category = LauncherCategory::All;
    }
    if reset {
        launcher.selected = None;
        launcher.scroll = 0.0;
        launcher.carousel = 0;
    } else {
        let len = launcher.entries(apps).len();
        launcher.selected = if len == 0 {
            None
        } else {
            launcher.selected.map(|i| i.min(len - 1))
        };
    }
    true
}

/// Zamienia tytuł okna na jednoliniowy (protokół sterowania jest linijkowy).
fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// Odcisk stanu system traya do sygnatury klatki panelu.
///
/// Obejmuje kolejność i liczbę pozycji, etykietę (nazwa przy `tray = labels`),
/// status oraz ikonę — każda z tych zmian ma przerysować pasek.
fn tray_signature(items: &[luna::tray::TrayItem]) -> Vec<(String, String, u8, u8, String)> {
    items
        .iter()
        .map(|item| {
            let status = match item.status {
                luna::tray::TrayStatus::Passive => 0,
                luna::tray::TrayStatus::Active => 1,
                luna::tray::TrayStatus::NeedsAttention => 2,
            };
            let (kind, icon) = match &item.icon {
                luna::tray::TrayIcon::Named(name) => (0, name.clone()),
                luna::tray::TrayIcon::Pixmap(image) => (
                    1,
                    format!(
                        "{:p}:{}x{}",
                        std::sync::Arc::as_ptr(image),
                        image.width,
                        image.height
                    ),
                ),
                luna::tray::TrayIcon::None => (2, String::new()),
            };
            (item.id.clone(), item.label().to_owned(), status, kind, icon)
        })
        .collect()
}

/// Sprowadza znaki sterujące do spacji dla poleceń rozdzielanych tabulatorami.
///
/// Collapses control characters for tab-separated shell commands.
fn wire_line(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// Lists Selene's outputs (`name`, `WxH @ x,y scale`) over its IPC socket.
///
/// Pobiera listę wyjść Selene (nazwa, `WxH @ x,y scale`) przez gniazdo IPC.
fn selene_outputs() -> Vec<(String, String)> {
    use std::io::{Read, Write};
    let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") else {
        return Vec::new();
    };
    let path = std::path::Path::new(&runtime).join("selene.sock");
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(path) else {
        return Vec::new();
    };
    let _ = stream.write_all(b"outputs\n");
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
    let mut buffer = String::new();
    let _ = stream.read_to_string(&mut buffer);
    buffer
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.trim();
            let geometry = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                None
            } else {
                Some((name.to_owned(), geometry.to_owned()))
            }
        })
        .collect()
}

/// Maksymalny rozmiar pliku podglądu okna czytanego przez powłokę.
const PREVIEW_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Czyta podgląd tylko z regularnego pliku o ograniczonym rozmiarze.
///
/// Odrzuca FIFO, urządzenia i dowiązania, żeby `preview 1 /dev/zero`
/// nie wyczerpało pamięci powłoki.
fn read_preview_file(path: &std::path::Path) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > PREVIEW_MAX_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Wysyła polecenie do Selene (`$XDG_RUNTIME_DIR/luna-control`).
/// Input region while the launcher is open: the bar and the launcher card only.
///
/// Everything else stays transparent to the compositor, so a window underneath
/// can still be grabbed and dragged while the search field is open.
///
/// Region wejścia przy otwartym launcherze: tylko pasek i karta launchera.
/// Reszta ekranu jest przezroczysta dla kompozytora, więc okno pod spodem daje
/// się złapać i przeciągnąć mimo otwartego pola wyszukiwania.
fn launcher_input_rects(bar: Rect, larea: Rect) -> Vec<Rect> {
    vec![
        bar,
        // The card slides in from above; the margin covers the animation.
        //
        // Karta wjeżdża z góry; margines obejmuje animację.
        Rect::from_xywh(
            larea.x() - 6.0,
            larea.y() - 34.0,
            larea.width() + 12.0,
            larea.height() + 40.0,
        ),
    ]
}

fn control_send(line: &str) {
    use std::io::Write;
    let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") else {
        return;
    };
    let path = std::path::Path::new(&rt).join("luna-control");
    if let Ok(mut s) = std::os::unix::net::UnixStream::connect(path) {
        let _ = writeln!(s, "{line}");
    }
}

/// Polecenie odebrane na `luna-shell.sock` od kompozytora.
///
/// A command received on `luna-shell.sock` from the compositor.
#[derive(Debug, PartialEq, Eq)]
enum ShellCommand {
    LauncherToggle,
    /// Open the launcher with a prepared search query.
    ///
    /// Otwiera launcher z gotowym zapytaniem.
    LauncherSearch(String),
    /// Selene reports that focus moved away from the open launcher.
    ///
    /// Selene zgłasza, że focus odszedł od otwartego launchera.
    LauncherDismiss,
    /// Selene reports a click outside the shell while any panel popup is open.
    ///
    /// Selene zgłasza kliknięcie poza powłoką przy otwartym popupie panelu.
    PanelDismiss,
    ScreenshotMenu,
    Screenshot(String),
    /// A finished window preview for request `nonce`.
    ///
    /// Gotowy podgląd okna dla żądania `nonce`.
    Preview {
        nonce: u64,
        path: String,
    },
    /// A recording event from Selene.
    ///
    /// Zdarzenie nagrywania z Selene.
    Record(RecordEvent),
    Unknown,
}

fn parse_shell_command(line: &str) -> ShellCommand {
    let line = line.trim_end_matches(['\n', '\r']);
    if line == "launcher-toggle" {
        ShellCommand::LauncherToggle
    } else if line == "launcher-dismiss" {
        ShellCommand::LauncherDismiss
    } else if line == "panel-dismiss" {
        ShellCommand::PanelDismiss
    } else if let Some(text) = line.strip_prefix("launcher-search\t") {
        if text.is_empty() {
            ShellCommand::Unknown
        } else {
            ShellCommand::LauncherSearch(text.to_owned())
        }
    } else if line == "screenshot-menu" {
        ShellCommand::ScreenshotMenu
    } else if let Some(path) = line.strip_prefix("screenshot\t") {
        if path.is_empty() {
            ShellCommand::Unknown
        } else {
            ShellCommand::Screenshot(path.to_owned())
        }
    } else if let Some(rest) = line.strip_prefix("preview\t") {
        let (nonce, path) = rest.split_once('\t').unwrap_or((rest, ""));
        match nonce.trim().parse::<u64>() {
            Ok(nonce) if !path.is_empty() => ShellCommand::Preview {
                nonce,
                path: path.to_owned(),
            },
            _ => ShellCommand::Unknown,
        }
    } else if let Some(rest) = line.strip_prefix("record\t") {
        let (kind, detail) = rest.split_once('\t').unwrap_or((rest, ""));
        let detail = detail.trim().to_owned();
        match kind.trim() {
            "started" if !detail.is_empty() => ShellCommand::Record(RecordEvent::Started(detail)),
            "stopped" if !detail.is_empty() => ShellCommand::Record(RecordEvent::Stopped(detail)),
            "error" if !detail.is_empty() => ShellCommand::Record(RecordEvent::Error(detail)),
            _ => ShellCommand::Unknown,
        }
    } else {
        ShellCommand::Unknown
    }
}

/// Nasłuchuje poleceń z kompozytora na `$XDG_RUNTIME_DIR/luna-shell.sock`.
///
/// Obsługuje `launcher-toggle` (`Super+D`) oraz `screenshot<TAB><ścieżka>`
/// (toast po zapisaniu zrzutu ekranu). Gniazdo jest tworzone tylko przez główny
/// panel, żeby przy `LUNA_PANELS=all` instancje na dodatkowych monitorach nie
/// walczyły o ten sam plik.
fn spawn_launcher_listener(
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dismiss: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wake: libluna_platform::WakeHandle,
    screenshots: ScreenshotQueue,
    screenshot_menu: std::sync::Arc<std::sync::atomic::AtomicBool>,
    previews: PreviewQueue,
    records: RecordQueue,
    launcher_search: LauncherSearchSlot,
) {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    // Sesja ustawia `LUNA_PRIMARY=1` na instancji panelu głównego monitora
    // (indeks `LUNA_OUTPUT` może być wtedy różny od 0).
    let primary = std::env::var("LUNA_PRIMARY")
        .ok()
        .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
        .unwrap_or_else(|| {
            std::env::var("LUNA_OUTPUT")
                .map(|value| value.trim().is_empty() || value.trim() == "0")
                .unwrap_or(true)
        });
    if !primary {
        return;
    }

    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| libluna_core::runtime::ensure_runtime_dir().ok().flatten());
    let Some(runtime) = runtime else {
        return;
    };
    let path = runtime.join("luna-shell.sock");
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else {
        return;
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            // Read one line (commands are short, screenshot paths can be long).
            //
            // Czytamy jedną linię (polecenia są krótkie, ścieżki zrzutów mogą być długie).
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        buffer.extend_from_slice(&chunk[..read]);
                        if buffer.contains(&b'\n') || buffer.len() >= 4096 {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let command = String::from_utf8_lossy(&buffer);
            match parse_shell_command(&command) {
                ShellCommand::LauncherToggle => {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    wake.wake();
                }
                ShellCommand::LauncherDismiss | ShellCommand::PanelDismiss => {
                    dismiss.store(true, std::sync::atomic::Ordering::Relaxed);
                    wake.wake();
                }
                ShellCommand::ScreenshotMenu => {
                    screenshot_menu.store(true, std::sync::atomic::Ordering::Relaxed);
                    wake.wake();
                }
                ShellCommand::Screenshot(path) => {
                    if let Ok(mut pending) = screenshots.lock() {
                        pending.push(path);
                    }
                    wake.wake();
                }
                ShellCommand::Preview { nonce, path } => {
                    if let Ok(mut pending) = previews.lock() {
                        pending.push((nonce, path));
                    }
                    wake.wake();
                }
                ShellCommand::Record(event) => {
                    if let Ok(mut pending) = records.lock() {
                        pending.push(event);
                    }
                    wake.wake();
                }
                ShellCommand::LauncherSearch(text) => {
                    if let Ok(mut slot) = launcher_search.lock() {
                        *slot = Some(text);
                    }
                    wake.wake();
                }
                ShellCommand::Unknown => {}
            }
        }
    });
}

/// Nazwa pliku z pełnej ścieżki (do treści powiadomienia).
///
/// File name from a full path (for the notification body).
fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

/// Woła `f` z usługą powiadomień, jeśli jest już zarejestrowana.
fn with_notifications(slot: &BusSlot, f: impl FnOnce(&NotificationsBus)) {
    if let Ok(g) = slot.lock() {
        if let Some(bus) = g.as_ref() {
            f(bus);
        }
    }
}

/// Woła `f` z usługą tray’a, jeśli jest już zarejestrowana.
fn with_tray(slot: &TraySlot, f: impl FnOnce(&luna::tray::TrayBus)) {
    if let Ok(g) = slot.lock() {
        if let Some(bus) = g.as_ref() {
            f(bus);
        }
    }
}

/// Pobiera menu DBusMenu dla pozycji tray’a (jeśli usługa je udostępnia).
fn tray_menu_for(
    slot: &TraySlot,
    item: &luna::tray::TrayItem,
) -> Option<Vec<luna::tray::TrayMenuRow>> {
    slot.lock().ok()?.as_ref()?.menu(item)
}

/// Akcje powiadomienia zgody: Zezwól, Odmów i przełącznik zapamiętania wyboru.
fn security_prompt_actions(remember: bool, i18n: &LunaI18n) -> Vec<(String, String)> {
    let remember_label = if remember {
        i18n.tr("Remembered for this app")
    } else {
        i18n.tr("Remember for this app")
    };
    vec![
        ("security-allow".to_owned(), i18n.tr("Allow").to_owned()),
        ("security-deny".to_owned(), i18n.tr("Deny").to_owned()),
        ("security-remember".to_owned(), remember_label.to_owned()),
    ]
}

/// Powiadomienie-toast dla prośby o zgodę z `luna-security`.
fn security_notification(
    prompt: &luna::security::Prompt,
    remember: bool,
    i18n: &LunaI18n,
) -> Notification {
    let capability = i18n.tr(prompt.capability.label()).to_owned();
    let mut body = i18n.tr_args("Wants to use: {capability}", &[("capability", &capability)]);
    if let Some(remote) = &prompt.remote {
        body.push_str(&format!(" · {}: {remote}", i18n.tr("Remote server")));
    }
    let icon = match prompt.capability {
        luna::security::Capability::Microphone => IconName::Microphone,
        luna::security::Capability::Camera => IconName::Camera,
        luna::security::Capability::Network => IconName::Globe,
    };
    let mut notification = Notification::new(
        i18n.tr("Luna Security").to_owned(),
        prompt.name.clone(),
        body,
    )
    .with_icon(icon)
    .with_actions(security_prompt_actions(remember, i18n))
    .with_security_prompt(prompt.id.clone());
    // Prośba o zgodę nie może sama wygasnąć — czeka na decyzję użytkownika.
    notification.timeout = 0.0;
    notification
}

/// Utrzymuje powiadomienia zgód w zgodzie z bieżącą migawką `luna-security`.
///
/// Nowa prośba dostaje sticky toast z akcjami; gdy zniknie z migawki (decyzja,
/// CLI albo koniec aktywności aplikacji), jej toast i wpis historii są usuwane.
fn sync_security_notifications(
    snapshot: &luna::security::Snapshot,
    notes: &mut Notifications,
    remember: &mut HashMap<String, bool>,
    i18n: &LunaI18n,
) {
    let active: std::collections::HashSet<&str> = snapshot
        .prompts
        .iter()
        .map(|prompt| prompt.id.as_str())
        .collect();
    let stale: Vec<String> = remember
        .keys()
        .filter(|id| !active.contains(id.as_str()))
        .cloned()
        .collect();
    for id in stale {
        remember.remove(&id);
        notes.remove_security_prompt(&id);
    }
    for prompt in &snapshot.prompts {
        if !notes.security_prompt_visible(&prompt.id) {
            let state = remember.get(&prompt.id).copied().unwrap_or(false);
            remember.insert(prompt.id.clone(), state);
            notes.remove_security_prompt(&prompt.id);
            notes.push(security_notification(prompt, state, i18n));
        } else {
            remember.entry(prompt.id.clone()).or_insert(false);
        }
    }
}

/// Zamienia powiadomienie z magistrali D-Bus na toast Luny.
fn notification_from(inc: Incoming) -> Notification {
    // `app_icon`/`desktop-entry` z D-Busa bywa dokładniejszy niż sama nazwa aplikacji
    // (np. „Zed” wysyła `dev.zed.Zed`), więc przekazujemy go do doboru ikony.
    let icon = icon_for(
        inc.icon
            .as_deref()
            .or(inc.desktop_entry.as_deref())
            .unwrap_or(&inc.app_name),
    );
    let timeout = inc.timeout_secs();
    let mut n = Notification::new(inc.app_name, inc.summary, inc.body)
        .with_icon(icon)
        .with_id(inc.id)
        .with_actions(inc.actions)
        .with_desktop_entry(inc.desktop_entry)
        .with_luna_page(inc.luna_page);
    n.timeout = timeout;
    n
}

/// Otwiera aplikację, która wysłała powiadomienie.
///
/// Najpierw szuka istniejącego okna po `app_id` (aktywuje je — bez drugiej
/// instancji), a dopiero potem uruchamia wpis `.desktop`. Gdy wpisu nie ma,
/// próbuje dopasować nazwę wyświetlaną z launcher`a.
fn open_notification_source(
    entry: Option<&str>,
    fallback_name: &str,
    page: Option<&str>,
    toplevels: Option<&luna::toplevels::Toplevels>,
    apps: &[App],
) {
    let stem = entry
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.strip_suffix(".desktop").unwrap_or(value));
    if let Some(stem) = stem {
        if let Some(tl) = toplevels {
            if let Some(index) = tl
                .tasks()
                .iter()
                .position(|task| app_id_matches_entry(&task.app_id, stem))
            {
                tl.show(index);
                return;
            }
        }
        // Powiadomienie Luna Store z hintem `luna-page=updates`: otwórz Sklep
        // od razu na stronie aktualizacji (gdy okno już działa i tak nie ma
        // drugiej instancji — pokazujemy istniejące okno powyżej).
        if page == Some("updates") && stem.eq_ignore_ascii_case("eu.luna.Store") {
            if open_store_updates() {
                return;
            }
        }
        if let Some(app) = apps
            .iter()
            .find(|app| app_entry_stem(app).is_some_and(|name| name.eq_ignore_ascii_case(stem)))
        {
            launch_app(app);
            return;
        }
    }
    if let Some(app) = apps
        .iter()
        .find(|app| app.name.eq_ignore_ascii_case(fallback_name.trim()))
    {
        launch_app(app);
    }
}

/// Nazwa pliku `.desktop` bez rozszerzenia (np. `eu.luna.Store`).
fn app_entry_stem(app: &App) -> Option<&str> {
    app.desktop_path
        .as_deref()
        .and_then(std::path::Path::file_stem)
        .and_then(std::ffi::OsStr::to_str)
}

/// Czy `app_id` okna odnosi się do wpisu `.desktop` o nazwie `stem`.
fn app_id_matches_entry(app_id: &str, stem: &str) -> bool {
    let app_id = app_id.trim().to_lowercase();
    let stem = stem.trim().to_lowercase();
    if app_id.is_empty() || stem.is_empty() {
        return false;
    }
    app_id == stem || app_id.ends_with(&format!(".{stem}")) || stem.ends_with(&format!(".{app_id}"))
}

/// Dobiera ikonę pakietu do nazwy aplikacji wysyłającej powiadomienie.
fn icon_for(app: &str) -> IconName {
    let a = app.to_lowercase();
    if a.contains("file") || a.contains("plik") {
        IconName::Files
    } else if a.contains("term") {
        IconName::Terminal
    } else if a.contains("music") || a.contains("muzy") || a.contains("audio") {
        IconName::Music
    } else if a.contains("setting") || a.contains("ustaw") {
        IconName::Settings
    } else if a.contains("browser") || a.contains("przegl") {
        IconName::Search
    } else if a.contains("zed") || a.contains("code") || a.contains("editor") {
        IconName::Code
    } else {
        IconName::Info
    }
}

/// Buduje przełączniki paska z realnego stanu systemu.
/// Otwiera Ustawienia na stronie Sieć (gdy panel nie może połączyć bez hasła).
fn open_network_settings() {
    let _ = std::process::Command::new("luna-settings")
        .arg("--page")
        .arg("network")
        .spawn();
}

fn build_toggles(s: &luna::system::SystemStatus, i18n: &LunaI18n) -> Vec<Toggle> {
    let mut v = Vec::new();
    // Sieć i dźwięk na pasku to **same ikony** (bez nazwy sieci i bez „Dźwięk”) —
    // tak jak w nowoczesnych pulpitach. Pełna nazwa/SSID żyje w popupie.
    if let Some((on, ssid)) = &s.wifi {
        v.push(Toggle {
            label: ssid.clone().unwrap_or_else(|| "Wi-Fi".to_owned()),
            value: None,
            icon: IconName::Wifi,
            active: *on,
            action: ToggleAction::Wifi,
        });
    } else {
        v.push(Toggle {
            label: "Wi-Fi".to_owned(),
            value: None,
            icon: IconName::Wifi,
            active: false,
            action: ToggleAction::Wifi,
        });
    }
    if let Some((_pct, muted)) = s.volume {
        v.push(Toggle {
            label: i18n.tr("Sound").to_owned(),
            value: None,
            icon: IconName::Volume,
            active: !muted,
            action: ToggleAction::Volume,
        });
    } else {
        v.push(Toggle {
            label: i18n.tr("Sound").to_owned(),
            value: None,
            icon: IconName::Volume,
            active: true,
            action: ToggleAction::Volume,
        });
    }
    if let Some(b) = s.battery {
        v.push(Toggle {
            label: i18n.tr("Battery").to_owned(),
            value: Some(format!("{}%", b.percent)),
            icon: IconName::Battery,
            active: b.charging,
            action: ToggleAction::None,
        });
    }
    if let Some(pct) = s.brightness {
        v.push(Toggle {
            label: i18n.tr("Brightness").to_owned(),
            value: Some(format!("{pct}%")),
            icon: IconName::Brightness,
            active: pct > 0,
            action: ToggleAction::Brightness,
        });
    }
    v
}

/// Uruchamia aplikację z launchera i zapisuje ją na liście „ostatnio używane”.
fn launch_from_launcher(launcher: &mut Launcher, app: &App) {
    launch_app(app);
    launcher.remember_used(app);
    luna::launcher_conf::save_from(launcher);
}

/// Activates a launcher result. Returns `true` when the launcher should close.
///
/// Uruchamia wynik launchera. `true` = zamknij launcher.
fn activate_launcher_entry(
    launcher: &mut Launcher,
    apps: &[App],
    entry: &panel::LauncherEntry,
    clipboard: &mut Option<String>,
) -> bool {
    match entry {
        panel::LauncherEntry::App { index } => {
            if let Some(app) = apps.get(*index) {
                launch_from_launcher(launcher, app);
            }
            true
        }
        panel::LauncherEntry::File { path, .. } => {
            open_external(&path.to_string_lossy());
            true
        }
        panel::LauncherEntry::Calculator { result, .. } => {
            // Enter copies the result; the launcher stays open so the user can
            // keep editing the expression.
            //
            // Enter kopiuje wynik; launcher zostaje otwarty do dalszej edycji.
            *clipboard = Some(result.clone());
            false
        }
        panel::LauncherEntry::OpenUrl { url } | panel::LauncherEntry::SearchWeb { url, .. } => {
            open_external(url);
            true
        }
        panel::LauncherEntry::Section(_) => false,
    }
}

/// Opens a file or URL with the desktop's default handler.
///
/// Otwiera plik lub URL domyślną aplikacją środowiska.
fn open_external(target: &str) {
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    apply_display(&mut command);
    if command.spawn().is_ok() {
        return;
    }
    // Minimal installs may ship `gio` without `xdg-open`.
    //
    // Minimalne instalacje mogą mieć `gio` bez `xdg-open`.
    let mut fallback = std::process::Command::new("gio");
    fallback
        .args(["open", target])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    apply_display(&mut fallback);
    let _ = fallback.spawn();
}

/// Uruchamia aplikację, obsługując aplikacje konsolowe w emulatorze terminala oraz odpinając we/wy.
///
/// Każde uruchomienie (i każdy błąd) ląduje w `$XDG_STATE_HOME/luna/apps.log` — bez tego
/// „nie odpala się” nie da się zdiagnozować: `spawn` kończy się sukcesem nawet gdy
/// polecenia nie ma, a komunikat ginie w `/dev/null`.
fn launch_app(app: &App) {
    let Some(exec) = app.exec.clone() else { return };
    // Aplikacje GPU (Zed, Electron, Chrome) potrzebują `zwp_linux_dmabuf_v1`.
    // Z włączonym GPU Selene go ogłasza i aplikacje idą natywnie Waylandem;
    // bez GPU uruchamiamy je przez Xwayland (X11), który zawsze działa.
    let force_x11 = needs_x11(app);
    // 1) `gio launch` — standardowa ścieżka dla wpisów `.desktop` (obsługuje `Path=`,
    //    kody pól, `DBusActivatable`). Uruchamiamy je w wątku, bo `gio` potrafi zwrócić
    //    błąd PO starcie (np. „Nie można wczytać informacji o programie”) — wtedy
    //    musimy mieć szansę na fallback, a nie blokować powłoki.
    //    Aplikacje terminalowe pomijamy — `gio` nie otworzy im emulatora.
    //    Aplikacji wymuszonych na X11 **nie** uruchamiamy przez `gio`: wpisy z
    //    `DBusActivatable=true` są aktywowane przez magistralę, która ma własne
    //    środowisko (z `WAYLAND_DISPLAY`), więc nasze `env_remove` byłoby ignorowane
    //    i np. Zed dalej wybierałby Wayland/Vulkan.
    if !app.terminal && !force_x11 {
        if let Some(path) = app.desktop_path.clone() {
            let exec = exec.clone();
            std::thread::spawn(move || {
                let mut cmd = std::process::Command::new("gio");
                cmd.arg("launch")
                    .arg(&path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null());
                if force_x11 {
                    force_x11_env(&mut cmd);
                }
                apply_display(&mut cmd);
                match apps_log() {
                    Some(log) => {
                        cmd.stderr(std::process::Stdio::from(log));
                    }
                    None => {
                        cmd.stderr(std::process::Stdio::null());
                    }
                }
                let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
                if ok {
                    log_apps(&format!(
                        "start (gio launch{}): {}",
                        if force_x11 { ", X11" } else { "" },
                        path.display()
                    ));
                } else {
                    log_apps(&format!(
                        "gio launch nie powiódł się ({}), próbuję Exec: {exec}",
                        path.display()
                    ));
                    launch_direct(&exec, false, force_x11);
                }
            });
            return;
        }
    }
    // 2) Bez `gio`: bezpośrednie `Exec`.
    launch_direct(&exec, app.terminal, force_x11);
}

/// Uruchamia aplikację z uprawnieniami administratora.
///
/// `pkexec` uruchamia agenta polkit Luny (`luna-polkit`), który pokaże okno
/// z prośbą o hasło administratora. Aplikacje GUI uruchamiamy przez X11
/// (Xwayland) — root zwykle nie ma dostępu do gniazda Waylanda użytkownika.
///
/// `Exec` jest parsowane lokalnie do argv (bez `sh -c`), a program musi być
/// zaufanym plikiem roota; plik `.desktop` musi leżeć w
/// `/usr/share/applications` i nie być zapisywalny dla grupy/innych.
fn launch_app_as_admin(app: &App) {
    let Some(desktop) = app.desktop_path.as_deref().and_then(trusted_desktop_file) else {
        log_apps("admin: odmowa — brak zaufanego pliku .desktop");
        return;
    };
    let Some(exec) = app.exec.as_deref() else {
        return;
    };
    let Some((program, args)) = parse_desktop_exec(exec) else {
        log_apps("admin: odmowa — nie można sparsować Exec");
        return;
    };
    let program = if program.contains('/') {
        libluna_services::trusted::trusted_absolute_program(std::path::Path::new(&program))
    } else {
        libluna_services::trusted::trusted_program(&program)
    };
    let (Some(program), Some(pkexec), Some(env)) = (
        program,
        libluna_services::trusted::trusted_setuid_program("pkexec"),
        libluna_services::trusted::trusted_program("env"),
    ) else {
        log_apps("admin: odmowa — program lub pkexec nie jest zaufany");
        return;
    };

    let mut cmd = Command::new(pkexec);
    cmd.env_clear();
    cmd.arg(env)
        .arg(format!("PATH={}", libluna_services::trusted::SAFE_PATH));
    if let Ok(display) = std::env::var("DISPLAY") {
        cmd.arg(format!("DISPLAY={display}"));
    }
    if let Ok(auth) = std::env::var("XAUTHORITY") {
        cmd.arg(format!("XAUTHORITY={auth}"));
    }
    cmd.arg(&program).args(&args);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    match apps_log() {
        Some(log) => {
            cmd.stderr(std::process::Stdio::from(log));
        }
        None => {
            cmd.stderr(std::process::Stdio::null());
        }
    }
    match cmd.spawn() {
        Ok(_) => log_apps(&format!(
            "admin (pkexec): {} {:?} [{}]",
            program.display(),
            args,
            desktop.display()
        )),
        Err(err) => log_apps(&format!(
            "pkexec nie uruchomił {}: {err}",
            program.display()
        )),
    }
}

/// Plik `.desktop` musi być regularnym, root-owned plikiem w systemowym katalogu.
fn trusted_desktop_file(path: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;

    let real = std::fs::canonicalize(path).ok()?;
    if !real.starts_with("/usr/share/applications/") {
        return None;
    }
    let metadata = std::fs::metadata(&real).ok()?;
    if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return None;
    }
    Some(real)
}

/// Rozbija pole `Exec` na argv bez uruchamiania powłoki.
///
/// Obsługuje cudzysłowy i backslash jak GLib; kody pól `%f/%F/%u/%U` usuwa,
/// `%%` zamienia na `%`, a nieznane kody odrzuca.
fn parse_desktop_exec(exec: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => match ch {
                c if c == q => quote = None,
                '\\' if q == '"' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c => current.push(c),
            },
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    started = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        tokens.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                c => {
                    current.push(c);
                    started = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        tokens.push(current);
    }

    let mut argv = Vec::new();
    for token in tokens {
        let cleaned = strip_desktop_field_codes(&token)?;
        if !cleaned.is_empty() {
            argv.push(cleaned);
        }
    }
    if argv.is_empty() {
        return None;
    }
    let program = argv.remove(0);
    Some((program, argv))
}

fn strip_desktop_field_codes(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '%' => out.push('%'),
            // Pola plików/adresów są rozwijane przez powłokę/`gio`; tutaj je
            // pomijamy, bo nie znamy argumentów wybranych przez użytkownika.
            'f' | 'F' | 'u' | 'U' => {}
            _ => return None,
        }
    }
    Some(out)
}

/// Otwiera Sklep na pakiecie odpowiadającym aplikacji (ścieżka „Odinstaluj”).
///
/// Przekazujemy nazwę pliku `.desktop` (np. `org.gnome.Nautilus`); Sklep sam
/// dopasowuje ją do identyfikatora pakietu i otwiera jego szczegóły, gdzie jest
/// przycisk usuwania. Gdy `Exec` jest bardziej jednoznaczne, używamy też jego.
/// Ścieżka do binarki Sklepu: obok `luna-shell` (drzewo źródeł/portable) albo z PATH.
fn store_binary() -> std::ffi::OsString {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("luna-store")))
        .filter(|path| path.is_file())
        .map(|path| path.into_os_string())
        .unwrap_or_else(|| "luna-store".into())
}

fn spawn_store_args(args: &[&str]) -> bool {
    let mut cmd = Command::new(store_binary());
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    match apps_log() {
        Some(log) => {
            cmd.stderr(std::process::Stdio::from(log));
        }
        None => {
            cmd.stderr(std::process::Stdio::null());
        }
    }
    match cmd.spawn() {
        Ok(_) => {
            log_apps(&format!("sklep: {}", args.join(" ")));
            true
        }
        Err(err) => {
            log_apps(&format!("nie udało się uruchomić Sklepu: {err}"));
            false
        }
    }
}

/// Otwiera Sklep na stronie „Aktualizacje” (powiadomienie daemona).
fn open_store_updates() -> bool {
    spawn_store_args(&["--updates"])
}

fn open_store_package(app: &App) {
    let desktop_id = app
        .desktop_path
        .as_ref()
        .and_then(|path| path.file_stem())
        .map(|stem| stem.to_string_lossy().into_owned());
    let exec_id = app
        .exec
        .as_deref()
        .and_then(|exec| exec.split_whitespace().next())
        .map(|bin| {
            std::path::Path::new(bin)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| bin.to_owned())
        });
    let Some(query) = desktop_id.or(exec_id) else {
        return;
    };
    if !spawn_store_args(&["--package", &query]) {
        log_apps(&format!("nie udało się otworzyć Sklepu dla {query}"));
    }
}

/// Czy kompozytor ogłasza klientom `zwp_linux_dmabuf_v1` (ścieżkę GPU).
///
/// Selene rejestruje ten global **tylko** przy `LUNA_GPU` i działającym EGL
/// (zob. `selene/src/main.rs`). Powłoka dostaje tę samą zmienną z `luna-session`,
/// więc to wiarygodny sygnał, czy aplikacja GPU może zostać na Waylandzie.
fn wayland_gpu_available() -> bool {
    std::env::var("LUNA_GPU")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

/// Czy aplikacja wymaga XWaylanda (X11).
///
/// Aplikacje renderujące przez GPU (Zed, Electron, Chrome) potrzebują
/// `zwp_linux_dmabuf_v1`. Gdy Selene go nie ogłasza (brak `LUNA_GPU` albo EGL),
/// zostają na X11 — bez dmabuf nie utworzą powierzchni Wayland. Przy włączonym
/// GPU idą **natywnie Waylandem**, a X11 jest już tylko fallbackiem.
/// Własne wpisy wymusisz zmienną `LUNA_X11_APPS` (np. `LUNA_X11_APPS=moja-aplikacja,inna`).
fn needs_x11(app: &App) -> bool {
    needs_x11_with(app, wayland_gpu_available())
}

/// Wariant `needs_x11` z jawnym stanem GPU (testowalny bez modyfikowania env).
fn needs_x11_with(app: &App, gpu: bool) -> bool {
    let mut hay =
        format!("{} {}", app.name, app.exec.as_deref().unwrap_or_default()).to_lowercase();
    if let Some(path) = &app.desktop_path {
        hay.push(' ');
        hay.push_str(&path.to_string_lossy().to_lowercase());
    }
    if let Ok(extra) = std::env::var("LUNA_X11_APPS") {
        for token in extra.split([',', ':', ';']) {
            let token = token.trim().to_lowercase();
            if !token.is_empty() && hay.contains(&token) {
                return true;
            }
        }
    }
    const X11_APPS: &[&str] = &[
        "dev.zed.zed",
        "/zed.app/",
        "google-chrome",
        "chromium",
        "code-insiders",
        "/usr/share/code/",
        "electron",
        "discord",
        "slack",
        "spotify",
    ];
    if X11_APPS.iter().any(|needle| hay.contains(needle)) {
        // Z GPU/dmabuf aplikacja utworzy powierzchnię Wayland — nie spychamy jej
        // na X11. Bez GPU zostaje dotychczasowe wymuszenie.
        return !gpu;
    }
    // Aplikacje XFCE/GTK3 z tradycyjnym paskiem menu: GTK3 pod Waylandem **zawsze**
    // rysuje własne CSD (nie pyta kompozytora o tryb dekoracji), więc nie da się mu
    // narzucić naszego paska. Przez Xwayland dostają nasz SSD — chyba że naprawdę
    // rysują CSD (`_MOTIF_WM_HINTS`), wtedy nie dublujemy ramki.
    const X11_UI: &[&str] = &[
        "thunar",
        "xfce4-",
        "xfce4_",
        "mousepad",
        "ristretto",
        "screenshooter",
    ];
    X11_UI.iter().any(|needle| hay.contains(needle))
}

/// Ustawia środowisko wymuszające backend X11 (XWayland).
fn force_x11_env(cmd: &mut std::process::Command) {
    cmd.env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("SDL_VIDEODRIVER", "x11")
        .env("CLUTTER_BACKEND", "x11")
        .env("MOZ_ENABLE_WAYLAND", "0");
    apply_display(cmd);
}

/// Backend X11 dla **terminala**, ale z zachowanym `WAYLAND_DISPLAY`.
///
/// Terminal ma działać na X11 (spójny pasek tytułu), a uruchamiane w nim
/// aplikacje Waylanda muszą widzieć gniazdo Selene.
fn force_x11_terminal_env(cmd: &mut std::process::Command) {
    cmd.env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("SDL_VIDEODRIVER", "x11")
        .env("CLUTTER_BACKEND", "x11")
        .env("MOZ_ENABLE_WAYLAND", "0");
    // Gniazdo: z bieżącego środowiska albo z markera sesji.
    let socket = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .and_then(|rt| {
                    std::fs::read_to_string(std::path::Path::new(&rt).join("luna-wayland")).ok()
                })
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    if let Some(socket) = socket {
        cmd.env("WAYLAND_DISPLAY", socket);
    }
    apply_display(cmd);
}

/// `DISPLAY` dla uruchamianych aplikacji.
///
/// Sesja startuje powłokę **od razu** po gnieździe Waylanda, zanim Xwayland zdąży
/// zgłosić gotowość, więc w środowisku powłoki może nie być `DISPLAY`. Numer ekranu
/// czytamy wtedy z markera `$XDG_RUNTIME_DIR/luna-display` (Selene zapisuje go, gdy
/// XWM naprawdę połączy się z X11). Sprawdzamy też gniazdo, żeby nie dać martwego `:N`.
fn display_for_children() -> Option<String> {
    if let Ok(d) = std::env::var("DISPLAY") {
        if !d.is_empty() {
            return Some(d);
        }
    }
    let rt = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let num = std::fs::read_to_string(std::path::Path::new(&rt).join("luna-display")).ok()?;
    let num = num.trim();
    if num.is_empty() || !std::path::Path::new(&format!("/tmp/.X11-unix/X{num}")).exists() {
        return None;
    }
    Some(format!(":{num}"))
}

/// Dopisuje `DISPLAY` (jeśli znamy działający ekran X11).
fn apply_display(cmd: &mut std::process::Command) {
    if let Some(display) = display_for_children() {
        cmd.env("DISPLAY", display);
    }
}

/// Emulatory terminala, których używamy dla wpisów `Terminal=true` (w kolejności).
const TERMINALS: &[&str] = &[
    "luna-terminal",
    "xfce4-terminal",
    "karton-terminal",
    "gnome-terminal",
    "konsole",
    "alacritty",
    "kitty",
    "foot",
    "xterm",
];

/// Buduje polecenie „terminal + program” dla wpisów `Terminal=true`.
///
/// Wcześniej jedynym kandydatem był `x-terminal-emulator` (na PaganOS nie istnieje),
/// więc **żaden** program konsolowy nie startował z launchera.
fn terminal_command(exec: &str) -> String {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(t) = std::env::var("TERMINAL") {
        if !t.trim().is_empty() {
            candidates.push(t);
        }
    }
    candidates.extend(TERMINALS.iter().map(|t| (*t).to_owned()));
    for term in candidates {
        let bin = term.split_whitespace().next().unwrap_or("");
        let found = if bin.contains('/') {
            std::path::Path::new(bin).is_file()
        } else {
            std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).any(|d| d.join(bin).is_file()))
                .unwrap_or(false)
        };
        if found {
            return format!("{term} -e {exec}");
        }
    }
    exec.to_owned()
}

/// Bezpośredni start `sh -c exec …` (fallback i aplikacje terminalowe).
fn launch_direct(exec: &str, terminal: bool, force_x11: bool) {
    // `%U`, `%F` itp. to kody pól `.desktop`; `gio` je rozwija, ale `sh -c` nie —
    // bez tego program dostawał dosłowny argument `%U`.
    let exec = strip_field_codes(exec);
    let line = if terminal {
        terminal_command(&exec)
    } else {
        format!("exec {exec}")
    };
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(&line);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    if force_x11 {
        if terminal {
            // Terminal działa przez X11 (nasz SSD), ale jego **dzieci** mają dostać
            // Wayland — inaczej `luna-files`/inne aplikacje Waylanda kończą się
            // `NoCompositor`, a GTK po cichu spada na X11.
            force_x11_terminal_env(&mut cmd);
        } else {
            force_x11_env(&mut cmd);
        }
    } else {
        apply_display(&mut cmd);
    }
    // Stderr aplikacji kierujemy do logu — tam trafia „command not found”, brak dyspleja itp.
    match apps_log() {
        Some(log) => {
            cmd.stderr(std::process::Stdio::from(log));
        }
        None => {
            cmd.stderr(std::process::Stdio::null());
        }
    }
    match cmd.spawn() {
        Ok(_) => log_apps(&format!(
            "start{}: {line}",
            if force_x11 { " (X11)" } else { "" }
        )),
        Err(e) => log_apps(&format!("BŁĄD startu ({exec}): {e}")),
    }
}

/// Usuwa kody pól `.desktop` (`%U`, `%F`, `%i`, …) z linii `Exec`.
///
/// Zostawiamy `%%` jako literalny znak `%` (tak definiuje to specyfikacja).
fn strip_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('%') => {
                chars.next();
                out.push('%');
            }
            Some(f) if f.is_ascii_alphabetic() => {
                chars.next();
            }
            _ => out.push('%'),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Uchwyt logu uruchamiania aplikacji (dopisywanie).
fn apps_log() -> Option<std::fs::File> {
    let base = std::env::var("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .ok()
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned());
            std::path::PathBuf::from(home).join(".local/state")
        });
    let dir = base.join("luna");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("apps.log"))
        .ok()
}

/// Dopisuje znacznikowaną godziną linię do logu uruchamiania aplikacji.
fn log_apps(msg: &str) {
    use std::io::Write;
    if let Some(mut f) = apps_log() {
        let _ = writeln!(f, "{} luna-shell: {}", now_clock_hhmm(), msg);
    }
}

/// Bieżąca godzina i data w czasie lokalnym — `("HH:MM", "DD.MM", rok, miesiąc, dzień)`.
/// Otwiera zegar na stronie pasującej do aktywnego licznika.
fn open_clock_activity(activity: &ClockActivity, now: i64) {
    let tab = if activity
        .timer
        .as_ref()
        .is_some_and(|timer| timer.is_active(now))
    {
        "timer"
    } else if activity
        .stopwatch
        .as_ref()
        .is_some_and(|stopwatch| stopwatch.is_active(now))
    {
        "stopwatch"
    } else {
        "clock"
    };
    let mut command = Command::new("luna-clock");
    command.arg("--tab").arg(tab);
    if let Err(err) = command.spawn() {
        eprintln!("luna-shell: nie udało się uruchomić luna-clock: {err}");
    }
}

/// Otwiera pełny kalendarz na wybranym dniu (albo na bieżącym miesiącu).
fn open_calendar_app(year: i64, month: u32, day: Option<u32>) {
    let mut command = Command::new("luna-clock");
    if let Some(day) = day {
        command
            .arg("--date")
            .arg(format!("{year:04}-{month:02}-{day:02}"));
    }
    if let Err(err) = command.spawn() {
        eprintln!("luna-shell: nie udało się uruchomić luna-clock: {err}");
    }
}

/// Otwiera okno szczegółów wtyczki (`luna-plugin-view`).
fn open_plugin_view(id: &str) {
    if let Err(err) = Command::new("luna-plugin-view")
        .arg("--plugin")
        .arg(id)
        .spawn()
    {
        eprintln!("luna-shell: nie udało się uruchomić luna-plugin-view ({id}): {err}");
    }
}

/// Zwraca identyfikator wtyczki, której karta w stosie obok popupu została kliknięta.
fn popup_widget_at(
    plugin_host: &mut PluginHost,
    locale: &str,
    placement: Placement,
    popup: Rect,
    bounds: Size,
    pos: libluna_core::Point,
) -> Option<String> {
    let widgets = plugin_host.render(placement, locale);
    let rects = luna::plugins::popup_stack_rects(popup, bounds, &widgets);
    widgets
        .iter()
        .zip(rects)
        .find(|(_, rect)| rect.contains(pos))
        .map(|(widget, _)| widget.plugin_id.clone())
}

fn now_clock_hhmm() -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    let res = unsafe { libc::localtime_r(&t, tm.as_mut_ptr()) };
    if !res.is_null() {
        let tm = unsafe { tm.assume_init() };
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        let secs = t as u64;
        let secs_of_day = secs % 86_400;
        format!("{:02}:{:02}", secs_of_day / 3600, (secs_of_day % 3600) / 60)
    }
}

fn now_clock_full(format: &DateFormat, i18n: &LunaI18n) -> (String, String, i64, u32, u32) {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    let res = unsafe { libc::localtime_r(&t, tm.as_mut_ptr()) };
    if !res.is_null() {
        let tm = unsafe { tm.assume_init() };
        let h = tm.tm_hour;
        let m = tm.tm_min;
        let y = tm.tm_year as i64 + 1900;
        let mo = tm.tm_mon as u32 + 1;
        let d = tm.tm_mday as u32;
        (
            format!("{h:02}:{m:02}"),
            format.full(CivilDate::from_ymd(y as i32, mo, d), i18n),
            y,
            mo,
            d,
        )
    } else {
        let secs = t as u64;
        let days = (secs / 86_400) as i64;
        let secs_of_day = secs % 86_400;
        let (h, m) = (secs_of_day / 3600, (secs_of_day % 3600) / 60);
        let (y, mo, d) = civil_from_days(days);
        (
            format!("{h:02}:{m:02}"),
            format.full(CivilDate::from_ymd(y as i32, mo, d), i18n),
            y,
            mo,
            d,
        )
    }
}

/// Data cywilna z liczby dni od 1970-01-01 (algorytm Hinnanta).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Tłumaczy keysym XKB na znak tekstowy do wyszukiwania w launcherze.
fn keysym_to_char(keysym: u32) -> Option<char> {
    match keysym {
        // ASCII (bez znaków sterujących).
        0x20..=0x7e => char::from_u32(keysym),
        // Latin-1 (np. ó, ä, ö, ü) — te keysymy pokrywają się z Unicode.
        0x00a0..=0x00ff => char::from_u32(keysym),
        // Latin Extended-A/B (polskie ą, ć, ę, ł, ń, ś, ź, ż) i dalsze bloki XKB,
        // których numeracja jest zgodna z Unicode.
        0x0100..=0x17ff => char::from_u32(keysym),
        // Jawny zakres Unicode w XKB (0x01000000 + U+XXXX).
        0x01000000..=0x0110ffff => char::from_u32(keysym - 0x01000000),
        _ => None,
    }
}

/// Wiersz okna szczegółów bezpieczeństwa (teksty już przetłumaczone).
struct SecurityRowData {
    icon: IconName,
    app: String,
    capability: String,
    remote: Option<String>,
    status: String,
    color: libluna_core::Color,
}

fn security_detail_rows(
    snapshot: &luna::security::Snapshot,
    theme: &libluna_core::Theme,
    i18n: &LunaI18n,
) -> Vec<SecurityRowData> {
    use luna::security::{Capability, Status};
    let mut rows = Vec::new();
    for activity in &snapshot.activities {
        for capability in &activity.caps {
            let (icon, label) = match capability {
                Capability::Microphone => (IconName::Microphone, i18n.tr("Microphone").to_owned()),
                Capability::Camera => (IconName::Camera, i18n.tr("Camera").to_owned()),
                Capability::Network => (IconName::Globe, i18n.tr("Remote server").to_owned()),
            };
            let (status, color) = match activity.status {
                Status::Allowed => (i18n.tr("Allowed").to_owned(), theme.colors.dim_text),
                Status::Ask => (i18n.tr("Awaiting consent").to_owned(), theme.colors.accent),
                Status::Denied => (i18n.tr("Denied").to_owned(), theme.colors.error),
            };
            rows.push(SecurityRowData {
                icon,
                app: activity.name.clone(),
                capability: label,
                remote: activity.remote.clone(),
                status,
                color,
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, exec: &str) -> App {
        App {
            i18n: Rc::new(RefCell::new(luna::i18n::new("en"))),
            icon: IconName::App,
            theme_icon: None,
            name: name.to_owned(),
            description: None,
            category: String::new(),
            categories: Vec::new(),
            exec: Some(exec.to_owned()),
            terminal: false,
            desktop_path: None,
        }
    }

    #[test]
    fn parses_compositor_socket_commands() {
        assert_eq!(
            parse_shell_command("launcher-toggle\n"),
            ShellCommand::LauncherToggle
        );
        assert_eq!(
            parse_shell_command("screenshot-menu\n"),
            ShellCommand::ScreenshotMenu
        );
        assert_eq!(
            parse_shell_command("launcher-search\t2+2\n"),
            ShellCommand::LauncherSearch("2+2".to_owned())
        );
        assert_eq!(
            parse_shell_command("launcher-search\t\n"),
            ShellCommand::Unknown
        );
        assert_eq!(
            parse_shell_command("launcher-dismiss\n"),
            ShellCommand::LauncherDismiss
        );
        assert_eq!(
            parse_shell_command("panel-dismiss\n"),
            ShellCommand::PanelDismiss
        );
        // Screenshot paths may contain spaces; the rest of the line is kept whole.
        assert_eq!(
            parse_shell_command("screenshot\t/home/u/Pictures/a b.png\n"),
            ShellCommand::Screenshot("/home/u/Pictures/a b.png".to_owned())
        );
        assert_eq!(parse_shell_command("screenshot\t\n"), ShellCommand::Unknown);
        assert_eq!(
            parse_shell_command("preview\t7\t/run/user/1000/luna-window-preview.png\n"),
            ShellCommand::Preview {
                nonce: 7,
                path: "/run/user/1000/luna-window-preview.png".to_owned(),
            }
        );
        assert_eq!(parse_shell_command("preview\t\n"), ShellCommand::Unknown);
        // Recording events carry the output file (which may contain spaces).
        //
        // Zdarzenia nagrywania niosą ścieżkę pliku (może zawierać spacje).
        assert_eq!(
            parse_shell_command("record\tstarted\t/home/u/Videos/a b.mkv\n"),
            ShellCommand::Record(RecordEvent::Started("/home/u/Videos/a b.mkv".to_owned()))
        );
        assert_eq!(
            parse_shell_command("record\tstopped\t/tmp/a.mkv\n"),
            ShellCommand::Record(RecordEvent::Stopped("/tmp/a.mkv".to_owned()))
        );
        assert_eq!(
            parse_shell_command("record\terror\tffmpeg nie ma libx264\n"),
            ShellCommand::Record(RecordEvent::Error("ffmpeg nie ma libx264".to_owned()))
        );
        assert_eq!(
            parse_shell_command("record\tstarted\t\n"),
            ShellCommand::Unknown
        );
        assert_eq!(
            parse_shell_command("record\tweird\tx\n"),
            ShellCommand::Unknown
        );
        assert_eq!(parse_shell_command("other\n"), ShellCommand::Unknown);
    }

    #[test]
    fn dynamic_layer_size_expands_immediately_and_shrinks_after_hysteresis() {
        let t0 = Instant::now();
        let mut deadline = None;

        // Idle starts compact.
        let (sz, wait) = desired_layer_size(PanelPosition::Top, false, false, &mut deadline, t0);
        assert_eq!(sz, (0, IDLE_CHROME_THICKNESS));
        assert!(wait.is_none());

        // Any overlay expands immediately (0 ms delay).
        let (sz, wait) = desired_layer_size(PanelPosition::Top, true, false, &mut deadline, t0);
        assert_eq!(sz, (0, CHROME_H));
        assert!(wait.is_none());

        // Closing overlay keeps expanded briefly with a wake timer.
        let (sz, wait) = desired_layer_size(PanelPosition::Top, false, true, &mut deadline, t0);
        assert_eq!(sz, (0, CHROME_H));
        assert!(wait.is_some());

        // After hysteresis elapses, shrinks back to compact bar height.
        let t1 = t0 + SHRINK_HYSTERESIS;
        let (sz, wait) = desired_layer_size(PanelPosition::Top, false, true, &mut deadline, t1);
        assert_eq!(sz, (0, IDLE_CHROME_THICKNESS));
        assert!(wait.is_none());

        // Vertical panel uses width instead of height.
        let (sz, _) = desired_layer_size(PanelPosition::Left, true, false, &mut deadline, t1);
        assert_eq!(sz, (CHROME_W, 0));
        let (sz, _) = desired_layer_size(PanelPosition::Right, false, false, &mut deadline, t1);
        assert_eq!(sz, (IDLE_CHROME_THICKNESS, 0));
    }

    #[test]
    fn launcher_input_region_leaves_windows_grabbable() {
        use libluna_core::Point;
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, 40.0);
        let larea = Rect::from_xywh(300.0, 70.0, 680.0, 500.0);
        let rects = launcher_input_rects(bar, larea);
        // The bar and the card still receive clicks...
        assert!(rects.iter().any(|r| r.contains(Point::new(640.0, 20.0))));
        assert!(rects.iter().any(|r| r.contains(Point::new(640.0, 300.0))));
        // ...but a window beside/below the card is reachable, so it can be dragged.
        assert!(!rects.iter().any(|r| r.contains(Point::new(100.0, 300.0))));
        assert!(!rects.iter().any(|r| r.contains(Point::new(1000.0, 700.0))));
    }

    #[test]
    fn direct_launch_strips_desktop_field_codes() {
        assert_eq!(strip_field_codes("zed %U"), "zed");
        assert_eq!(
            strip_field_codes("thunar %F --new-window"),
            "thunar --new-window"
        );
        assert_eq!(strip_field_codes("app %%U %f"), "app %U");
        assert_eq!(strip_field_codes("app --file=%f"), "app --file=");
    }

    #[test]
    fn gpu_apps_use_xwayland_without_gpu() {
        // Bez `zwp_linux_dmabuf_v1` aplikacja GPU nie utworzy powierzchni Wayland.
        assert!(needs_x11_with(
            &app("Zed", "/home/user/.local/zed.app/bin/zed %U"),
            false
        ));
        assert!(needs_x11_with(
            &app("Google Chrome", "google-chrome-stable %U"),
            false
        ));
    }

    #[test]
    fn gpu_apps_stay_on_wayland_with_gpu() {
        // Z GPU Selene ogłasza dmabuf, więc Zed/Chrome/Electron idą natywnie.
        assert!(!needs_x11_with(
            &app("Zed", "/home/user/.local/zed.app/bin/zed %U"),
            true
        ));
        assert!(!needs_x11_with(
            &app("Google Chrome", "google-chrome-stable %U"),
            true
        ));
        assert!(!needs_x11_with(&app("Electron", "electron %U"), true));
    }

    #[test]
    fn xfce_apps_use_xwayland_for_our_decorations() {
        // GTK3 pod Waylandem zawsze rysuje własne CSD; przez X11 dostaje nasz pasek.
        // To nie zależy od GPU — wymuszamy X11 w obu przypadkach.
        assert!(needs_x11_with(&app("Thunar", "thunar %U"), false));
        assert!(needs_x11_with(&app("Thunar", "thunar %U"), true));
        assert!(needs_x11_with(&app("Terminal", "xfce4-terminal"), true));
        assert!(needs_x11_with(&app("Mousepad", "mousepad %F"), true));
    }

    #[test]
    fn native_wayland_apps_stay_on_wayland() {
        assert!(!needs_x11_with(
            &app("Luna — widgety", "luna-showcase"),
            false
        ));
        assert!(!needs_x11_with(
            &app("Luna — widgety", "luna-showcase"),
            true
        ));
    }

    #[test]
    fn notification_app_ids_match_desktop_entries() {
        assert!(app_id_matches_entry("eu.luna.Store", "eu.luna.Store"));
        assert!(app_id_matches_entry("eu.luna.Store", "Store"));
        assert!(app_id_matches_entry("Store", "eu.luna.Store"));
        assert!(!app_id_matches_entry("org.gnome.Nautilus", "eu.luna.Store"));
        assert!(!app_id_matches_entry("", "eu.luna.Store"));
    }

    #[test]
    fn parses_desktop_exec_without_shell() {
        assert_eq!(
            parse_desktop_exec("firefox %u"),
            Some(("firefox".to_owned(), Vec::new()))
        );
        assert_eq!(
            parse_desktop_exec("env FOO=bar /usr/bin/app --flag 'two words' %F"),
            Some((
                "env".to_owned(),
                vec![
                    "FOO=bar".to_owned(),
                    "/usr/bin/app".to_owned(),
                    "--flag".to_owned(),
                    "two words".to_owned()
                ]
            ))
        );
        assert_eq!(strip_desktop_field_codes("100%%"), Some("100%".to_owned()));
    }

    #[test]
    fn rejects_dangerous_desktop_exec() {
        // Nieznany kod pola i niezamknięty cudzysłów są odrzucane.
        assert!(parse_desktop_exec("sh -c 'x").is_none());
        assert!(parse_desktop_exec("app %X").is_none());
        assert!(parse_desktop_exec("app; rm -rf /").is_some());
        // Średnik pozostaje zwykłym argumentem, nie operatorem powłoki.
        assert_eq!(
            parse_desktop_exec("app; rm -rf /").unwrap().1,
            vec!["rm".to_owned(), "-rf".to_owned(), "/".to_owned()]
        );
    }

    #[test]
    fn tray_signature_tracks_labels_status_and_icons() {
        fn item(title: &str, status: luna::tray::TrayStatus) -> luna::tray::TrayItem {
            luna::tray::TrayItem {
                service: ":1.42".into(),
                path: "/StatusNotifierItem".into(),
                id: "app".into(),
                title: title.into(),
                status,
                icon: luna::tray::TrayIcon::Named("icon".into()),
                menu: None,
            }
        }
        let base = item("App", luna::tray::TrayStatus::Active);
        let sig = tray_signature(std::slice::from_ref(&base));
        assert_eq!(sig, tray_signature(std::slice::from_ref(&base)));

        let renamed = item("Inna nazwa", luna::tray::TrayStatus::Active);
        assert_ne!(sig, tray_signature(std::slice::from_ref(&renamed)));

        let attention = item("App", luna::tray::TrayStatus::NeedsAttention);
        assert_ne!(sig, tray_signature(std::slice::from_ref(&attention)));

        let mut reiconed = base.clone();
        reiconed.icon = luna::tray::TrayIcon::Named("other".into());
        assert_ne!(sig, tray_signature(std::slice::from_ref(&reiconed)));

        assert_ne!(sig, tray_signature(&[base.clone(), base]));
    }

    #[test]
    fn security_prompt_becomes_sticky_notification_with_remember_option() {
        let i18n = luna::i18n::new("pl");
        let prompt = luna::security::Prompt {
            id: "firefox:mic".into(),
            app: "firefox".into(),
            name: "Firefox".into(),
            capability: luna::security::Capability::Microphone,
            remote: None,
            created: 1,
        };
        let notice = security_notification(&prompt, false, &i18n);
        assert_eq!(notice.timeout, 0.0, "prośba nie może wygasnąć sama");
        assert_eq!(notice.security_prompt.as_deref(), Some("firefox:mic"));
        let keys: Vec<&str> = notice.actions.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            ["security-allow", "security-deny", "security-remember"]
        );
        assert_eq!(notice.actions[2].1, "Zapamiętaj dla tej aplikacji");
        let remembered = security_notification(&prompt, true, &i18n);
        assert_eq!(remembered.actions[2].1, "Zapamiętane dla tej aplikacji");

        let mut notes = Notifications::new();
        let mut map = HashMap::new();
        let snapshot = luna::security::Snapshot {
            activities: Vec::new(),
            prompts: vec![prompt],
        };
        sync_security_notifications(&snapshot, &mut notes, &mut map, &i18n);
        assert!(notes.security_prompt_visible("firefox:mic"));
        assert_eq!(map.get("firefox:mic"), Some(&false));
        // Akcje mieszczą się w karcie toasta (PL etykiety są najdłuższe).
        let theme = libluna_core::Theme::dark();
        let text = libluna_render::TextEngine::system();
        let area = Rect::from_xywh(0.0, 48.0, 1280.0, 200.0);
        let card = notes.rect(area, 0);
        for rect in notes.action_rects(area, 0, &theme, &text) {
            assert!(rect.x() >= card.x() + 6.0, "akcja wyszła za lewą krawędź");
            assert!(rect.right() <= card.right() - 6.0);
        }
        notes.set_security_actions("firefox:mic", security_prompt_actions(true, &i18n));
        for rect in notes.action_rects(area, 0, &theme, &text) {
            assert!(
                rect.x() >= card.x() + 6.0,
                "zapamiętana akcja wyszła za lewo"
            );
            assert!(rect.right() <= card.right() - 6.0);
        }

        let empty = luna::security::Snapshot::default();
        sync_security_notifications(&empty, &mut notes, &mut map, &i18n);
        assert!(!notes.security_prompt_visible("firefox:mic"));
        assert!(map.is_empty());
        assert_eq!(notes.history_len(), 0);
    }
}
