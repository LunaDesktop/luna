//! Floating Dock for [`PanelLook::Split`] (macOS-style separated taskbar).
//!
//! Anchored to Bottom, Left, or Right edge as an independent `wlr-layer-shell`
//! surface. Shows the Launcher button, pinned favorite apps, and currently
//! running windows grouped by `app_id`, with active dots and floating tooltips.

use libluna_core::style::weight;
use libluna_core::{Color, IconTheme, PanelPosition, Point, Rect, Size};
use libluna_widgets::{
    frosted_bg, glass, hover_fill, paint_icon_themed, paint_panel_edge, paint_panel_shadow,
    IconName, PaintCtx,
};

use super::{paint_app_icon, task_icon, task_theme_icon, App};
use crate::toplevels::Task;

/// Logical thickness of the floating dock surface (including hover tooltip space).
pub const DOCK_SURFACE_THICKNESS: u32 = 96;
/// Exclusive zone reserved by the dock so windows do not slide behind it.
pub const DOCK_EXCLUSIVE_ZONE: i32 = 64;

const DOCK_MARGIN: f64 = 10.0;
const DOCK_PAD: f64 = 8.0;
const DOCK_SLOT: f64 = 44.0;
const DOCK_GAP: f64 = 6.0;
const DOCK_SEP_W: f64 = 11.0;

/// Single item displayed in the Floating Dock.
#[derive(Debug, Clone)]
pub enum DockItem {
    /// Opens / toggles Luna's Spotlight Launcher.
    Launcher { label: String },
    /// Pinned favorite and/or running application.
    App {
        app_id: String,
        name: String,
        icon: IconName,
        icon_name: Option<String>,
        running: bool,
        active: bool,
        window_count: usize,
        /// Primary task index in `tasks` when `running == true`.
        task_index: Option<usize>,
        /// Matching index in `apps` when known (for launching when not running).
        app_index: Option<usize>,
    },
}

/// Builds the ordered dock item list: Launcher + pinned apps + extra running apps.
pub fn build_dock_items(
    apps: &[App],
    pinned: &[String],
    tasks: &[Task],
    launcher_label: &str,
) -> Vec<DockItem> {
    let mut items = Vec::with_capacity(1 + pinned.len() + tasks.len());
    items.push(DockItem::Launcher {
        label: launcher_label.to_owned(),
    });

    // Group running tasks by normalized app_id.
    struct RunningGroup {
        app_id: String,
        primary: usize,
        active: bool,
        count: usize,
    }
    let mut groups: Vec<RunningGroup> = Vec::new();
    for (idx, task) in tasks.iter().enumerate() {
        let key = normalize_key(&task.app_id, &task.title);
        if let Some(g) = groups
            .iter_mut()
            .find(|g| normalize_key(&g.app_id, "") == key)
        {
            g.count += 1;
            if task.active {
                g.active = true;
                g.primary = idx;
            }
        } else {
            groups.push(RunningGroup {
                app_id: task.app_id.clone(),
                primary: idx,
                active: task.active,
                count: 1,
            });
        }
    }

    let mut consumed_groups = vec![false; groups.len()];

    // 1) Pinned apps (in user's pin order).
    for pin in pinned {
        let Some((app_index, app)) = apps.iter().enumerate().find(|(_, a)| a.key() == *pin) else {
            continue;
        };
        let app_key = normalize_key(&app.key(), &app.name);
        let mut running = false;
        let mut active = false;
        let mut window_count = 0;
        let mut task_index = None;
        for (gi, g) in groups.iter().enumerate() {
            if !consumed_groups[gi] && keys_match(&app_key, &g.app_id, &app.name) {
                consumed_groups[gi] = true;
                running = true;
                active = g.active;
                window_count = g.count;
                task_index = Some(g.primary);
                break;
            }
        }
        items.push(DockItem::App {
            app_id: app.key(),
            name: app.name.clone(),
            icon: app.icon,
            icon_name: app.theme_icon.clone(),
            running,
            active,
            window_count,
            task_index,
            app_index: Some(app_index),
        });
    }

    // 2) Running apps that are not pinned.
    for (gi, g) in groups.iter().enumerate() {
        if consumed_groups[gi] {
            continue;
        }
        let task = &tasks[g.primary];
        let matched = apps
            .iter()
            .enumerate()
            .find(|(_, a)| keys_match(&normalize_key(&a.key(), &a.name), &g.app_id, &a.name));
        let (name, icon, icon_name, app_index) = match matched {
            Some((ai, a)) => (a.name.clone(), a.icon, a.theme_icon.clone(), Some(ai)),
            None => (
                crate::global_menu::friendly_app_name(&task.app_id, &task.title),
                task_icon(task),
                task_theme_icon(&task.app_id),
                None,
            ),
        };
        items.push(DockItem::App {
            app_id: task.app_id.clone(),
            name,
            icon,
            icon_name,
            running: true,
            active: g.active,
            window_count: g.count,
            task_index: Some(g.primary),
            app_index,
        });
    }

    items
}

