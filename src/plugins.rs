//! Host for Lua desktop plugins: loading, placement filtering and rendering
//! declarative widget cards on the desktop and next to shell popups.

use std::time::{Duration, Instant};

use libluna_core::style::weight;
use libluna_core::{Color, Rect, Size};
use libluna_plugins::Placement;
use libluna_plugins::{PluginManager, RenderedWidget, WidgetItem, WidgetView};
use libluna_widgets::{PaintCtx, Surface};

/// Minimal panel thickness; the desktop host keeps widgets clear of the bar.
const PANEL_CLEARANCE: f64 = 48.0;
const STACK_WIDTH: f64 = 300.0;
const STACK_PAD: f64 = 12.0;
const MAX_WIDGETS: usize = 4;

/// Owns the plugin manager and notices when plugins are installed/removed.
pub struct PluginHost {
    manager: PluginManager,
    stamp: Option<std::time::SystemTime>,
    last_check: Instant,
}

impl PluginHost {
    pub fn new() -> Self {
        let manager = PluginManager::system();
        let stamp = dir_stamp(manager.plugins_dir());
        Self {
            manager,
            stamp,
            last_check: Instant::now(),
        }
    }

    pub fn reload_if_changed(&mut self) {
        if self.last_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_check = Instant::now();
        let stamp = dir_stamp(self.manager.plugins_dir());
        if stamp != self.stamp {
            self.stamp = stamp;
            self.manager.refresh();
        }
    }

