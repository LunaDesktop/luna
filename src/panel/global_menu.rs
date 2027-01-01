//! Top-bar Global Menu layout, hit-testing, and frosted dropdown painting.
//!
//! Draws the active application's name (medium/bold) followed by its top-level
//! menu items (`File`, `Edit`, `View`, …) cleanly between the Luna menu button
//! and the center clock, plus the open dropdown menu below the active button.

use libluna_core::style::weight;
use libluna_core::{GlobalMenu, GlobalMenuItem, IconTheme, Insets, Point, Rect, Theme};
use libluna_render::TextLayout;
use libluna_widgets::{
    hover_fill, paint_icon_themed, paint_panel_edge, paint_panel_shadow, Hover, IconName, PaintCtx,
};

use super::{burger_rect, clock_rect, ellipsize, frosted_bg, glass, PanelState};

/// Hit target on the top Global Menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalMenuBarHit {
    /// Active application name button (opens Window/App fallback menu).
    AppName,
    /// Top-level application menu at `index` in [`GlobalMenu::menus`].
    Menu(usize),
}

/// Computed rectangles for the Global Menu items inside the horizontal top bar.
#[derive(Debug, Clone, Default)]
pub struct GlobalMenuBarLayout {
    pub app_rect: Rect,
    pub items: Vec<(Rect, usize)>,
}

const MENU_PAD_X: f64 = 9.0;
const MENU_ITEM_GAP: f64 = 2.0;
const DROPDOWN_ROW_H: f64 = 32.0;
const DROPDOWN_SECTION_H: f64 = 24.0;
const DROPDOWN_SEP_H: f64 = 9.0;
const DROPDOWN_PAD_V: f64 = 6.0;
const DROPDOWN_PAD_H: f64 = 12.0;
const DROPDOWN_MIN_W: f64 = 196.0;
const DROPDOWN_MAX_W: f64 = 320.0;

/// Computes the top-bar Global Menu rectangles, stopping cleanly before the clock.
pub fn global_menu_bar_layout(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    panel: &PanelState,
    menu: &GlobalMenu,
) -> GlobalMenuBarLayout {
    let burger = burger_rect(bar, theme);
    let clock = clock_rect(bar, theme, text, panel);
    let limit = (clock.x() - theme.spacing.md).max(burger.right());
    let mut x = burger.right() + theme.spacing.md + 1.0 + theme.spacing.sm;
    let body = theme.typography.body.size;
    let h = (bar.height() - 10.0).clamp(24.0, 30.0);
    let y = bar.center().y - h / 2.0;

    let app_label = if menu.app_name.trim().is_empty() {
        "Luna"
    } else {
        menu.app_name.trim()
    };
    let app_w = (text.measure(app_label, body, weight::BOLD).width + 2.0 * MENU_PAD_X)
        .min((limit - x).max(0.0));
    let app_rect = if app_w >= 28.0 {
        Rect::from_xywh(x, y, app_w, h)
    } else {
        Rect::ZERO
    };
    if app_rect.width() > 0.0 {
        x = app_rect.right() + MENU_ITEM_GAP + 2.0;
    }

    let mut items = Vec::with_capacity(menu.menus.len());
    for (idx, top) in menu.menus.iter().enumerate() {
        let w = text.measure(&top.label, body, weight::NORMAL).width + 2.0 * MENU_PAD_X;
        if x + w > limit {
            break;
        }
        items.push((Rect::from_xywh(x, y, w, h), idx));
        x += w + MENU_ITEM_GAP;
    }

    GlobalMenuBarLayout { app_rect, items }
}

/// Hit-tests the Global Menu top bar at `p`.
pub fn global_menu_bar_hit(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    panel: &PanelState,
    menu: &GlobalMenu,
    p: Point,
) -> Option<GlobalMenuBarHit> {
    if !bar.contains(p) {
        return None;
    }
    let lay = global_menu_bar_layout(bar, theme, text, panel, menu);
    if lay.app_rect.width() > 0.0 && lay.app_rect.contains(p) {
        return Some(GlobalMenuBarHit::AppName);
    }
    lay.items
        .iter()
        .find(|(rect, _)| rect.contains(p))
        .map(|(_, idx)| GlobalMenuBarHit::Menu(*idx))
}

