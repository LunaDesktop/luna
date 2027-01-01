//! Quick Panel (panel szybkich akcji): profil, kafelki 3×2, suwaki jasności i
//! głośności, wyjście audio, odtwarzacz MPRIS oraz akcje sesji.

use std::sync::Arc;

use libluna_core::style::weight;
use libluna_core::{Color, PanelPosition, Point, Rect, Theme, ThemePreference};
use libluna_i18n::LunaI18n;
use libluna_render::{ImageData, TextLayout};
use libluna_widgets::{frosted_bg, glass, paint_panel_edge, Hover, IconName, PaintCtx, Surface};

use super::{
    ellipsize, flip_for_bottom, indicator_rect_v, paint_avatar_image, paint_inner_surface,
    paint_soft_glow, panel_icon, place_popup, IndicatorKind,
};
use crate::system::BatteryStatus;

/// Szerokość panelu szybkich ustawień.
pub const QUICK_W: f64 = 420.0;
/// Pełna wysokość panelu szybkich ustawień (gdy widoczne są jasność i media).
pub const QUICK_H: f64 = 640.0;

/// Widoczne opcjonalne sekcje Quick Panelu — pozwala dynamicznie dopasować
/// wysokość karty, żeby na komputerze stacjonarnym lub bez odtwarzacza nie
/// zostawały puste dziury.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickSections {
    pub has_brightness: bool,
    pub has_media: bool,
}

impl QuickSections {
    pub const ALL: Self = Self {
        has_brightness: true,
        has_media: true,
    };
}

impl Default for QuickSections {
    fn default() -> Self {
        Self::ALL
    }
}

/// Dokładna wysokość Quick Panelu dla podanego zestawu aktywnych sekcji.
pub fn quick_panel_height(theme: &Theme, sections: QuickSections) -> f64 {
    let pad = theme.spacing.lg;
    let header_h = 54.0 + 12.0;
    let tiles_h = 2.0 * 76.0 + 8.0 + 12.0;
    let sliders_h = if sections.has_brightness {
        86.0 + 12.0
    } else {
        48.0 + 12.0
    };
    let output_h = 42.0 + 12.0;
    let media_h = if sections.has_media { 140.0 + 12.0 } else { 0.0 };
    let session_h = 56.0;
    (2.0 * pad + header_h + tiles_h + sliders_h + output_h + media_h + session_h).round()
}

/// Prostokąt panelu szybkich ustawień (wszystkie sekcje — zgodność wsteczna).
pub fn quick_panel_rect(bar: Rect, theme: &Theme) -> Rect {
    quick_panel_rect_sized(bar, theme, QuickSections::ALL)
}

fn quick_panel_rect_sized(bar: Rect, theme: &Theme, sections: QuickSections) -> Rect {
    let right = bar.right() - theme.spacing.md;
    let h = quick_panel_height(theme, sections);
    Rect::from_xywh(
        (right - QUICK_W).max(bar.x() + 8.0),
        bar.bottom() + 6.0,
        QUICK_W,
        h,
    )
}

/// Rozmieszczenie elementów Quick Panelu (spójne dla rysowania i trafień).
///
/// Układ odpowiada karcie z paska: profil, 3×2 kafelków akcji, pod-karta suwaków
/// jasności i głośności, wiersz wyjścia audio, opcjonalny odtwarzacz i przyciski sesji.
pub struct QuickLayout {
    pub header: Rect,
    pub avatar: Rect,
    /// `[0]` = przełącznik jasny/ciemny, `[1]` = Ustawienia systemu.
    pub header_buttons: [Rect; 2],
    /// Wi-Fi, Bluetooth, Samolot, Nie przeszkadzać, Tryb nocny, Oszczędzanie.
    pub tiles: [Rect; 6],
    /// Pod-karta grupująca suwaki (jasność + głośność).
    pub sliders_card: Rect,
    pub brightness_icon: Rect,
    /// Tor suwaka jasności (`Rect::ZERO`, gdy ukryty).
    pub brightness: Rect,
    /// Klikalna ikona głośności (wyciszenie).
    pub mute: Rect,
    /// Tor suwaka głośności.
    pub volume: Rect,
    /// Wiersz wyjścia audio („Wyjście: …”).
    pub output: Rect,
    /// Karta odtwarzacza (`Rect::ZERO`, gdy nic nie gra).
    pub media: Rect,
    pub media_art: Rect,
    /// Pasek postępu odtwarzania.
    pub media_progress: Rect,
    /// Poprzedni, play/pauza, następny (`Rect::ZERO`, gdy nic nie gra).
    pub media_buttons: [Rect; 3],
    /// Zablokuj ekran, wyloguj, uruchom ponownie, wyłącz komputer.
    pub session: [Rect; 4],
}

pub fn quick_layout(rect: Rect, theme: &Theme) -> QuickLayout {
    quick_layout_for(rect, theme, QuickSections::ALL)
}

