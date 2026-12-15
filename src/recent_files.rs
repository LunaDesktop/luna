//! Recent files and a lightweight file search for the launcher.
//!
//! GTK and most desktops already maintain `recently-used.xbel`; reading it gives
//! the launcher a useful "Recent files" section without indexing the disk. A
//! short query additionally scans the user's XDG folders one level deep.
//!
//! Ostatnie pliki i lekkie wyszukiwanie plików dla launchera. Czytamy
//! `recently-used.xbel`, a krótkie zapytanie dodatkowo przeszukuje katalogi XDG
//! (jeden poziom w głąb) — bez indeksowania całego dysku.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

/// One file entry shown in the launcher.
///
/// Jedna pozycja pliku w launcherze.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentFile {
    pub path: PathBuf,
    pub name: String,
    /// Parent directory as displayed (`/home/u/Dokumenty`).
    ///
    /// Katalog nadrzędny do wyświetlenia.
    pub dir: String,
}

struct Cache {
    stamp: Option<SystemTime>,
    loaded: Option<Instant>,
    entries: Vec<RecentFile>,
}

static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

/// Last search query and its results (the launcher asks several times a frame).
///
/// Ostatnie zapytanie i wyniki (launcher pyta kilka razy na klatkę).
static SEARCH_CACHE: OnceLock<Mutex<(String, Instant, Vec<RecentFile>)>> = OnceLock::new();

fn search_cache() -> &'static Mutex<(String, Instant, Vec<RecentFile>)> {
    SEARCH_CACHE.get_or_init(|| Mutex::new((String::new(), Instant::now(), Vec::new())))
}

fn cache() -> &'static Mutex<Cache> {
    CACHE.get_or_init(|| {
        Mutex::new(Cache {
            stamp: None,
            loaded: None,
            entries: Vec::new(),
        })
    })
}

fn xbel_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(data).join("recently-used.xbel"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(home).join(".local/share/recently-used.xbel"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(home).join(".recently-used.xbel"));
    }
    out
}

/// Returns the most recent existing files (newest first).
///
/// Zwraca najnowsze istniejące pliki (od najnowszego).
pub fn recent(limit: usize) -> Vec<RecentFile> {
    let mut guard = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = xbel_paths()
        .iter()
        .filter_map(|path| std::fs::metadata(path).ok())
        .filter_map(|meta| meta.modified().ok())
        .max();
    let stale = guard
        .loaded
        .map(|at| at.elapsed() >= Duration::from_secs(10))
        .unwrap_or(true);
    if guard.stamp != stamp || stale {
        let mut entries = Vec::new();
        for path in xbel_paths() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                entries.extend(parse_xbel(&text));
            }
        }
        entries.retain(|entry| entry.path.is_file());
        if entries.is_empty() {
            // No XBEL (or it is stale): fall back to the newest files in the
            // user's XDG folders so the launcher still has a useful section.
            //
            // Brak XBEL (albo jest przestarzały): bierzemy najnowsze pliki
            // z katalogów XDG, żeby sekcja nadal była użyteczna.
            entries = scan_recent_dirs(32);
        }
        guard.entries = entries;
        guard.stamp = stamp;
        guard.loaded = Some(Instant::now());
    }
    guard.entries.iter().take(limit).cloned().collect()
}

/// Newest files from the user's XDG folders (one level deep).
///
/// Najnowsze pliki z katalogów XDG użytkownika (jeden poziom).
fn scan_recent_dirs(limit: usize) -> Vec<RecentFile> {
    let mut found = Vec::new();
    for dir in user_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.starts_with('.') || !path.is_file() {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            found.push((modified, file_entry(path)));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, entry) in found {
        if out.len() >= limit {
            break;
        }
        if seen.insert(entry.path.clone()) {
            out.push(entry);
        }
    }
    out
}

/// Parses an XBEL document into existing-agnostic file entries.
///
/// Parsuje dokument XBEL na pozycje plików (bez sprawdzania istnienia).
pub fn parse_xbel(text: &str) -> Vec<RecentFile> {
    let mut found: Vec<(String, RecentFile)> = Vec::new();
    for chunk in text.split("<bookmark ").skip(1) {
        let tag = chunk.split('>').next().unwrap_or(chunk);
        let Some(href) = attribute(tag, "href") else {
            continue;
        };
        let Some(path) = file_uri_to_path(&href) else {
            continue;
        };
        let modified = attribute(tag, "modified").unwrap_or_default();
        found.push((modified, file_entry(path)));
    }
    // Newest first; a stable sort keeps document order for equal timestamps.
    //
    // Od najnowszego; stabilne sortowanie zachowuje kolejność dla równych czasów.
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, entry) in found {
        if seen.insert(entry.path.clone()) {
            out.push(entry);
        }
    }
    out
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(decode_entities(&rest[..end]))
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn file_entry(path: PathBuf) -> RecentFile {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let dir = path
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default();
    RecentFile { path, name, dir }
}

