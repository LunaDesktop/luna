//! Układ monitorów z migawki `luna-monitors` (zapisuje ją Selene).
//!
//! Kolejność linii odpowiada indeksom `LUNA_OUTPUT` powierzchni sesji
//! (`luna-shell`, `luna-desktop`), a geometria (`x`, `y`) pozwala wykryć
//! sąsiada przy przeciągnięciu ikony lub widgetu za krawędź ekranu.
//!
//! Monitor layout from Selene's `luna-monitors` snapshot. Line order matches
//! the `LUNA_OUTPUT` surface indices; geometry detects edge neighbours.

use std::path::PathBuf;

/// Jeden monitor z migawki.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub width: f64,
    pub height: f64,
    pub x: f64,
    pub y: f64,
    pub primary: bool,
}

impl Monitor {
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
}

/// Kierunek wyjścia wskaźnika za krawędź monitora.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Parsuje zawartość `luna-monitors`.
///
/// Format: `nazwa|szer|wys|hz|x|y|skala|tryby[|glowny]`.
pub fn parse(text: &str) -> Vec<Monitor> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() < 6 {
            continue;
        }
        let name = fields[0].trim();
        if name.is_empty() {
            continue;
        }
        let Ok(width) = fields[1].trim().parse::<f64>() else {
            continue;
        };
        let Ok(height) = fields[2].trim().parse::<f64>() else {
            continue;
        };
        let x = fields[4].trim().parse::<f64>().unwrap_or(0.0);
        let y = fields[5].trim().parse::<f64>().unwrap_or(0.0);
        let primary = fields
            .get(8)
            .is_some_and(|value| matches!(value.trim(), "1" | "primary"));
        out.push(Monitor {
            name: name.to_owned(),
            width,
            height,
            x,
            y,
            primary,
        });
    }
    out
}