pub fn quick_layout_for(rect: Rect, theme: &Theme, sections: QuickSections) -> QuickLayout {
    let pad = theme.spacing.lg;
    let x = rect.x() + pad;
    let w = rect.width() - 2.0 * pad;
    let mut y = rect.y() + pad;

    let header = Rect::from_xywh(x, y, w, 54.0);
    let avatar = Rect::from_xywh(x, y + 3.0, 48.0, 48.0);
    let settings_btn = Rect::from_xywh(x + w - 36.0, y + 9.0, 36.0, 36.0);
    let theme_btn = Rect::from_xywh(settings_btn.x() - 8.0 - 36.0, y + 9.0, 36.0, 36.0);
    y = header.bottom() + 12.0;

    let gap = 8.0;
    let tw = (w - 2.0 * gap) / 3.0;
    let th = 76.0;
    let mut tiles = [Rect::ZERO; 6];
    for row in 0..2 {
        for col in 0..3 {
            tiles[row * 3 + col] = Rect::from_xywh(
                x + col as f64 * (tw + gap),
                y + row as f64 * (th + gap),
                tw,
                th,
            );
        }
    }
    y += 2.0 * th + gap + 12.0;

    // Suwaki zgrupowane w jednej czystej pod-karcie (jasność opcjonalna na laptopach).
    let sliders_h = if sections.has_brightness { 86.0 } else { 48.0 };
    let sliders_card = Rect::from_xywh(x, y, w, sliders_h);
    let inner_pad_x = 12.0;
    let row_x = sliders_card.x() + inner_pad_x;
    let row_w = (sliders_card.width() - 2.0 * inner_pad_x).max(0.0);
    let track_x = row_x + 30.0;
    let track_w = (row_w - 30.0 - 44.0).max(0.0);
    let track_h = 6.0;
    let row_h = 34.0;
    let (brightness_icon, brightness, volume_y) = if sections.has_brightness {
        let by = sliders_card.y() + 7.0;
        let b_icon = Rect::from_xywh(row_x + 1.0, by + (row_h - 18.0) / 2.0, 18.0, 18.0);
        let b_track = Rect::from_xywh(track_x, by + row_h / 2.0 - track_h / 2.0, track_w, track_h);
        (b_icon, b_track, by + row_h + 4.0)
    } else {
        (Rect::ZERO, Rect::ZERO, sliders_card.y() + 7.0)
    };
    let mute = Rect::from_xywh(row_x - 3.0, volume_y + (row_h - 24.0) / 2.0, 24.0, 24.0);
    let volume = Rect::from_xywh(
        track_x,
        volume_y + row_h / 2.0 - track_h / 2.0,
        track_w,
        track_h,
    );
    y = sliders_card.bottom() + 12.0;

    let output = Rect::from_xywh(x, y, w, 42.0);
    y = output.bottom() + 12.0;

    let (media, art, progress, media_buttons) = if sections.has_media {
        let media = Rect::from_xywh(x, y, w, 140.0);
        let art = Rect::from_xywh(media.x() + 12.0, media.y() + 12.0, 60.0, 60.0);
        let text_x = art.right() + 14.0;
        let progress_w = (media.right() - 12.0 - 68.0 - text_x).max(0.0);
        let progress = Rect::from_xywh(text_x, media.y() + 62.0, progress_w, 4.0);
        let play = Rect::from_xywh(media.center().x - 19.0, media.y() + 90.0, 38.0, 38.0);
        let next = Rect::from_xywh(play.right() + 22.0, play.center().y - 12.0, 24.0, 24.0);
        let prev = Rect::from_xywh(play.x() - 22.0 - 24.0, play.center().y - 12.0, 24.0, 24.0);
        y = media.bottom() + 12.0;
        (media, art, progress, [prev, play, next])
    } else {
        (Rect::ZERO, Rect::ZERO, Rect::ZERO, [Rect::ZERO; 3])
    };

    let sw = (w - 3.0 * gap) / 4.0;
    let session = [
        Rect::from_xywh(x, y, sw, 56.0),
        Rect::from_xywh(x + sw + gap, y, sw, 56.0),
        Rect::from_xywh(x + 2.0 * (sw + gap), y, sw, 56.0),
        Rect::from_xywh(x + 3.0 * (sw + gap), y, sw, 56.0),
    ];

    QuickLayout {
        header,
        avatar,
        header_buttons: [theme_btn, settings_btn],
        tiles,
        sliders_card,
        brightness_icon,
        brightness,
        mute,
        volume,
        output,
        media,
        media_art: art,
        media_progress: progress,
        media_buttons,
        session,
    }
}

/// Trafienie w Quick Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickHit {
    /// Przełącznik motywu w nagłówku (jasny → ciemny → auto).
    Theme,
    /// Skrót do Ustawień systemu w nagłówku.
    Settings,
    Wifi,
    Bluetooth,
    Airplane,
    Dnd,
    /// Ciepła korekta gamma (night light).
    NightLight,
    /// Oszczędzanie energii.
    PowerSaver,
    /// Wiersz wyjścia audio.
    Output,
    Mute,
    Volume(u8),
    Brightness(u8),
    MediaPrevious,
    MediaPlayPause,
    MediaNext,
    Lock,
    Logout,
    Reboot,
    PowerOff,
}

/// Obszar trafienia cienkiego suwaka Quick Panelu (z tolerancją w pionie i poziomie).
pub fn quick_slider_hit_rect(track: Rect) -> Rect {
    Rect::from_xywh(
        track.x() - 6.0,
        track.y() - 9.0,
        track.width() + 12.0,
        track.height() + 18.0,
    )
}

fn slider_value(track: Rect, p: Point) -> Option<u8> {
    if !quick_slider_hit_rect(track).contains(p) {
        return None;
    }
    Some(slider_axis_value(track, p))
}

/// Wartość z osi X toru (0–100); bez sprawdzania Y — przy przeciąganiu kursor
/// może wyjechać poza tor, a wartość ma dalej podążać za nim.
fn slider_axis_value(track: Rect, p: Point) -> u8 {
    let fraction = ((p.x - track.x()) / track.width().max(1.0)).clamp(0.0, 1.0);
    (fraction * 100.0).round() as u8
}

