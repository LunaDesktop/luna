//! `luna-plugin-view` — pełnoekranowe okno treści wtyczki.
//!
//! Otwierane kliknięciem widgetu (pulpit, popupy powłoki) albo ręcznie:
//! `luna-plugin-view --plugin weather`. Wtyczka zwraca treść z `detail(ctx)`
//! (np. prognoza 7 dni); gdy jej nie ma, libLuna pokazuje kartę widgetu.
//! Rysowanie i styl należą do `libluna_plugins::ui`.

use std::cell::RefCell;
use std::error::Error;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use libluna_core::{
    appearance, ButtonState, Event, PointerButton, Rect, Size, Theme, ThemeSettings, WindowEvent,
};
use libluna_i18n::LunaI18n;
use libluna_platform::{run, AppConfig, Frame, WakeHandle};
use libluna_plugins::ui::{detail_height, detail_width, paint_detail};
use libluna_plugins::{PluginManager, RenderedDetail};
use libluna_render::{Scene, TextLayout};
use libluna_widgets::{
    paint_overlay_scrollbar, scrollbar_hover_at, ControlsSide, HeaderBar, IconName, PaintCtx,
    Spinner, Toolbar, ToolbarState, WindowControl,
};
use luna::i18n;

/// Minimalny odstęp między automatycznymi odświeżeniami okna.
const MIN_REFRESH: Duration = Duration::from_secs(30);

enum LoadError {
    Missing,
}

type LoadResult = Result<RenderedDetail, LoadError>;

struct App {
    plugin_id: String,
    manual_locale: Option<String>,
    i18n: Rc<RefCell<LunaI18n>>,
    detail: Option<RenderedDetail>,
    error: Option<String>,
    loading: bool,
    loading_since: Instant,
    rx: Option<Receiver<LoadResult>>,
    scroll: f64,
    next_refresh: Instant,
    started: bool,
    pointer: Option<libluna_core::Point>,
    controls_hover: Option<WindowControl>,
    pending_close: bool,
    pending_minimize: bool,
    pending_maximize: bool,
    pending_move: bool,
}

impl App {
    fn new(plugin_id: String, manual_locale: Option<String>, i18n: Rc<RefCell<LunaI18n>>) -> Self {
        Self {
            plugin_id,
            manual_locale,
            i18n,
            detail: None,
            error: None,
            loading: false,
            loading_since: Instant::now(),
            rx: None,
            scroll: 0.0,
            next_refresh: Instant::now(),
            started: false,
            pointer: None,
            controls_hover: None,
            pending_close: false,
            pending_minimize: false,
            pending_maximize: false,
            pending_move: false,
        }
    }

    fn locale(&self) -> String {
        self.manual_locale
            .clone()
            .unwrap_or_else(|| self.i18n.borrow().language_code().to_owned())
    }

    fn tr(&self, key: &str) -> String {
        self.i18n.borrow().tr(key).to_owned()
    }

    fn title(&self) -> String {
        self.detail
            .as_ref()
            .map(|detail| {
                if detail.view.title.trim().is_empty() {
                    detail.name.clone()
                } else {
                    detail.view.title.clone()
                }
            })
            .unwrap_or_else(|| self.plugin_id.clone())
    }

    fn start_load(&mut self, waker: &WakeHandle, fresh: bool) {
        if self.rx.is_some() {
            return;
        }
        self.loading = true;
        self.loading_since = Instant::now();
        self.error = None;
        let id = self.plugin_id.clone();
        let locale = self.locale();
        let waker = waker.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let mut manager = PluginManager::system();
            let result = if fresh {
                manager.refresh_detail(&id, &locale)
            } else {
                manager.render_detail(&id, &locale)
            }
            .ok_or(LoadError::Missing);
            let _ = tx.send(result);
            waker.wake();
        });
    }

    fn poll_loader(&mut self, waker: &WakeHandle) {
        if let Some(rx) = self.rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok(detail)) => {
                    let refresh = Duration::from_secs(detail.refresh_secs.max(1));
                    self.next_refresh = Instant::now() + refresh.max(MIN_REFRESH);
                    self.detail = Some(detail);
                    self.error = None;
                    self.loading = false;
                    self.rx = None;
                }
                Ok(Err(LoadError::Missing)) => {
                    self.error = Some(self.tr("Plugin not found"));
                    self.loading = false;
                    self.rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.error = Some(self.tr("Could not load plugin"));
                    self.loading = false;
                    self.rx = None;
                }
            }
        }
        if self.started
            && self.rx.is_none()
            && !self.loading
            && self.detail.is_some()
            && Instant::now() >= self.next_refresh
        {
            self.start_load(waker, false);
        }
    }
}