/// Odczytuje migawkę z katalogu runtime Selene (`SELENE_MARKER_DIR` lub `XDG_RUNTIME_DIR`).
pub fn runtime() -> Vec<Monitor> {
    let dir = std::env::var_os("SELENE_MARKER_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from));
    dir.and_then(|dir| std::fs::read_to_string(dir.join("luna-monitors")).ok())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Indeks monitora głównego (pierwszy oznaczony jako `primary`, w przeciwnym razie 0).
pub fn primary_index(monitors: &[Monitor]) -> usize {
    monitors
        .iter()
        .position(|monitor| monitor.primary)
        .unwrap_or(0)
}

fn vertical_overlap(a: &Monitor, b: &Monitor) -> f64 {
    a.y.min(b.bottom()) - a.y.max(b.y)
}

fn horizontal_overlap(a: &Monitor, b: &Monitor) -> f64 {
    a.x.min(b.right()) - a.x.max(b.x)
}

/// Sąsiad `current` w danym kierunku na podstawie geometrii.
pub fn neighbor(monitors: &[Monitor], current: usize, direction: Direction) -> Option<usize> {
    let cur = monitors.get(current)?;
    if monitors.len() <= 1 {
        return None;
    }
    // Monitory mogą być lekko niedokładnie wyrównane (skalowanie ułamkowe).
    const TOL: f64 = 8.0;
    let mut best: Option<(usize, f64)> = None;
    for (index, candidate) in monitors.iter().enumerate() {
        if index == current {
            continue;
        }
        let (touches, overlap, key) = match direction {
            Direction::Right => (
                candidate.x >= cur.right() - TOL,
                vertical_overlap(cur, candidate) > 0.0,
                candidate.x,
            ),
            Direction::Left => (
                candidate.right() <= cur.x + TOL,
                vertical_overlap(cur, candidate) > 0.0,
                -candidate.right(),
            ),
            Direction::Down => (
                candidate.y >= cur.bottom() - TOL,
                horizontal_overlap(cur, candidate) > 0.0,
                candidate.y,
            ),
            Direction::Up => (
                candidate.bottom() <= cur.y + TOL,
                horizontal_overlap(cur, candidate) > 0.0,
                -candidate.bottom(),
            ),
        };
        if touches && overlap && best.is_none_or(|(_, best_key)| key < best_key) {
            best = Some((index, key));
        }
    }
    if let Some((index, _)) = best {
        return Some(index);
    }
    // Brak geometrii (np. stara migawka): fallback na kolejność wyjść.
    match direction {
        Direction::Right | Direction::Down => (current + 1 < monitors.len()).then_some(current + 1),
        Direction::Left | Direction::Up => current.checked_sub(1),
    }
}

/// Sąsiad, na którego monitor wskazuje upuszczenie za krawędzią ekranu.
///
/// `x`/`y` to pozycja wskaźnika w układzie monitora `current` (może być ujemna
/// lub większa od rozmiaru, gdy trwa przeciąganie z uchwytem przycisku).
pub fn neighbor_at(
    monitors: &[Monitor],
    current: usize,
    width: f64,
    height: f64,
    x: f64,
    y: f64,
) -> Option<(usize, Direction)> {
    let left = -x;
    let right = x - width;
    let up = -y;
    let down = y - height;
    let (direction, overflow) = [
        (Direction::Left, left),
        (Direction::Right, right),
        (Direction::Up, up),
        (Direction::Down, down),
    ]
    .into_iter()
    .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))?;
    if overflow <= 0.0 {
        return None;
    }
    neighbor(monitors, current, direction).map(|target| (target, direction))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Monitor> {
        parse(
            "# luna-monitors: nazwa|szer|wys|hz|x|y|skala|tryby|glowny\n\
             DP-1|1920|1080|75|0|0|1.00|1920x1080@75|1\n\
             HDMI-A-1|1920|1080|60|1920|0|1.00|1920x1080@60|0\n",
        )
    }

    #[test]
    fn parses_lines_and_primary() {
        let monitors = sample();
        assert_eq!(monitors.len(), 2);
        assert_eq!(monitors[0].name, "DP-1");
        assert_eq!(monitors[0].width, 1920.0);
        assert_eq!(monitors[0].height, 1080.0);
        assert_eq!(monitors[1].x, 1920.0);
        assert!(monitors[0].primary);
        assert!(!monitors[1].primary);
        assert_eq!(primary_index(&monitors), 0);
    }

    #[test]
    fn horizontal_neighbours_follow_geometry() {
        let monitors = sample();
        assert_eq!(neighbor(&monitors, 0, Direction::Right), Some(1));
        assert_eq!(neighbor(&monitors, 1, Direction::Left), Some(0));
        assert_eq!(neighbor(&monitors, 0, Direction::Left), None);
        assert_eq!(neighbor(&monitors, 0, Direction::Up), None);
    }

    #[test]
    fn vertical_neighbours_follow_geometry() {
        let monitors = parse(
            "TOP|1920|1080|60|0|0|1|1920x1080@60|1\n\
             BOTTOM|1920|1080|60|0|1080|1|1920x1080@60|0\n",
        );
        assert_eq!(neighbor(&monitors, 0, Direction::Down), Some(1));
        assert_eq!(neighbor(&monitors, 1, Direction::Up), Some(0));
    }

    #[test]
    fn drop_outside_edge_maps_to_neighbour() {
        let monitors = sample();
        assert_eq!(
            neighbor_at(&monitors, 0, 1920.0, 1080.0, 1950.0, 400.0),
            Some((1, Direction::Right))
        );
        assert_eq!(
            neighbor_at(&monitors, 1, 1920.0, 1080.0, -20.0, 400.0),
            Some((0, Direction::Left))
        );
        assert_eq!(
            neighbor_at(&monitors, 0, 1920.0, 1080.0, 500.0, 400.0),
            None
        );
    }

    #[test]
    fn primary_defaults_to_zero() {
        let monitors = parse("A|1280|720|60|0|0|1|1280x720@60|0\n");
        assert_eq!(primary_index(&monitors), 0);
    }
}