/// Returns the anchor rectangle for an open top-bar menu target.
pub fn global_menu_anchor_rect(
    bar: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
    panel: &PanelState,
    menu: &GlobalMenu,
    target: GlobalMenuBarHit,
) -> Option<Rect> {
    let lay = global_menu_bar_layout(bar, theme, text, panel, menu);
    match target {
        GlobalMenuBarHit::AppName => (lay.app_rect.width() > 0.0).then_some(lay.app_rect),
        GlobalMenuBarHit::Menu(idx) => lay
            .items
            .iter()
            .find(|(_, candidate)| *candidate == idx)
            .map(|(rect, _)| *rect),
    }
}

/// Paints the Global Menu items inside the horizontal top bar.
pub fn paint_global_menu_bar(
    ctx: &mut PaintCtx,
    bar: Rect,
    panel: &PanelState,
    menu: &GlobalMenu,
    open: Option<GlobalMenuBarHit>,
    hover: &Hover,
) {
    let t = ctx.theme;
    let body = t.typography.body.size;
    let lay = global_menu_bar_layout(bar, t, ctx.text, panel, menu);

    if lay.app_rect.width() > 0.0 {
        let is_open = open == Some(GlobalMenuBarHit::AppName);
        let is_hov = hover.is_hovered(lay.app_rect);
        if is_open {
            ctx.scene.fill_rounded_rect(
                lay.app_rect,
                t.radius.small,
                t.colors.accent.scale_alpha(0.18),
            );
        } else if is_hov {
            ctx.scene
                .fill_rounded_rect(lay.app_rect, t.radius.small, hover_fill(t));
        }
        let app_label = if menu.app_name.trim().is_empty() {
            "Luna"
        } else {
            menu.app_name.trim()
        };
        let fitted = ellipsize(
            app_label,
            (lay.app_rect.width() - 2.0 * MENU_PAD_X).max(0.0),
            body,
            weight::BOLD,
            ctx.text,
        );
        ctx.label_left(
            lay.app_rect.x() + MENU_PAD_X,
            lay.app_rect.center().y,
            &fitted,
            body,
            weight::BOLD,
            if is_open { t.colors.accent } else { t.colors.text },
        );
    }

    for (rect, idx) in &lay.items {
        let Some(top) = menu.menus.get(*idx) else {
            continue;
        };
        let is_open = open == Some(GlobalMenuBarHit::Menu(*idx));
        let is_hov = hover.is_hovered(*rect);
        if is_open {
            ctx.scene.fill_rounded_rect(
                *rect,
                t.radius.small,
                t.colors.accent.scale_alpha(0.18),
            );
        } else if is_hov {
            ctx.scene
                .fill_rounded_rect(*rect, t.radius.small, hover_fill(t));
        }
        ctx.label_center(
            rect.center().x,
            rect.center().y,
            &top.label,
            body,
            if is_open { weight::MEDIUM } else { weight::NORMAL },
            if is_open { t.colors.accent } else { t.colors.text },
        );
    }
}

fn dropdown_item_height(item: &GlobalMenuItem) -> f64 {
    match item {
        GlobalMenuItem::Action { .. } => DROPDOWN_ROW_H,
        GlobalMenuItem::Section(_) => DROPDOWN_SECTION_H,
        GlobalMenuItem::Separator => DROPDOWN_SEP_H,
    }
}

/// Computes the dropdown popup rectangle positioned below `anchor`, clamped inside `bounds`.
pub fn global_menu_dropdown_rect(
    anchor: Rect,
    items: &[GlobalMenuItem],
    bounds: Rect,
    theme: &Theme,
    text: &dyn TextLayout,
) -> Rect {
    let body = theme.typography.body.size;
    let caption = theme.typography.caption.size;
    let has_checks = items
        .iter()
        .any(|it| matches!(it, GlobalMenuItem::Action { checked: Some(_), .. }));
    let check_lead = if has_checks { 20.0 } else { 0.0 };

    let mut w = DROPDOWN_MIN_W;
    for item in items {
        match item {
            GlobalMenuItem::Action {
                label, shortcut, ..
            } => {
                let lw = text.measure(label, body, weight::NORMAL).width;
                let sw = shortcut
                    .as_deref()
                    .map(|s| 24.0 + text.measure(s, caption, weight::NORMAL).width)
                    .unwrap_or(0.0);
                w = w.max(2.0 * DROPDOWN_PAD_H + check_lead + lw + sw);
            }
            GlobalMenuItem::Section(title) => {
                w = w.max(2.0 * DROPDOWN_PAD_H + text.measure(title, caption, weight::BOLD).width);
            }
            GlobalMenuItem::Separator => {}
        }
    }
    w = w.clamp(DROPDOWN_MIN_W, DROPDOWN_MAX_W);

    let content_h: f64 = items.iter().map(dropdown_item_height).sum();
    let h = (2.0 * DROPDOWN_PAD_V + content_h)
        .min((bounds.height() - anchor.bottom() - 16.0).max(60.0));

    let x = anchor
        .x()
        .clamp(bounds.x() + 8.0, (bounds.right() - w - 8.0).max(bounds.x() + 8.0));
    let y = anchor.bottom() + 6.0;
    Rect::from_xywh(x, y, w, h)
}