fn parse_args() -> Result<(String, Option<String>), String> {
    let mut plugin = None;
    let mut locale = None;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--plugin" | "-p" => {
                index += 1;
                plugin = args.get(index).cloned();
            }
            "--locale" => {
                index += 1;
                locale = args.get(index).cloned();
            }
            "--help" | "-h" => {
                return Err("użycie: luna-plugin-view --plugin <id> [--locale pl]".to_owned());
            }
            value if !value.starts_with('-') && plugin.is_none() => {
                plugin = Some(value.to_owned());
            }
            _ => {}
        }
        index += 1;
    }
    match plugin.filter(|id| !id.trim().is_empty()) {
        Some(plugin) => Ok((plugin, locale)),
        None => Err("użycie: luna-plugin-view --plugin <id> [--locale pl]".to_owned()),
    }
}

fn semantic_icon(hint: &str) -> IconName {
    match hint.trim().to_ascii_lowercase().as_str() {
        "weather" => IconName::Brightness,
        "clock" => IconName::Clock,
        "terminal" => IconName::Terminal,
        "music" => IconName::Music,
        "bell" | "notifications" => IconName::Bell,
        "settings" => IconName::Settings,
        "globe" | "network" | "connect" => IconName::Globe,
        "chat" | "message" => IconName::Chat,
        "system" | "resources" | "cpu" | "memory" => IconName::Memory,
        "disk" | "storage" => IconName::Memory,
        "currency" | "money" | "rates" => IconName::Calculator,
        _ => IconName::Component,
    }
}

fn header_rect(size: Size, theme: &Theme) -> Rect {
    Rect::from_xywh(0.0, 0.0, size.width, theme.metrics.headerbar.height)
}

fn content_rect(size: Size, theme: &Theme) -> Rect {
    let header = header_rect(size, theme);
    let top = header.bottom() + 4.0;
    Rect::from_xywh(
        20.0,
        top,
        (size.width - 40.0).max(0.0),
        (size.height - top - 20.0).max(0.0),
    )
}

fn toolbar_for(detail: Option<&RenderedDetail>, plugin_id: &str) -> Toolbar {
    let (title, icon) = match detail {
        Some(detail) => {
            let title = if detail.view.title.trim().is_empty() {
                detail.name.clone()
            } else {
                detail.view.title.clone()
            };
            (title, semantic_icon(&detail.view.icon))
        }
        None => (plugin_id.to_owned(), IconName::Component),
    };
    Toolbar::new()
        .icon(icon)
        .title(title)
        .button(1, IconName::Refresh)
}

fn handle_events(
    app: &mut App,
    events: &[Event],
    size: Size,
    theme: &Theme,
    text: &dyn TextLayout,
    waker: &WakeHandle,
) {
    let header = header_rect(size, theme);
    let header_bar = HeaderBar::new().controls(ControlsSide::Right);
    let toolbar_rect = header_bar.controls_layout(header, theme).content;
    let actions = toolbar_for(app.detail.as_ref(), &app.plugin_id)
        .layout(toolbar_rect, theme, text)
        .actions;
    let viewport = content_rect(size, theme);
    for event in events {
        match event {
            Event::PointerMotion { position, .. } => {
                app.pointer = Some(*position);
                app.controls_hover = header_bar.control_at(header, theme, *position);
            }
            Event::PointerLeave => {
                app.pointer = None;
                app.controls_hover = None;
            }
            Event::PointerButton(button)
                if button.button == PointerButton::Left && button.state == ButtonState::Pressed =>
            {
                let pos = button.position;
                if let Some(control) = header_bar.control_at(header, theme, pos) {
                    match control {
                        WindowControl::Minimize => app.pending_minimize = true,
                        WindowControl::Maximize => app.pending_maximize = true,
                        WindowControl::Close => app.pending_close = true,
                    }
                    continue;
                }
                if actions.first().is_some_and(|rect| rect.contains(pos)) {
                    app.scroll = 0.0;
                    app.start_load(waker, true);
                    continue;
                }
                if header.contains(pos) {
                    app.pending_move = true;
                }
            }
            Event::Scroll(scroll) => {
                let width = detail_width(viewport);
                let total = app
                    .detail
                    .as_ref()
                    .map(|detail| detail_height(detail, width))
                    .unwrap_or(0.0);
                let max = (total - viewport.height()).max(0.0);
                app.scroll = (app.scroll + scroll.dy).clamp(0.0, max);
            }
            Event::Window(WindowEvent::CloseRequested) => app.pending_close = true,
            _ => {}
        }
    }
}

fn paint_message(ctx: &mut PaintCtx, viewport: Rect, message: &str, error: bool, phase: f64) {
    let t = ctx.theme;
    let width = viewport.width().min(420.0);
    let height = 150.0;
    let card = Rect::from_xywh(
        viewport.x() + (viewport.width() - width) * 0.5,
        viewport.y() + (viewport.height() - height) * 0.35,
        width,
        height,
    );
    ctx.scene
        .fill_rounded_rect(card, 20.0, t.colors.card_bg.with_alpha(0.92));
    ctx.scene
        .stroke_rounded_rect(card, 20.0, 1.0, t.colors.border);
    if error {
        let glyph = Rect::from_xywh(card.center().x - 20.0, card.y() + 32.0, 40.0, 40.0);
        libluna_widgets::paint_icon_themed(
            ctx,
            IconName::Info,
            glyph,
            t.colors.error,
            libluna_core::IconTheme::Monochrome,
        );
        ctx.label_center(
            card.center().x,
            card.y() + 96.0,
            message,
            14.0,
            libluna_core::style::weight::MEDIUM,
            t.colors.error,
        );
    } else {
        let mut spinner = Spinner::new();
        spinner.set_progress(phase);
        let side = spinner.size(t);
        spinner.paint(
            ctx,
            Rect::from_xywh(card.center().x - side * 0.5, card.y() + 42.0, side, side),
        );
        ctx.label_center(
            card.center().x,
            card.y() + 98.0,
            message,
            13.5,
            libluna_core::style::weight::NORMAL,
            t.colors.dim_text,
        );
    }
}