/// Wartość suwaka głośności w panelu szybkim (drag poza torem też działa).
pub fn quick_volume_value(rect: Rect, theme: &Theme, p: Point) -> u8 {
    slider_axis_value(quick_layout(rect, theme).volume, p)
}

/// Wartość suwaka głośności dla dynamicznego układu sekcji.
pub fn quick_volume_value_for(
    rect: Rect,
    theme: &Theme,
    sections: QuickSections,
    p: Point,
) -> u8 {
    slider_axis_value(quick_layout_for(rect, theme, sections).volume, p)
}

/// Wartość suwaka jasności w panelu szybkim.
pub fn quick_brightness_value(rect: Rect, theme: &Theme, p: Point) -> u8 {
    slider_axis_value(quick_layout(rect, theme).brightness, p)
}

/// Wartość suwaka jasności dla dynamicznego układu sekcji.
pub fn quick_brightness_value_for(
    rect: Rect,
    theme: &Theme,
    sections: QuickSections,
    p: Point,
) -> u8 {
    slider_axis_value(quick_layout_for(rect, theme, sections).brightness, p)
}

/// Obszar trafienia suwaka głośności w popupie głośności (także dla kółka myszy).
pub fn volume_popup_slider_rect(rect: Rect, theme: &Theme) -> Rect {
    let pad = theme.spacing.lg;
    let icon_sz = 18.0;
    let slider_y = rect.y() + pad + icon_sz + theme.spacing.lg;
    Rect::from_xywh(
        rect.x() + pad,
        slider_y - 6.0,
        rect.width() - 2.0 * pad,
        24.0,
    )
}

/// Wartość suwaka w popupie głośności (ten sam tor, który rysuje `paint`).
pub fn volume_popup_level(rect: Rect, theme: &Theme, p: Point) -> u8 {
    let pad = theme.spacing.lg;
    let icon_sz = 18.0;
    let slider_y = rect.y() + pad + icon_sz + theme.spacing.lg;
    let track = Rect::from_xywh(
        rect.x() + pad,
        slider_y,
        (rect.width() - 2.0 * pad).max(1.0),
        12.0,
    );
    slider_axis_value(track, p)
}

pub fn quick_hit(rect: Rect, theme: &Theme, p: Point) -> Option<QuickHit> {
    quick_hit_for(rect, theme, QuickSections::ALL, p)
}

pub fn quick_hit_for(
    rect: Rect,
    theme: &Theme,
    sections: QuickSections,
    p: Point,
) -> Option<QuickHit> {
    let l = quick_layout_for(rect, theme, sections);
    if l.header_buttons[0].contains(p) {
        return Some(QuickHit::Theme);
    }
    if l.header_buttons[1].contains(p) {
        return Some(QuickHit::Settings);
    }
    let tile_hits = [
        QuickHit::Wifi,
        QuickHit::Bluetooth,
        QuickHit::Airplane,
        QuickHit::Dnd,
        QuickHit::NightLight,
        QuickHit::PowerSaver,
    ];
    for (r, hit) in l.tiles.iter().zip(tile_hits) {
        if r.contains(p) {
            return Some(hit);
        }
    }
    if l.mute.contains(p) {
        return Some(QuickHit::Mute);
    }
    if let Some(v) = slider_value(l.volume, p) {
        return Some(QuickHit::Volume(v));
    }
    if sections.has_brightness {
        if let Some(v) = slider_value(l.brightness, p) {
            return Some(QuickHit::Brightness(v));
        }
    }
    if l.output.contains(p) {
        return Some(QuickHit::Output);
    }
    if sections.has_media {
        if l.media_buttons[0].contains(p) {
            return Some(QuickHit::MediaPrevious);
        }
        if l.media_buttons[1].contains(p) {
            return Some(QuickHit::MediaPlayPause);
        }
        if l.media_buttons[2].contains(p) {
            return Some(QuickHit::MediaNext);
        }
    }
    if l.session[0].contains(p) {
        return Some(QuickHit::Lock);
    }
    if l.session[1].contains(p) {
        return Some(QuickHit::Logout);
    }
    if l.session[2].contains(p) {
        return Some(QuickHit::Reboot);
    }
    if l.session[3].contains(p) {
        return Some(QuickHit::PowerOff);
    }
    None
}

fn paint_thin_slider(ctx: &mut PaintCtx, track: Rect, pct: u8, enabled: bool, hovered: bool) {
    let t = ctx.theme;
    let radius = track.height() / 2.0;
    ctx.scene.fill_rounded_rect(
        track,
        radius,
        if hovered {
            libluna_widgets::hover_fill(t)
        } else if glass::enabled(t) {
            frosted_bg(t, t.colors.view_bg)
        } else {
            t.colors.view_bg
        },
    );
    let fill_w = (track.width() * (pct as f64 * 0.01)).clamp(0.0, track.width());
    if fill_w > 0.0 {
        let fill = Rect::from_xywh(track.x(), track.y(), fill_w, track.height());
        let col = if enabled {
            t.colors.accent
        } else {
            t.colors.dim_text
        };
        ctx.scene.fill_rounded_rect(fill, radius, col);
    }
    if !enabled {
        return;
    }
    let r = 7.0;
    let lo = track.x() + r;
    let hi = (track.right() - r).max(lo);
    let thumb_x = (track.x() + fill_w).clamp(lo, hi);
    let thumb = Rect::from_xywh(thumb_x - r, track.center().y - r, 2.0 * r, 2.0 * r);
    ctx.scene.fill_rounded_rect(thumb, r, Color::WHITE);
    ctx.scene
        .stroke_rounded_rect(thumb, r, 1.0, t.colors.border);
}