/// Hit-tests enabled action items inside a Global Menu dropdown.
pub fn global_menu_dropdown_hit(
    rect: Rect,
    items: &[GlobalMenuItem],
    p: Point,
) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    let mut y = rect.y() + DROPDOWN_PAD_V;
    for (idx, item) in items.iter().enumerate() {
        let h = dropdown_item_height(item);
        if p.y >= y && p.y < y + h {
            return match item {
                GlobalMenuItem::Action { enabled: true, .. } => Some(idx),
                _ => None,
            };
        }
        y += h;
    }
    None
}

/// Paints a frosted Global Menu dropdown popup.
pub fn paint_global_menu_dropdown(
    ctx: &mut PaintCtx,
    rect: Rect,
    items: &[GlobalMenuItem],
    hovered: Option<usize>,
) {
    let t = ctx.theme;
    let body = t.typography.body.size;
    let caption = t.typography.caption.size;
    let radius = t.radius.medium;

    if glass::enabled(t) {
        paint_panel_shadow(ctx, rect, radius);
    } else {
        ctx.scene.fill_rounded_rect(
            Rect::from_xywh(rect.x(), rect.y() + 4.0, rect.width(), rect.height()),
            radius,
            libluna_core::Color::rgba(0.0, 0.0, 0.0, 0.22),
        );
    }
    ctx.scene
        .fill_rounded_rect(rect, radius, frosted_bg(t, t.colors.card_bg));
    ctx.scene
        .stroke_rounded_rect(rect, radius, 1.0, t.colors.border);
    if glass::enabled(t) {
        paint_panel_edge(ctx, rect, radius);
    }

    let has_checks = items
        .iter()
        .any(|it| matches!(it, GlobalMenuItem::Action { checked: Some(_), .. }));
    let check_lead = if has_checks { 20.0 } else { 0.0 };

    ctx.scene.push_clip(rect);
    let mut y = rect.y() + DROPDOWN_PAD_V;
    for (idx, item) in items.iter().enumerate() {
        let h = dropdown_item_height(item);
        let row = Rect::from_xywh(rect.x(), y, rect.width(), h);
        match item {
            GlobalMenuItem::Separator => {
                ctx.scene.fill_rect(
                    Rect::from_xywh(
                        rect.x() + DROPDOWN_PAD_H,
                        row.center().y,
                        (rect.width() - 2.0 * DROPDOWN_PAD_H).max(0.0),
                        1.0,
                    ),
                    t.colors.border.scale_alpha(0.75),
                );
            }
            GlobalMenuItem::Section(title) => {
                ctx.label_left(
                    rect.x() + DROPDOWN_PAD_H,
                    row.center().y,
                    title,
                    caption,
                    weight::MEDIUM,
                    t.colors.dim_text,
                );
            }
            GlobalMenuItem::Action {
                label,
                shortcut,
                enabled,
                checked,
                ..
            } => {
                if *enabled && hovered == Some(idx) {
                    let hl = row.deflate(Insets::new(1.0, 6.0, 1.0, 6.0));
                    ctx.scene
                        .fill_rounded_rect(hl, t.radius.small, hover_fill(t));
                }
                if *checked == Some(true) {
                    let check_r = Rect::from_xywh(
                        rect.x() + DROPDOWN_PAD_H,
                        row.center().y - 6.0,
                        12.0,
                        12.0,
                    );
                    paint_icon_themed(
                        ctx,
                        IconName::Check,
                        check_r,
                        if *enabled { t.colors.accent } else { t.colors.dim_text },
                        IconTheme::Monochrome,
                    );
                }
                let shortcut_w = shortcut
                    .as_deref()
                    .map(|s| ctx.measure(s, caption, weight::NORMAL) + 12.0)
                    .unwrap_or(0.0);
                let max_label = (rect.width() - 2.0 * DROPDOWN_PAD_H - check_lead - shortcut_w).max(0.0);
                let fitted = ellipsize(label, max_label, body, weight::NORMAL, ctx.text);
                ctx.label_left(
                    rect.x() + DROPDOWN_PAD_H + check_lead,
                    row.center().y,
                    &fitted,
                    body,
                    weight::NORMAL,
                    if *enabled { t.colors.text } else { t.colors.dim_text },
                );
                if let Some(sc) = shortcut {
                    ctx.label_right(
                        rect.right() - DROPDOWN_PAD_H,
                        row.center().y,
                        sc,
                        caption,
                        weight::NORMAL,
                        t.colors.dim_text,
                    );
                }
            }
        }
        y += h;
    }
    ctx.scene.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;
    use libluna_render::TextEngine;

    #[test]
    fn bar_layout_never_overlaps_clock_and_hits_menus() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let bar = Rect::from_xywh(0.0, 0.0, 1280.0, super::super::THICKNESS);
        let state = PanelState::sample();
        let menu = GlobalMenu::new("Pliki")
            .menu("Plik", vec![GlobalMenuItem::action("new", "Nowa karta")])
            .menu("Edycja", vec![GlobalMenuItem::action("copy", "Kopiuj")])
            .menu("Widok", vec![GlobalMenuItem::action("hidden", "Ukryte")]);

        let lay = global_menu_bar_layout(bar, &theme, &text, &state, &menu);
        let clock = clock_rect(bar, &theme, &text, &state);
        assert!(lay.app_rect.width() > 0.0);
        assert_eq!(lay.items.len(), 3);
        assert!(lay.items.last().unwrap().0.right() <= clock.x());

        assert_eq!(
            global_menu_bar_hit(bar, &theme, &text, &state, &menu, lay.app_rect.center()),
            Some(GlobalMenuBarHit::AppName)
        );
        assert_eq!(
            global_menu_bar_hit(bar, &theme, &text, &state, &menu, lay.items[1].0.center()),
            Some(GlobalMenuBarHit::Menu(1))
        );
    }

    #[test]
    fn dropdown_hit_skips_separators_and_disabled_items() {
        let theme = Theme::dark();
        let text = TextEngine::none();
        let items = vec![
            GlobalMenuItem::action("a", "Akcja A"),
            GlobalMenuItem::separator(),
            GlobalMenuItem::action("b", "Wyłączona").enabled(false),
            GlobalMenuItem::action("c", "Akcja C").checked(true),
        ];
        let anchor = Rect::from_xywh(80.0, 6.0, 56.0, 28.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 720.0);
        let rect = global_menu_dropdown_rect(anchor, &items, bounds, &theme, &text);

        let y0 = rect.y() + DROPDOWN_PAD_V + DROPDOWN_ROW_H / 2.0;
        assert_eq!(
            global_menu_dropdown_hit(rect, &items, Point::new(rect.center().x, y0)),
            Some(0)
        );
        let y_sep = rect.y() + DROPDOWN_PAD_V + DROPDOWN_ROW_H + DROPDOWN_SEP_H / 2.0;
        assert_eq!(
            global_menu_dropdown_hit(rect, &items, Point::new(rect.center().x, y_sep)),
            None
        );
        let y_disabled =
            rect.y() + DROPDOWN_PAD_V + DROPDOWN_ROW_H + DROPDOWN_SEP_H + DROPDOWN_ROW_H / 2.0;
        assert_eq!(
            global_menu_dropdown_hit(rect, &items, Point::new(rect.center().x, y_disabled)),
            None
        );
        let y_c = rect.y()
            + DROPDOWN_PAD_V
            + DROPDOWN_ROW_H
            + DROPDOWN_SEP_H
            + DROPDOWN_ROW_H
            + DROPDOWN_ROW_H / 2.0;
        assert_eq!(
            global_menu_dropdown_hit(rect, &items, Point::new(rect.center().x, y_c)),
            Some(3)
        );
    }
}