    pub fn render(&mut self, placement: Placement, locale: &str) -> Vec<RenderedWidget> {
        self.reload_if_changed();
        self.manager.render(placement, locale)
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

/// Height of one widget card (without y position).
pub fn widget_height(view: &WidgetView) -> f64 {
    let items = view.items.len().min(6) as f64;
    let mut height = 58.0;
    if !view.subtitle.is_empty() {
        height += 15.0;
    }
    if !view.body.is_empty() || view.error.is_some() {
        height += 36.0;
    }
    height += items * 20.0;
    if view.progress.is_some() {
        height += 12.0;
    }
    height.max(66.0)
}

/// Paint widgets in a vertical stack within `rect`; returns the used height.
pub fn paint_stack(ctx: &mut PaintCtx, rect: Rect, widgets: &[RenderedWidget]) -> f64 {
    let mut y = rect.y();
    let mut used = 0.0;
    for widget in widgets.iter().take(MAX_WIDGETS) {
        let height = widget_height(&widget.view);
        if y + height > rect.bottom() + 0.5 {
            break;
        }
        let card = Rect::from_xywh(rect.x(), y, rect.width(), height);
        paint_widget(ctx, card, widget);
        y += height + 8.0;
        used = y - rect.y();
    }
    used
}

/// Paint widgets attached to a popup (`popup-calendar`, `popup-settings`).
///
/// Cards appear to the right of the popup when there is room, otherwise to the
/// left; if neither side fits, they are hidden rather than covering the popup.
pub fn paint_popup_stack(
    ctx: &mut PaintCtx,
    popup: Rect,
    bounds: Size,
    widgets: &[RenderedWidget],
) {
    if widgets.is_empty() {
        return;
    }
    let right_x = popup.right() + 10.0;
    let left_x = popup.x() - STACK_WIDTH - 10.0;
    let x = if right_x + STACK_WIDTH <= bounds.width - 8.0 {
        right_x
    } else if left_x >= 8.0 {
        left_x
    } else {
        return;
    };
    let available_h = (bounds.height - popup.y() - 8.0).max(0.0);
    let rect = Rect::from_xywh(x, popup.y(), STACK_WIDTH, available_h);
    paint_stack(ctx, rect, widgets);
}

/// Paint desktop widgets on the right edge of the screen.
pub fn paint_desktop_stack(
    ctx: &mut PaintCtx,
    bounds: Size,
    widgets: &[RenderedWidget],
    panel_on_bottom: bool,
) {
    if widgets.is_empty() {
        return;
    }
    let top = if panel_on_bottom {
        STACK_PAD
    } else {
        PANEL_CLEARANCE
    };
    let bottom = if panel_on_bottom {
        bounds.height - PANEL_CLEARANCE
    } else {
        bounds.height - STACK_PAD
    };
    let rect = Rect::from_xywh(
        (bounds.width - STACK_WIDTH - STACK_PAD).max(0.0),
        top,
        STACK_WIDTH,
        (bottom - top).max(0.0),
    );
    paint_stack(ctx, rect, widgets);
}

fn paint_widget(ctx: &mut PaintCtx, rect: Rect, widget: &RenderedWidget) {
    let t = ctx.theme;
    Surface::card().paint(ctx, rect);
    let pad = 12.0;
    let accent = widget
        .view
        .accent
        .as_deref()
        .and_then(parse_hex)
        .unwrap_or(t.colors.accent);
    let strip = Rect::from_xywh(
        rect.x() + 4.0,
        rect.y() + 10.0,
        3.0,
        (rect.height() - 20.0).max(0.0),
    );
    ctx.scene.fill_rounded_rect(strip, 1.5, accent);

    let x = rect.x() + pad + 6.0;
    let width = (rect.right() - pad - x).max(0.0);
    let mut y = rect.y() + 18.0;
    let title = if widget.view.title.trim().is_empty() {
        widget.name.as_str()
    } else {
        widget.view.title.as_str()
    };
    ctx.label_left_fit(
        x,
        y,
        title,
        t.typography.body.size,
        weight::BOLD,
        t.colors.text,
        width,
    );
    y += 15.0;
    if !widget.view.subtitle.is_empty() {
        ctx.label_left_fit(
            x,
            y,
            &widget.view.subtitle,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
            width,
        );
        y += 15.0;
    }
    if let Some(error) = &widget.view.error {
        y += 7.0;
        ctx.label_left_fit(
            x,
            y,
            error,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.error,
            width,
        );
    } else if !widget.view.body.is_empty() {
        y += 7.0;
        ctx.label_left_fit(
            x,
            y,
            &widget.view.body,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.text,
            width,
        );
    }
    for item in widget.view.items.iter().take(6) {
        paint_item(ctx, x, y + 14.0, width, item);
        y += 20.0;
    }
    if let Some(progress) = widget.view.progress {
        let track = Rect::from_xywh(x, rect.bottom() - 10.0, width, 4.0);
        ctx.scene.fill_rounded_rect(track, 2.0, t.colors.shade);
        let fill_w = (width * f64::from(progress.clamp(0.0, 1.0))).max(0.0);
        if fill_w > 0.0 {
            let fill = Rect::from_xywh(track.x(), track.y(), fill_w, track.height());
            ctx.scene.fill_rounded_rect(fill, 2.0, accent);
        }
    }
}

fn paint_item(ctx: &mut PaintCtx, x: f64, y: f64, width: f64, item: &WidgetItem) {
    let t = ctx.theme;
    if !item.label.is_empty() {
        let label_w = (width * 0.5).max(0.0);
        ctx.label_left_fit(
            x,
            y,
            &item.label,
            t.typography.caption.size,
            weight::NORMAL,
            t.colors.dim_text,
            label_w,
        );
    }
    if !item.value.is_empty() {
        let color = item
            .accent
            .as_deref()
            .and_then(parse_hex)
            .unwrap_or(t.colors.text);
        ctx.label_right_fit(
            x + width,
            y,
            &item.value,
            t.typography.caption.size,
            weight::MEDIUM,
            color,
            width * 0.55,
        );
    }
}

fn parse_hex(value: &str) -> Option<Color> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::from_rgba8(r, g, b, 255))
}

/// Re-exported for hosts that only need the placement enum.
pub use libluna_plugins::Placement as PluginPlacement;