/// Converts a `file://` URI to a local path, percent-decoding it.
///
/// Zamienia URI `file://` na ścieżkę lokalną z odkodowaniem procentów.
pub fn file_uri_to_path(href: &str) -> Option<PathBuf> {
    let rest = href.strip_prefix("file://")?;
    // file:///path or file://localhost/path or file://host/path.
    //
    // Obsługujemy `file:///ścieżka`, `file://localhost/...` i `file://host/...`.
    let path = if rest.starts_with('/') {
        rest
    } else {
        match rest.find('/') {
            Some(index) => &rest[index..],
            None => return None,
        }
    };
    let decoded = percent_decode(path);
    (!decoded.is_empty()).then(|| PathBuf::from(decoded))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Searches recent files and the user's XDG folders for `query`.
///
/// Przeszukuje ostatnie pliki i katalogi XDG użytkownika dla `query`.
pub fn search(query: &str, limit: usize) -> Vec<RecentFile> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    if let Ok(cache) = search_cache().lock() {
        if cache.0 == query && cache.1.elapsed() < Duration::from_secs(2) {
            return cache.2.iter().take(limit).cloned().collect();
        }
    }
    let mut results: Vec<RecentFile> = recent(32)
        .into_iter()
        .filter(|entry| matches_query(entry, &query))
        .collect();
    if results.len() < limit && query.chars().count() >= 2 {
        for dir in user_dirs() {
            scan_dir(&dir, &query, limit, &mut results);
            if results.len() >= limit {
                break;
            }
        }
    }
    results.truncate(limit);
    if let Ok(mut cache) = search_cache().lock() {
        *cache = (query, Instant::now(), results.clone());
    }
    results
}

fn matches_query(entry: &RecentFile, query: &str) -> bool {
    entry.name.to_lowercase().contains(query)
        || entry.path.to_string_lossy().to_lowercase().contains(query)
}

fn scan_dir(dir: &Path, query: &str, limit: usize, out: &mut Vec<RecentFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') || !path.is_file() || !name.to_lowercase().contains(query) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((modified, file_entry(path)));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, entry) in found {
        if out.len() >= limit {
            break;
        }
        if !out.iter().any(|existing| existing.path == entry.path) {
            out.push(entry);
        }
    }
}

/// Directories searched for short queries (XDG user dirs, then defaults).
///
/// Katalogi przeszukiwane przy krótkich zapytaniach (katalogi XDG, potem domyślne).
fn user_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = PathBuf::from(home);
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        if let Ok(text) = std::fs::read_to_string(config.join("user-dirs.dirs")) {
            for line in text.lines() {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                if !key.trim().starts_with("XDG_") || !key.trim().ends_with("_DIR") {
                    continue;
                }
                let value = value.trim().trim_matches('"');
                let path = value.replace("$HOME", &home.display().to_string());
                let path = PathBuf::from(path);
                if path.is_dir() && seen.insert(path.clone()) {
                    out.push(path);
                }
            }
        }
        for name in [
            "Dokumenty",
            "Obrazy",
            "Pobrane",
            "Pulpit",
            "Muzyka",
            "Wideo",
            "Documents",
            "Pictures",
            "Downloads",
            "Desktop",
            "Music",
            "Videos",
        ] {
            let path = home.join(name);
            if path.is_dir() && seen.insert(path.clone()) {
                out.push(path);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xbel_newest_first_and_deduplicates() {
        let text = r#"
            <xbel>
              <bookmark href="file:///home/u/Dokumenty/stary.md" modified="2025-01-01T10:00:00Z"/>
              <bookmark href="file:///home/u/Obrazy/nowy.png" modified="2026-01-01T10:00:00Z"/>
              <bookmark href="file:///home/u/Dokumenty/stary.md" modified="2025-01-01T10:00:00Z"/>
            </xbel>
        "#;
        let files = parse_xbel(text);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "nowy.png");
        assert_eq!(files[0].dir, "/home/u/Obrazy");
        assert_eq!(files[1].name, "stary.md");
    }

    #[test]
    fn decodes_percent_encoded_file_uris() {
        assert_eq!(
            file_uri_to_path("file:///home/u/Dokumenty/za%C5%BC%C3%B3%C5%82%C4%87.md"),
            Some(PathBuf::from("/home/u/Dokumenty/zażółć.md"))
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/a%20b.txt"),
            Some(PathBuf::from("/tmp/a b.txt"))
        );
        assert_eq!(file_uri_to_path("https://example.com"), None);
    }

    #[test]
    fn query_matches_name_and_path() {
        let entry = RecentFile {
            path: PathBuf::from("/home/u/Dokumenty/notatki.md"),
            name: "notatki.md".to_owned(),
            dir: "/home/u/Dokumenty".to_owned(),
        };
        assert!(matches_query(&entry, "notat"));
        assert!(matches_query(&entry, "dokumenty"));
        assert!(!matches_query(&entry, "obraz"));
    }
}
