//! Wspólne połączenie z sesyjną magistralą D-Bus.
//!
//! Utworzenie `Connection::session()` wymaga uwierzytelnienia, wysłania `Hello`
//! i uruchomienia wątków wykonawczych. Pętle tła (np. śledzenie motywu co 15 s)
//! i pojedyncze polecenia nie powinny płacić tego kosztu za każdym razem, więc
//! współdzielą jedno połączenie utrzymywane przez cały czas życia procesu.

use std::sync::OnceLock;

static SESSION: OnceLock<zbus::blocking::Connection> = OnceLock::new();
static SYSTEM: OnceLock<zbus::blocking::Connection> = OnceLock::new();

/// Zwraca współdzielone połączenie z magistralą sesji.
///
/// Brak magistrali nie jest cache'owany — kolejne wywołanie ponowi próbę.
pub fn session() -> Option<&'static zbus::blocking::Connection> {
    if let Some(conn) = SESSION.get() {
        return Some(conn);
    }
    let conn = zbus::blocking::Connection::session().ok()?;
    let _ = SESSION.set(conn);
    SESSION.get()
}

/// Zwraca współdzielone połączenie z systemową magistralą D-Bus (BlueZ, UPower/PPD).
///
/// Brak magistrali nie jest cache'owany — kolejne wywołanie ponowi próbę.
pub fn system() -> Option<&'static zbus::blocking::Connection> {
    if let Some(conn) = SYSTEM.get() {
        return Some(conn);
    }
    let conn = zbus::blocking::Connection::system().ok()?;
    let _ = SYSTEM.set(conn);
    SYSTEM.get()
}
