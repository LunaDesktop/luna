//! Reads the screen-recording state written by Selene.
//!
//! The compositor owns recording; the shell only reads a small runtime file to
//! show the REC tile and the elapsed time. Keeping it one-way means the shell
//! can restart mid-recording without stopping it.
//!
//! Kompozytor jest właścicielem nagrywania; powłoka tylko czyta mały plik
//! runtime, żeby pokazać kafelek REC i czas. Dzięki temu restart powłoki nie
//! przerywa nagrania.

use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

/// File written by Selene under `$XDG_RUNTIME_DIR`.
///
/// Plik zapisywany przez Selene w `$XDG_RUNTIME_DIR`.
pub const STATE_FILE: &str = "luna-record.state";

/// Snapshot of an in-progress recording.
///
/// Migawka trwającego nagrania.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordInfo {
    /// Wall-clock start in milliseconds since the Unix epoch.
    ///
    /// Czas rozpoczęcia w milisekundach od epoki.
    pub since_ms: u128,
    /// Final file the recording will be written to.
    ///
    /// Docelowy plik nagrania.
    pub path: String,
    /// Output being recorded.
    ///
    /// Nagrywane wyjście.
    pub output: String,
    /// Whether an audio track is being captured.
    ///
    /// Czy przechwytywana jest ścieżka audio.
    pub audio: bool,
}

/// Path of the runtime state file.
///
/// Ścieżka pliku stanu w runtime.
pub fn state_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(|runtime| PathBuf::from(runtime).join(STATE_FILE))
}

/// Loads the current recording, if one is running.
///
/// Wczytuje bieżące nagranie, jeśli jakieś trwa.
pub fn load() -> Option<RecordInfo> {
    let path = state_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    parse(&text)
}

/// Parses the state file. Returns `None` when the file does not describe an
/// active recording.
///
/// Parsuje plik stanu. Zwraca `None`, gdy plik nie opisuje aktywnego nagrania.
pub fn parse(text: &str) -> Option<RecordInfo> {
    let mut active = false;
    let mut since_ms = None;
    let mut path = String::new();
    let mut output = String::new();
    let mut audio = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "state" => active = value == "recording",
            "since" => since_ms = value.parse::<u128>().ok(),
            "path" => path = value.to_owned(),
            "output" => output = value.to_owned(),
            "audio" => audio = matches!(value, "1" | "true" | "on"),
            _ => {}
        }
    }
    if !active || path.is_empty() {
        return None;
    }
    Some(RecordInfo {
        since_ms: since_ms?,
        path,
        output,
        audio,
    })
}

/// Milliseconds since the Unix epoch.
///
/// Milisekundy od epoki Uniksa.
pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// Elapsed time of a recording in milliseconds.
///
/// Czas trwania nagrania w milisekundach.
pub fn elapsed_ms(info: &RecordInfo) -> u128 {
    now_ms().saturating_sub(info.since_ms)
}

/// Formats elapsed milliseconds as `m:ss` or `h:mm:ss`.
///
/// Formatuje czas jako `m:ss` albo `h:mm:ss`.
pub fn format_elapsed(ms: u128) -> String {
    let total = ms / 1000;
    let seconds = total % 60;
    let minutes = (total / 60) % 60;
    let hours = total / 3600;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_running_recording() {
        let info = parse(
            "state=recording\nsince=1700000000000\npath=/home/u/Videos/a.mkv\n\
             output=DP-1\naudio=1\n",
        )
        .expect("powinno się sparsować");
        assert_eq!(info.since_ms, 1_700_000_000_000);
        assert_eq!(info.path, "/home/u/Videos/a.mkv");
        assert_eq!(info.output, "DP-1");
        assert!(info.audio);
    }

    #[test]
    fn ignores_inactive_or_incomplete_state() {
        assert!(parse("state=idle\nsince=1\npath=/tmp/a.mkv\n").is_none());
        assert!(parse("state=recording\npath=/tmp/a.mkv\n").is_none());
        assert!(parse("state=recording\nsince=1\n").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn formats_elapsed_time() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(65_000), "1:05");
        assert_eq!(format_elapsed(3_600_000), "1:00:00");
        assert_eq!(format_elapsed(3_723_000), "1:02:03");
    }
}