fn paint(app: &mut App, scene: &mut Scene, size: Size, theme: &Theme, text: &dyn TextLayout) {
    // Translucent window backdrop (like shell cards): the wallpaper shows through
    // and the cards keep the system's card transparency instead of an opaque slab.
    let dark = matches!(theme.appearance, libluna_core::style::Appearance::Dark);
    let backdrop_alpha = if dark { 0.62 } else { 0.72 };
    scene.fill_rect(
        Rect::from_size(size),
        theme.colors.window_bg.with_alpha(backdrop_alpha),
    );
    let header = header_rect(size, theme);
    let header_bar = HeaderBar::new().controls(ControlsSide::Right);
    let toolbar_rect = header_bar.controls_layout(header, theme).content;
    let viewport = content_rect(size, theme);
    let loading_phase = app.loading_since.elapsed().as_secs_f64() * 0.9;
    let pointer = app.pointer;
    let controls_hover = app.controls_hover;
    let error = app.error.clone();
    let loading_text = app.tr("Loading…");
    if let Some(detail) = app.detail.as_ref() {
        let width = detail_width(viewport);
        let total = detail_height(detail, width);
        let max = (total - viewport.height()).max(0.0);
        app.scroll = app.scroll.clamp(0.0, max);
    }
    let scroll = app.scroll;
    let detail = app.detail.as_ref();

    let mut ctx = PaintCtx::new(scene, theme, text);
    if theme.glass > 0.01 {
        libluna_widgets::paint_glass_backdrop(&mut ctx, Rect::from_size(size));
    }
    header_bar.paint(&mut ctx, header, controls_hover);
    toolbar_for(detail, &app.plugin_id).paint(
        &mut ctx,
        toolbar_rect,
        ToolbarState::pointer(pointer),
    );
    if let Some(detail) = detail {
        let width = detail_width(viewport);
        let total = detail_height(detail, width);
        paint_detail(&mut ctx, viewport, detail, scroll);
        if total > viewport.height() + 1.0 {
            let hovered = pointer.is_some_and(|p| scrollbar_hover_at(viewport, p, theme));
            paint_overlay_scrollbar(&mut ctx, viewport, scroll, total, hovered);
        }
    } else if let Some(message) = error {
        paint_message(&mut ctx, viewport, &message, true, 0.0);
    } else {
        paint_message(&mut ctx, viewport, &loading_text, false, loading_phase);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let (plugin_id, manual_locale) = match parse_args() {
        Ok(parsed) => parsed,
        Err(usage) => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    let i18n_rt = Rc::new(RefCell::new(i18n::from_config()));
    let poll_i18n = Rc::clone(&i18n_rt);
    let mut app = App::new(plugin_id.clone(), manual_locale, i18n_rt);
    let settings = ThemeSettings::load();
    let system_dark = appearance::system_dark();
    let app_id = libluna_plugins::pseudo_app_id(&plugin_id);
    let config = AppConfig::new(plugin_id)
        .poll(move || poll_i18n.borrow_mut().poll_config())
        .app_id(app_id)
        .transparent(true)
        .initial_size(540, 720)
        .settings(settings)
        .system_dark(system_dark)
        .escape_to_exit(true);

    let mut last_title = String::new();
    run(config, move |frame: &mut Frame| {
        let theme = frame.settings().resolve_themed(frame.system_dark());
        let waker = frame.waker();
        if !app.started {
            app.started = true;
            app.start_load(&waker, false);
        }
        app.poll_loader(&waker);
        handle_events(
            &mut app,
            frame.events,
            frame.size,
            &theme,
            frame.text,
            &waker,
        );
        app.poll_loader(&waker);

        paint(&mut app, frame.scene, frame.size, &theme, frame.text);

        let title = app.title();
        if title != last_title {
            frame.set_title(title.clone());
            last_title = title;
        }
        if app.pending_close {
            app.pending_close = false;
            frame.close();
        }
        if app.pending_minimize {
            app.pending_minimize = false;
            frame.minimize();
        }
        if app.pending_maximize {
            app.pending_maximize = false;
            frame.toggle_maximize();
        }
        if app.pending_move {
            app.pending_move = false;
            frame.begin_move();
        }
        if app.loading {
            frame.request_frame();
        } else if app.detail.is_some() {
            let delay = app
                .next_refresh
                .saturating_duration_since(Instant::now())
                .max(Duration::from_secs(1));
            frame.request_frame_after(delay);
        }
    })
}