/// Największy rozmiar czcionki (od `start` w dół), przy którym tekst mieści się w `max_w`.
fn fitted_size(
    text: &str,
    max_w: f64,
    start: f64,
    min: f64,
    weight: u16,
    engine: &dyn TextLayout,
) -> f64 {
    let mut size = start;
    while size > min && engine.measure(text, size, weight).width > max_w {
        size -= 0.5;
    }
    size
}

/// Prosty wektor samolotu rysowany w kafelku „Airplane” (brak osobnej ikony w zestawie).
fn paint_quick_plane(ctx: &mut PaintCtx, rect: Rect, color: Color) {
    let px = |x: f64| rect.x() + rect.width() * x / 24.0;
    let py = |y: f64| rect.y() + rect.height() * y / 24.0;
    let p = |x: f64, y: f64| Point::new(px(x), py(y));
    ctx.scene.fill_polygon(
        &[
            p(12.0, 2.5),
            p(13.6, 8.0),
            p(21.5, 12.0),
            p(21.5, 13.5),
            p(13.6, 11.5),
            p(13.0, 18.0),
            p(16.0, 20.2),
            p(16.0, 21.5),
            p(12.0, 20.3),
            p(8.0, 21.5),
            p(8.0, 20.2),
            p(11.0, 18.0),
            p(10.4, 11.5),
            p(2.5, 13.5),
            p(2.5, 12.0),
            p(10.4, 8.0),
        ],
        color,
    );
}

/// Ikona słuchawek w wierszu wyjścia audio (brak w zestawie wektorowym).
fn paint_quick_headphones(ctx: &mut PaintCtx, rect: Rect, color: Color) {
    let p = |x: f64, y: f64| {
        Point::new(
            rect.x() + rect.width() * x / 24.0,
            rect.y() + rect.height() * y / 24.0,
        )
    };
    let w = (rect.width() * 0.08).max(1.4);
    let arc: Vec<Point> = (0..=20)
        .map(|i| {
            let angle = std::f64::consts::PI + i as f64 * std::f64::consts::PI / 20.0;
            p(12.0 + 7.5 * angle.cos(), 13.0 + 8.0 * angle.sin())
        })
        .collect();
    ctx.scene.stroke_polyline(&arc, w, color);
    let left = Rect::from_xywh(
        rect.x() + rect.width() * 4.0 / 24.0,
        rect.y() + rect.height() * 12.0 / 24.0,
        rect.width() * 4.5 / 24.0,
        rect.height() * 8.0 / 24.0,
    );
    let right = Rect::from_xywh(
        rect.x() + rect.width() * 15.5 / 24.0,
        rect.y() + rect.height() * 12.0 / 24.0,
        rect.width() * 4.5 / 24.0,
        rect.height() * 8.0 / 24.0,
    );
    ctx.scene.fill_rounded_rect(left, w, color);
    ctx.scene.fill_rounded_rect(right, w, color);
}

/// Serduszko „polub utwór” w karcie odtwarzacza.
fn paint_quick_heart(ctx: &mut PaintCtx, rect: Rect, color: Color) {
    let p = |x: f64, y: f64| {
        Point::new(
            rect.x() + rect.width() * x / 16.0,
            rect.y() + rect.height() * y / 16.0,
        )
    };
    let outline = [
        p(8.0, 13.6),
        p(2.6, 8.4),
        p(2.2, 5.6),
        p(3.8, 3.4),
        p(6.2, 3.2),
        p(8.0, 5.2),
        p(9.8, 3.2),
        p(12.2, 3.4),
        p(13.8, 5.6),
        p(13.4, 8.4),
        p(8.0, 13.6),
    ];
    ctx.scene
        .stroke_polyline(&outline, (rect.width() * 0.09).max(1.3), color);
}

