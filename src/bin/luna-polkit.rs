//! `luna-polkit` — demon agenta uwierzytelniania Polkit dla środowiska Luna.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

use luna::polkit::{register_agent, show_dialog, verify_agent_request, AuthRequest, PolkitAgent};

fn main() -> Result<(), Box<dyn Error>> {
    let _ = libluna_core::runtime::ensure_runtime_dir();

    // Język z Ustawień Luny — okno autoryzacji ma być w języku sesji.
    let i18n = Rc::new(RefCell::new(luna::i18n::from_config()));

    println!("luna-polkit: start agenta uwierzytelniania Polkit");
    let pending: Arc<Mutex<VecDeque<AuthRequest>>> = Arc::new(Mutex::new(VecDeque::new()));
    let wake: Arc<Condvar> = Arc::new(Condvar::new());
    let done: Arc<Mutex<HashMap<String, std::sync::mpsc::Sender<()>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let object_path = "/org/paganlinux/Luna/PolicyKit1/AuthenticationAgent";
    let conn = zbus::blocking::connection::Builder::system()?
        .serve_at(
            object_path,
            PolkitAgent {
                pending: Arc::clone(&pending),
                wake: Arc::clone(&wake),
                done: Arc::clone(&done),
            },
        )?
        .build()?;

    register_agent(&conn, object_path)?;
    println!("luna-polkit: zarejestrowano w PolicyKit1.Authority");

    // Osobny uchwyt do kolejki — agent D-Bus jest już własnością połączenia.
    let ui = PolkitAgent {
        pending: Arc::clone(&pending),
        wake: Arc::clone(&wake),
        done: Arc::clone(&done),
    };

    loop {
        let req = ui.wait_request();
        // Żądanie mogło zostać anulowane, zanim zdążyliśmy pokazać okno.
        if !ui.is_active(&req.cookie) {
            continue;
        }

        let started = std::time::Instant::now();
        // Helper polkit (setuid) sprawdza hasło przez PAM i po sukcesie sam
        // wysyła `AuthenticationAgentResponse` — nie robimy tego drugi raz.
        let user = req.user.clone();
        let cookie = req.cookie.clone();
        let verify_i18n = i18n.borrow().clone();
        let result = show_dialog(
            &req,
            move |password| verify_agent_request(&user, &cookie, password, &verify_i18n),
            Rc::clone(&i18n),
        );
        // Odblokowuje `BeginAuthentication` dokładnie tego żądania (klucz: cookie).
        ui.complete(&req.cookie);
        match result {
            Some(_) => eprintln!(
                "luna-polkit: autoryzacja OK ({}), {:.1} s",
                req.action_id,
                started.elapsed().as_secs_f64()
            ),
            None => eprintln!("luna-polkit: autoryzacja anulowana ({})", req.action_id),
        }
    }
}