fn normalize_key(id: &str, fallback: &str) -> String {
    let raw = if id.trim().is_empty() { fallback } else { id };
    raw.trim()
        .strip_suffix(".desktop")
        .unwrap_or(raw.trim())
        .to_ascii_lowercase()
}

fn keys_match(app_key: &str, task_app_id: &str, app_name: &str) -> bool {
    let tk = normalize_key(task_app_id, "");
    if tk.is_empty() {
        return false;
    }
    if tk == app_key {
        return true;
    }
    let tk_tail = tk.rsplit('.').next().unwrap_or(&tk);
    let ak_tail = app_key.rsplit('.').next().unwrap_or(app_key);
    tk_tail == ak_tail || tk_tail == app_name.to_ascii_lowercase()
}

/// Computes the outer floating pill rectangle of the dock inside the layer surface.
pub fn dock_rect(size: Size, position: PanelPosition, item_count: usize) -> Rect {
    let count = item_count.max(1);
    let has_sep = count > 1;
    let main_len = 2.0 * DOCK_PAD
        + count as f64 * DOCK_SLOT
        + (count.saturating_sub(1)) as f64 * DOCK_GAP
        + if has_sep { DOCK_SEP_W } else { 0.0 };
    let cross = DOCK_SLOT + 2.0 * DOCK_PAD;

    match position {
        PanelPosition::Left => {
            let h = main_len.min((size.height - 2.0 * DOCK_MARGIN).max(cross));
            Rect::from_xywh(DOCK_MARGIN, (size.height - h) / 2.0, cross, h)
        }
        PanelPosition::Right => {
            let h = main_len.min((size.height - 2.0 * DOCK_MARGIN).max(cross));
            Rect::from_xywh(
                size.width - DOCK_MARGIN - cross,
                (size.height - h) / 2.0,
                cross,
                h,
            )
        }
        _ => {
            let w = main_len.min((size.width - 2.0 * DOCK_MARGIN).max(cross));
            Rect::from_xywh(
                (size.width - w) / 2.0,
                size.height - DOCK_MARGIN - cross,
                w,
                cross,
            )
        }
    }
}

/// Computes the slot rectangle for every item in the dock.
pub fn dock_item_rects(dock: Rect, position: PanelPosition, item_count: usize) -> Vec<Rect> {
    let mut out = Vec::with_capacity(item_count);
    let mut cursor = if position.is_horizontal() {
        dock.x() + DOCK_PAD
    } else {
        dock.y() + DOCK_PAD
    };

    for i in 0..item_count {
        if i == 1 {
            cursor += DOCK_SEP_W;
        }
        let rect = if position.is_horizontal() {
            Rect::from_xywh(cursor, dock.center().y - DOCK_SLOT / 2.0, DOCK_SLOT, DOCK_SLOT)
        } else {
            Rect::from_xywh(dock.center().x - DOCK_SLOT / 2.0, cursor, DOCK_SLOT, DOCK_SLOT)
        };
        out.push(rect);
        cursor += DOCK_SLOT + DOCK_GAP;
    }
    out
}

/// Hit-tests dock items at `p`.
pub fn dock_hit(
    size: Size,
    position: PanelPosition,
    items: &[DockItem],
    p: Point,
) -> Option<usize> {
    let dock = dock_rect(size, position, items.len());
    if !dock.contains(p) {
        return None;
    }
    dock_item_rects(dock, position, items.len())
        .into_iter()
        .position(|r| r.contains(p))
}