/// Jeden kafelek Quick Panelu: ikona u góry, tytuł i podtytuł pod nią.
fn paint_quick_tile(
    ctx: &mut PaintCtx,
    rect: Rect,
    icon: Option<IconName>,
    title: &str,
    subtitle: &str,
    active: bool,
    hovered: bool,
) {
    let t = ctx.theme;
    let fg = if active {
        t.colors.accent_fg
    } else {
        t.colors.text
    };
    let sub_fg = if active {
        t.colors.accent_fg.scale_alpha(0.82)
    } else {
        t.colors.dim_text
    };
    if active {
        ctx.scene
            .fill_rounded_rect(rect, t.radius.medium, t.colors.accent);
        if hovered {
            ctx.scene
                .fill_rounded_rect(rect, t.radius.medium, Color::WHITE.with_alpha(0.08));
        }
    } else {
        paint_inner_surface(ctx, rect, t.radius.medium);
        if hovered {
            ctx.scene
                .fill_rounded_rect(rect, t.radius.medium, libluna_widgets::hover_fill(t));
            ctx.scene.stroke_rounded_rect(
                rect,
                t.radius.medium,
                1.5,
                t.colors.accent.scale_alpha(0.55),
            );
        }
    }
    if glass::enabled(t) {
        paint_panel_edge(ctx, rect, t.radius.medium);
    }

    let icon_side = 18.0;
    let icon_rect = Rect::from_xywh(rect.x() + 12.0, rect.y() + 12.0, icon_side, icon_side);
    match icon {
        Some(icon) => panel_icon(ctx, icon, icon_rect, fg),
        None => paint_quick_plane(ctx, icon_rect, fg),
    }

    let inner = Rect::from_xywh(
        rect.x() + 12.0,
        rect.y(),
        (rect.width() - 24.0).max(0.0),
        rect.height(),
    );
    ctx.scene.push_clip(inner);
    let title_sz = t.typography.body.size - 1.0;
    let sub_sz = t.typography.caption.size - 1.0;
    let title_size = fitted_size(
        title,
        inner.width(),
        title_sz,
        10.0,
        weight::MEDIUM,
        ctx.text,
    );
    let title = ellipsize(title, inner.width(), title_size, weight::MEDIUM, ctx.text);
    ctx.label_left(
        inner.x(),
        rect.y() + 42.0,
        &title,
        title_size,
        weight::MEDIUM,
        fg,
    );
    let sub_size = fitted_size(
        subtitle,
        inner.width(),
        sub_sz,
        9.0,
        weight::NORMAL,
        ctx.text,
    );
    let subtitle = ellipsize(subtitle, inner.width(), sub_size, weight::NORMAL, ctx.text);
    ctx.label_left(
        inner.x(),
        rect.y() + 60.0,
        &subtitle,
        sub_size,
        weight::NORMAL,
        sub_fg,
    );
    ctx.scene.pop_clip();
}

/// Odtwarzacz pokazywany w Quick Panelu.
#[derive(Debug, Clone, Copy)]
pub struct QuickMedia<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub playing: bool,
    /// Bieżąca pozycja utworu w sekundach.
    pub position_secs: u64,
    /// Długość utworu w sekundach (0 = nieznana).
    pub duration_secs: u64,
}

/// Dane do narysowania Quick Panelu.
pub struct QuickData<'a> {
    pub user: &'a str,
    /// Zdjęcie profilowe (jeśli ustawione) — zamiast inicjału.
    pub avatar: Option<&'a Arc<ImageData>>,
    pub preference: ThemePreference,
    /// Czy rozwiązany motyw jest ciemny (dla wyróżnienia kafelka „Motyw”).
    pub dark: bool,
    pub wifi_on: bool,
    pub ssid: Option<&'a str>,
    /// `None` = brak adaptera Bluetooth.
    pub bluetooth: Option<(bool, usize)>,
    pub airplane: bool,
    pub dnd: bool,
    /// Siła night lightu (0 = wyłączony).
    pub night_light: u8,
    /// Czy kompozytor ma sprzętową tablicę gamma.
    pub gamma_available: bool,
    pub power_saver: bool,
    /// Czy oszczędzanie działa przez limit kompozytora (brak `power-profiles-daemon`).
    pub power_fallback: bool,
    pub volume: u8,
    pub muted: bool,
    /// `None` = brak podświetlenia (np. komputer stacjonarny).
    pub brightness: Option<u8>,
    pub sink: Option<&'a str>,
    pub battery: Option<BatteryStatus>,
    pub media: Option<QuickMedia<'a>>,
}

/// Rysuje Quick Panel: profil, kafelki szybkich akcji, dźwięk/jasność, media i sesję.
pub fn paint_quick_panel(
    ctx: &mut PaintCtx,
    rect: Rect,
    data: &QuickData,
    hover: &Hover,
    i18n: &LunaI18n,
) {
    let t = ctx.theme;
    let sections = QuickSections {
        has_brightness: data.brightness.is_some(),
        has_media: data.media.is_some(),
    };
    let l = quick_layout_for(rect, t, sections);
    let hit = hover
        .position()
        .and_then(|p| quick_hit_for(rect, t, sections, p));
    Surface::card().paint(ctx, rect);
    if glass::enabled(t) {
        ctx.scene.push_clip_rounded(rect, t.radius.large);
        paint_soft_glow(
            ctx,
            Point::new(rect.right() - 36.0, rect.y() + 32.0),
            170.0,
            t.colors.accent,
            0.014,
        );
        paint_soft_glow(
            ctx,
            Point::new(rect.x() + 24.0, rect.bottom() - 20.0),
            150.0,
            t.colors.accent,
            0.010,
        );
        ctx.scene.pop_clip();
        paint_panel_edge(ctx, rect, t.radius.large);
    }

    // ── Nagłówek: awatar, użytkownik, bateria, przyciski ──
    if glass::enabled(t) {
        paint_soft_glow(ctx, l.avatar.center(), 34.0, t.colors.accent, 0.10);
    }
    if let Some(image) = data.avatar {
        paint_avatar_image(ctx, l.avatar, image);
    } else {
        ctx.scene
            .fill_rounded_rect(l.avatar, l.avatar.width() / 2.0, t.colors.accent);
        let initial = data
            .user
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "U".to_owned());
        ctx.label_center(
            l.avatar.center().x,
            l.avatar.center().y,
            &initial,
            t.typography.heading.size,
            weight::BOLD,
            t.colors.accent_fg,
        );
    }

    let text_x = l.avatar.right() + 12.0;
    let text_w = (l.header_buttons[0].x() - 8.0 - text_x).max(0.0);
    let name = ellipsize(
        data.user,
        text_w,
        t.typography.heading.size,
        weight::BOLD,
        ctx.text,
    );
    ctx.label_left(
        text_x,
        l.header.y() + 20.0,
        &name,
        t.typography.heading.size,
        weight::BOLD,
        t.colors.text,
    );

    let subtitle = match data.battery {
        None => i18n.tr("AC power").to_owned(),
        Some(b) if b.charging => match b.minutes_to_full {
            Some(m) if m > 0 => i18n.tr_args(
                "Battery {n}% · charging · {m} min to full",
                &[("n", &b.percent.to_string()), ("m", &m.to_string())],
            ),
            _ => i18n.tr_args("Battery {n}% · charging", &[("n", &b.percent.to_string())]),
        },
        Some(b) => match b.minutes {
            Some(m) if m > 0 => i18n.tr_args(
                "Battery {n}% · {h} h {min} min",
                &[
                    ("n", &b.percent.to_string()),
                    ("h", &(m / 60).to_string()),
                    ("min", &(m % 60).to_string()),
                ],
            ),
            _ => i18n.tr_args("Battery {n}%", &[("n", &b.percent.to_string())]),
        },
    };
    let subtitle = ellipsize(
        &subtitle,
        text_w,
        t.typography.caption.size,
        weight::NORMAL,
        ctx.text,
    );
    ctx.label_left(
        text_x,
        l.header.y() + 38.0,
        &subtitle,
        t.typography.caption.size,
        weight::NORMAL,
        t.colors.dim_text,
    );

    {
        for (i, (r, icon)) in l
            .header_buttons
            .iter()
            .zip([
                match data.preference {
                    ThemePreference::Light => IconName::Brightness,
                    ThemePreference::Dark => IconName::Moon,
                    ThemePreference::System => IconName::Auto,
                },
                IconName::Settings,
            ])
            .enumerate()
        {
            let target = if i == 0 {
                QuickHit::Theme
            } else {
                QuickHit::Settings
            };
            if hit == Some(target) {
                ctx.scene
                    .fill_rounded_rect(*r, t.radius.medium, libluna_widgets::hover_fill(t));
            } else {
                paint_inner_surface(ctx, *r, t.radius.medium);
            }
            let sz = 20.0;
            // Ciemny motyw zaznaczamy akcentem — od razu widać stan przełącznika.
            let fg = if i == 0 && data.dark {
                t.colors.accent
            } else {
                t.colors.text
            };
            panel_icon(
                ctx,
                icon,
                Rect::from_xywh(r.center().x - sz / 2.0, r.center().y - sz / 2.0, sz, sz),
                fg,
            );
        }
    }

    // ── Kafelki ──
    let bt_subtitle = match data.bluetooth {
        None => i18n.tr("No adapter").to_owned(),
        Some((false, _)) => i18n.tr("Off").to_owned(),
        Some((true, 0)) => i18n.tr("On").to_owned(),
        Some((true, 1)) => i18n.tr_args("{n} device", &[("n", "1")]),
        Some((true, n @ 2..=4)) => i18n.tr_args("{n} devices", &[("n", &n.to_string())]),
        Some((true, n)) => i18n.tr_args("{n} devices", &[("n", &n.to_string())]),
    };
    let bt_active = matches!(data.bluetooth, Some((true, _)));
    let night_on = data.gamma_available && data.night_light > 0;
    let night_subtitle = if !data.gamma_available {
        i18n.tr("Unavailable").to_owned()
    } else if night_on {
        i18n.tr_args("On · {n}%", &[("n", &data.night_light.to_string())])
    } else {
        i18n.tr("Off").to_owned()
    };
    let power_subtitle = if data.power_saver {
        if data.power_fallback {
            i18n.tr("On · 30 FPS").to_owned()
        } else {
            i18n.tr("On").to_owned()
        }
    } else {
        i18n.tr("Off").to_owned()
    };
    let on = i18n.tr("On").to_owned();
    let off = i18n.tr("Off").to_owned();
    let tiles: [(Option<IconName>, String, String, bool); 6] = [
        (
            Some(IconName::Wifi),
            "Wi-Fi".to_owned(),
            if data.wifi_on {
                data.ssid.unwrap_or(&on).to_owned()
            } else {
                off.clone()
            },
            data.wifi_on,
        ),
        (
            Some(IconName::Bluetooth),
            "Bluetooth".to_owned(),
            bt_subtitle,
            bt_active,
        ),
        (
            None,
            i18n.tr("Airplane").to_owned(),
            if data.airplane {
                on.clone()
            } else {
                off.clone()
            },
            data.airplane,
        ),
        (
            Some(IconName::Bell),
            i18n.tr("Do not disturb").to_owned(),
            if data.dnd { on.clone() } else { off.clone() },
            data.dnd,
        ),
        (
            Some(IconName::Moon),
            i18n.tr("Night light").to_owned(),
            night_subtitle,
            night_on,
        ),
        (
            Some(IconName::Battery),
            i18n.tr("Power saver").to_owned(),
            power_subtitle,
            data.power_saver,
        ),
    ];
    let tile_hits = [
        QuickHit::Wifi,
        QuickHit::Bluetooth,
        QuickHit::Airplane,
        QuickHit::Dnd,
        QuickHit::NightLight,
        QuickHit::PowerSaver,
    ];
    for ((r, (icon, title, subtitle, active)), target) in
        l.tiles.iter().zip(tiles.iter()).zip(tile_hits)
    {
        paint_quick_tile(
            ctx,
            *r,
            *icon,
            title,
            subtitle,
            *active,
            hit == Some(target),
        );
    }

    // ── Pod-karta suwaków (jasność tylko gdy dostępna + głośność) ──
    paint_inner_surface(ctx, l.sliders_card, t.radius.medium);
    if let Some(brightness) = data.brightness {
        panel_icon(ctx, IconName::Brightness, l.brightness_icon, t.colors.text);
        ctx.label_right(
            l.brightness.right() + 44.0,
            l.brightness.center().y,
            &format!("{brightness}%"),
            t.typography.caption.size,
            weight::MEDIUM,
            t.colors.text,
        );
        paint_thin_slider(
            ctx,
            l.brightness,
            brightness,
            true,
            matches!(hit, Some(QuickHit::Brightness(_))),
        );
        let sep_y = l.sliders_card.y() + l.sliders_card.height() / 2.0;
        ctx.scene.fill_rect(
            Rect::from_xywh(
                l.sliders_card.x() + 12.0,
                sep_y,
                (l.sliders_card.width() - 24.0).max(0.0),
                1.0,
            ),
            t.colors.border.scale_alpha(0.45),
        );
    }

    let volume_fg = if data.muted {
        t.colors.dim_text
    } else {
        t.colors.text
    };
    if hit == Some(QuickHit::Mute) {
        ctx.scene
            .fill_rounded_rect(l.mute, t.radius.small, libluna_widgets::hover_fill(t));
    }
    panel_icon(
        ctx,
        IconName::Volume,
        Rect::from_xywh(l.mute.center().x - 9.0, l.mute.center().y - 9.0, 18.0, 18.0),
        volume_fg,
    );
    ctx.label_right(
        l.volume.right() + 44.0,
        l.volume.center().y,
        &format!("{}%", data.volume),
        t.typography.caption.size,
        weight::MEDIUM,
        volume_fg,
    );
    paint_thin_slider(
        ctx,
        l.volume,
        data.volume,
        !data.muted,
        matches!(hit, Some(QuickHit::Volume(_))),
    );

    // ── Wiersz wyjścia audio ──
    paint_inner_surface(ctx, l.output, t.radius.medium);
    if hit == Some(QuickHit::Output) {
        ctx.scene
            .fill_rounded_rect(l.output, t.radius.medium, libluna_widgets::hover_fill(t));
    }
    let hp_icon = Rect::from_xywh(l.output.x() + 12.0, l.output.center().y - 9.0, 18.0, 18.0);
    paint_quick_headphones(ctx, hp_icon, t.colors.text);
    let sink = match data.sink {
        Some(s) => i18n.tr_args("Output: {name}", &[("name", s)]),
        None => i18n.tr("Output: default").to_owned(),
    };
    let sink_x = hp_icon.right() + 10.0;
    let sink_w = (l.output.right() - 12.0 - 18.0 - sink_x).max(0.0);
    let sink = ellipsize(
        &sink,
        sink_w,
        t.typography.body.size - 1.0,
        weight::NORMAL,
        ctx.text,
    );
    ctx.label_left(
        sink_x,
        l.output.center().y,
        &sink,
        t.typography.body.size - 1.0,
        weight::NORMAL,
        t.colors.text,
    );
    panel_icon(
        ctx,
        IconName::ChevronRight,
        Rect::from_xywh(
            l.output.right() - 12.0 - 16.0,
            l.output.center().y - 8.0,
            16.0,
            16.0,
        ),
        t.colors.dim_text,
    );

    // ── Odtwarzacz (tylko gdy aktywny MPRIS — brak pustego bloku 150 px) ──
    if let Some(m) = data.media {
        paint_inner_surface(ctx, l.media, t.radius.medium);
        ctx.scene.fill_rounded_rect(
            l.media_art,
            t.radius.small,
            t.colors.accent.scale_alpha(0.18),
        );
        panel_icon(
            ctx,
            IconName::Music,
            Rect::from_xywh(
                l.media_art.center().x - 14.0,
                l.media_art.center().y - 14.0,
                28.0,
                28.0,
            ),
            t.colors.accent,
        );
        let media_text_x = l.media_art.right() + 14.0;
        let media_text_w = (l.media.right() - 12.0 - 26.0 - media_text_x).max(0.0);
        let title = ellipsize(
            m.title,
            media_text_w,
            t.typography.body.size,
            weight::MEDIUM,
            ctx.text,
        );
        let artist = ellipsize(
            m.artist,
            media_text_w,
            t.typography.caption.size,
            weight::NORMAL,
            ctx.text,
        );
        ctx.label_left(
            media_text_x,
            l.media.y() + 26.0,
            &title,
            t.typography.body.size,
            weight::MEDIUM,
            t.colors.text,
        );
        ctx.label_left(
            media_text_x,
            l.media.y() + 45.0,
            &artist,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
        );
        paint_quick_heart(
            ctx,
            Rect::from_xywh(
                l.media.right() - 12.0 - 16.0,
                l.media.y() + 14.0,
                16.0,
                16.0,
            ),
            t.colors.text,
        );

        let (position_secs, duration_secs) = (m.position_secs, m.duration_secs);
        let progress_pct = if duration_secs > 0 {
            ((position_secs as f64 / duration_secs as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
        } else {
            0
        };
        paint_thin_slider(ctx, l.media_progress, progress_pct, duration_secs > 0, false);
        let time = format!(
            "{} / {}",
            format_media_time(position_secs),
            format_media_time(duration_secs)
        );
        ctx.label_right(
            l.media.right() - 12.0,
            l.media_progress.center().y,
            &time,
            t.typography.caption.size - 1.0,
            weight::NORMAL,
            t.colors.dim_text,
        );

        for (i, (r, icon)) in [
            (l.media_buttons[0], IconName::ChevronLeft),
            (l.media_buttons[2], IconName::ChevronRight),
        ]
        .into_iter()
        .enumerate()
        {
            let hovered = hit
                == Some(if i == 0 {
                    QuickHit::MediaPrevious
                } else {
                    QuickHit::MediaNext
                });
            if hovered {
                ctx.scene
                    .fill_rounded_rect(r, r.height() / 2.0, libluna_widgets::hover_fill(t));
            }
            panel_icon(
                ctx,
                icon,
                Rect::from_xywh(r.center().x - 10.0, r.center().y - 10.0, 20.0, 20.0),
                t.colors.text,
            );
        }
        let play = l.media_buttons[1];
        ctx.scene
            .fill_rounded_rect(play, play.width() / 2.0, t.colors.accent);
        if hit == Some(QuickHit::MediaPlayPause) {
            ctx.scene
                .fill_rounded_rect(play, play.width() / 2.0, libluna_widgets::hover_fill(t));
        }
        panel_icon(
            ctx,
            if m.playing {
                IconName::Pause
            } else {
                IconName::Play
            },
            Rect::from_xywh(play.center().x - 10.0, play.center().y - 10.0, 20.0, 20.0),
            t.colors.accent_fg,
        );
    }

    // ── Sesja ──
    let session_items = [
        (IconName::Lock, i18n.tr("Lock")),
        (IconName::User, i18n.tr("Log out")),
        (IconName::Refresh, i18n.tr("Reboot")),
        (IconName::Power, i18n.tr("Power off")),
    ];
    for (i, ((r, (icon, label)), target)) in l
        .session
        .iter()
        .zip(session_items.iter())
        .zip([
            QuickHit::Lock,
            QuickHit::Logout,
            QuickHit::Reboot,
            QuickHit::PowerOff,
        ])
        .enumerate()
    {
        let danger = i == 3;
        let hovered = hit == Some(target);
        paint_inner_surface(ctx, *r, t.radius.medium);
        if hovered {
            let hover_bg = if danger {
                t.colors.error.scale_alpha(0.18)
            } else {
                libluna_widgets::hover_fill(t)
            };
            ctx.scene.fill_rounded_rect(*r, t.radius.medium, hover_bg);
            if danger {
                ctx.scene.stroke_rounded_rect(
                    *r,
                    t.radius.medium,
                    1.0,
                    t.colors.error.scale_alpha(0.55),
                );
            }
        }
        let fg = if danger && hovered {
            t.colors.error
        } else {
            t.colors.text
        };
        let isz = 16.0;
        panel_icon(
            ctx,
            *icon,
            Rect::from_xywh(r.center().x - isz / 2.0, r.y() + 11.0, isz, isz),
            fg,
        );
        let size = t.typography.caption.size - 1.0;
        let label_w = (r.width() - 10.0).max(0.0);
        let label = ellipsize(label, label_w, size, weight::MEDIUM, ctx.text);
        ctx.label_center(r.center().x, r.y() + 38.0, &label, size, weight::MEDIUM, fg);
    }
}

/// Formatuje czas utworu jako `m:ss`.
fn format_media_time(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub fn quick_panel_rect_at(bar: Rect, position: PanelPosition, theme: &Theme) -> Rect {
    quick_panel_rect_for(bar, position, theme, QuickSections::ALL)
}

pub fn quick_panel_rect_for(
    bar: Rect,
    position: PanelPosition,
    theme: &Theme,
    sections: QuickSections,
) -> Rect {
    let h = quick_panel_height(theme, sections);
    if position.is_vertical() {
        let anchor = indicator_rect_v(bar, theme, IndicatorKind::User);
        place_popup(bar, position, anchor, QUICK_W, h, 6.0)
    } else {
        flip_for_bottom(quick_panel_rect_sized(bar, theme, sections), bar, position)
    }
}

#[cfg(test)]
mod dynamic_quick_tests {
    use super::*;

    #[test]
    fn quick_panel_collapses_unused_brightness_and_media_sections() {
        let theme = Theme::dark();
        let bar = Rect::from_xywh(0.0, 0.0, 1920.0, 40.0);

        let full = quick_panel_rect_for(bar, PanelPosition::Top, &theme, QuickSections::ALL);
        let no_media = quick_panel_rect_for(
            bar,
            PanelPosition::Top,
            &theme,
            QuickSections {
                has_brightness: true,
                has_media: false,
            },
        );
        let desktop_idle = quick_panel_rect_for(
            bar,
            PanelPosition::Top,
            &theme,
            QuickSections {
                has_brightness: false,
                has_media: false,
            },
        );
        assert!(no_media.height() < full.height() - 100.0);
        assert!(desktop_idle.height() < no_media.height() - 25.0);

        let lay = quick_layout_for(
            desktop_idle,
            &theme,
            QuickSections {
                has_brightness: false,
                has_media: false,
            },
        );
        assert_eq!(lay.brightness, Rect::ZERO);
        assert_eq!(lay.media, Rect::ZERO);
        assert!(lay.session[0].bottom() < desktop_idle.bottom());
        assert_eq!(
            quick_hit_for(
                desktop_idle,
                &theme,
                QuickSections {
                    has_brightness: false,
                    has_media: false,
                },
                lay.session[3].center(),
            ),
            Some(QuickHit::PowerOff)
        );
    }
}