/// Paints the floating rounded Dock and optional hover tooltip.
pub fn paint_dock(
    ctx: &mut PaintCtx,
    size: Size,
    position: PanelPosition,
    items: &[DockItem],
    hovered: Option<usize>,
) {
    if items.is_empty() {
        return;
    }
    let t = ctx.theme;
    let dock = dock_rect(size, position, items.len());
    let radius = 18.0;

    if glass::enabled(t) {
        paint_panel_shadow(ctx, dock, radius);
    } else {
        ctx.scene.fill_rounded_rect(
            Rect::from_xywh(dock.x(), dock.y() + 4.0, dock.width(), dock.height()),
            radius,
            Color::rgba(0.0, 0.0, 0.0, 0.24),
        );
    }
    ctx.scene
        .fill_rounded_rect(dock, radius, frosted_bg(t, t.colors.headerbar_bg));
    ctx.scene
        .stroke_rounded_rect(dock, radius, 1.0, t.colors.border);
    if glass::enabled(t) {
        paint_panel_edge(ctx, dock, radius);
    }

    let rects = dock_item_rects(dock, position, items.len());
    if rects.len() > 1 {
        // Subtle divider between Launcher and application icons.
        let sep = if position.is_horizontal() {
            let sx = rects[0].right() + DOCK_GAP / 2.0 + DOCK_SEP_W / 2.0;
            Rect::from_xywh(sx, dock.y() + 14.0, 1.0, (dock.height() - 28.0).max(0.0))
        } else {
            let sy = rects[0].bottom() + DOCK_GAP / 2.0 + DOCK_SEP_W / 2.0;
            Rect::from_xywh(dock.x() + 14.0, sy, (dock.width() - 28.0).max(0.0), 1.0)
        };
        ctx.scene.fill_rect(sep, t.colors.border.scale_alpha(0.75));
    }

    let icon_size = 28.0;
    let active_icon_theme = libluna_core::icons::active_icon_theme();
    for (idx, (item, rect)) in items.iter().zip(rects.iter()).enumerate() {
        let is_hovered = hovered == Some(idx);
        match item {
            DockItem::Launcher { .. } => {
                let bg = if is_hovered {
                    t.colors.accent.scale_alpha(0.24)
                } else {
                    t.colors.accent.scale_alpha(0.14)
                };
                ctx.scene.fill_rounded_rect(*rect, 12.0, bg);
                let ir = Rect::from_xywh(
                    rect.center().x - 11.0,
                    rect.center().y - 11.0,
                    22.0,
                    22.0,
                );
                paint_icon_themed(ctx, IconName::Grid, ir, t.colors.accent, IconTheme::Monochrome);
            }
            DockItem::App {
                icon,
                icon_name,
                running,
                active,
                window_count,
                ..
            } => {
                if *active {
                    ctx.scene.fill_rounded_rect(
                        *rect,
                        12.0,
                        t.colors.accent.scale_alpha(if is_hovered { 0.24 } else { 0.16 }),
                    );
                } else if is_hovered {
                    ctx.scene.fill_rounded_rect(*rect, 12.0, hover_fill(t));
                }

                let ir = Rect::from_xywh(
                    rect.center().x - icon_size / 2.0,
                    rect.center().y - icon_size / 2.0 - if *running && position.is_horizontal() { 1.5 } else { 0.0 },
                    icon_size,
                    icon_size,
                );
                paint_app_icon(
                    ctx,
                    icon_name.as_deref(),
                    *icon,
                    ir,
                    if *active { t.colors.accent } else { t.colors.text },
                    active_icon_theme,
                );

                // Running / active indicator dot.
                if *running {
                    let dot_col = if *active {
                        t.colors.accent
                    } else {
                        t.colors.text.scale_alpha(0.65)
                    };
                    let dot_len = if *active { 12.0 } else { 5.0 };
                    let dot = match position {
                        PanelPosition::Left => Rect::from_xywh(
                            dock.x() + 2.5,
                            rect.center().y - dot_len / 2.0,
                            3.0,
                            dot_len,
                        ),
                        PanelPosition::Right => Rect::from_xywh(
                            dock.right() - 5.5,
                            rect.center().y - dot_len / 2.0,
                            3.0,
                            dot_len,
                        ),
                        _ => Rect::from_xywh(
                            rect.center().x - dot_len / 2.0,
                            dock.bottom() - 5.5,
                            dot_len,
                            3.0,
                        ),
                    };
                    ctx.scene.fill_rounded_rect(dot, 1.5, dot_col);
                }

                // Multi-window count pill.
                if *window_count > 1 {
                    let badge = Rect::from_xywh(rect.right() - 16.0, rect.y() + 2.0, 15.0, 15.0);
                    ctx.scene
                        .fill_rounded_rect(badge, 7.5, t.colors.accent);
                    ctx.label_center(
                        badge.center().x,
                        badge.center().y,
                        &(*window_count).min(9).to_string(),
                        9.5,
                        weight::BOLD,
                        t.colors.accent_fg,
                    );
                }
            }
        }
    }

    // Floating tooltip for the hovered dock item.
    if let Some(idx) = hovered {
        if let (Some(item), Some(rect)) = (items.get(idx), rects.get(idx)) {
            let label = match item {
                DockItem::Launcher { label } => label.as_str(),
                DockItem::App { name, .. } => name.as_str(),
            };
            if !label.is_empty() {
                paint_dock_tooltip(ctx, size, position, dock, *rect, label);
            }
        }
    }
}

fn paint_dock_tooltip(
    ctx: &mut PaintCtx,
    size: Size,
    position: PanelPosition,
    dock: Rect,
    slot: Rect,
    label: &str,
) {
    let t = ctx.theme;
    let cap = t.typography.caption.size;
    let w = (ctx.measure(label, cap, weight::MEDIUM) + 18.0).clamp(48.0, 220.0);
    let h = 24.0;
    let tip = match position {
        PanelPosition::Left => Rect::from_xywh(
            dock.right() + 6.0,
            (slot.center().y - h / 2.0).clamp(4.0, (size.height - h - 4.0).max(4.0)),
            w,
            h,
        ),
        PanelPosition::Right => Rect::from_xywh(
            (dock.x() - 6.0 - w).max(2.0),
            (slot.center().y - h / 2.0).clamp(4.0, (size.height - h - 4.0).max(4.0)),
            w,
            h,
        ),
        _ => Rect::from_xywh(
            (slot.center().x - w / 2.0).clamp(4.0, (size.width - w - 4.0).max(4.0)),
            (dock.y() - 6.0 - h).max(2.0),
            w,
            h,
        ),
    };
    ctx.scene
        .fill_rounded_rect(tip, t.radius.small, frosted_bg(t, t.colors.card_bg));
    ctx.scene
        .stroke_rounded_rect(tip, t.radius.small, 1.0, t.colors.border);
    ctx.label_center(
        tip.center().x,
        tip.center().y,
        label,
        cap,
        weight::MEDIUM,
        t.colors.text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_builds_deduplicated_items_and_hit_tests_all_edges() {
        let apps = App::sample();
        let pinned = vec![apps[0].key()];
        let tasks = vec![
            Task {
                title: "Home".into(),
                app_id: apps[0].name.clone(),
                active: true,
                minimized: false,
                maximized: false,
            },
            Task {
                title: "Terminal".into(),
                app_id: "luna-terminal".into(),
                active: false,
                minimized: false,
                maximized: false,
            },
        ];

        let items = build_dock_items(&apps, &pinned, &tasks, "Launcher");
        assert_eq!(items.len(), 3, "Launcher + 1 pinned/running + 1 extra running");
        match &items[1] {
            DockItem::App {
                running, active, ..
            } => {
                assert!(*running && *active);
            }
            _ => panic!("expected pinned app at index 1"),
        }

        for pos in [PanelPosition::Bottom, PanelPosition::Left, PanelPosition::Right] {
            let size = if pos.is_horizontal() {
                Size::new(1280.0, DOCK_SURFACE_THICKNESS as f64)
            } else {
                Size::new(DOCK_SURFACE_THICKNESS as f64, 720.0)
            };
            let dock = dock_rect(size, pos, items.len());
            let rects = dock_item_rects(dock, pos, items.len());
            assert_eq!(rects.len(), items.len());
            for (idx, r) in rects.iter().enumerate() {
                assert_eq!(dock_hit(size, pos, &items, r.center()), Some(idx));
            }
        }
    }
}
