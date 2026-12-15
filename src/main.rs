// Sous Windows : application graphique, sans fenêtre de console.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;

/// Message de la panique du fil principal, montré une fois la fenêtre fermée.
static MAIN_PANIC: Mutex<Option<String>> = Mutex::new(None);

fn main() -> ExitCode {
    // Avant tout thread : modifie l'environnement du processus.
    oxyterm::sys::adopt_login_shell_path();
    install_panic_hook();
    let failure = match std::panic::catch_unwind(oxyterm::ui::run) {
        Ok(Ok(())) => return ExitCode::SUCCESS,
        Ok(Err(e)) => {
            let msg = explain(&e);
            eprintln!("oxyterm : {msg}");
            write_log(&msg);
            msg
        }
        // Déjà écrite dans le journal par le crochet.
        Err(_) => MAIN_PANIC.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_else(|| "erreur interne".into()),
    };
    show_failure(&failure);
    ExitCode::FAILURE
}

/// Erreur d'eframe, avec une piste quand l'affichage OpenGL est en cause.
fn explain(e: &eframe::Error) -> String {
    match e {
        eframe::Error::Glutin(_) | eframe::Error::NoGlutinConfigs(..) | eframe::Error::OpenGL(_) => format!(
            "Affichage impossible : OpenGL (2.0 au moins) n'est pas disponible.\n\
             Le pilote de la carte graphique manque peut-être, ou a été remplacé par \
             le pilote de base de Windows (mise à jour de Windows, bureau à distance) : \
             installez celui du fabricant de la carte graphique.\n\n{e}"
        ),
        _ => e.to_string(),
    }
}

/// Toute panique est écrite dans le journal (sous Windows, la sortie
/// d'erreur d'une application graphique n'est visible nulle part). Celle
/// du fil principal arrête le programme : elle est montrée à la fin.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("sans nom");
        write_log(&format!("panique (fil {name}) : {info}"));
        if name == "main" {
            *MAIN_PANIC.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.to_string());
        }
    }));
}

/// Journal des erreurs, à côté de config.toml.
fn log_path() -> PathBuf {
    oxyterm::config::Config::default_path().with_file_name("oxyterm-erreurs.log")
}

fn write_log(msg: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Repart de zéro au-delà de 256 Kio.
    let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024);
    let file = std::fs::OpenOptions::new().create(true).write(true).append(!big).truncate(big).open(&path);
    if let Ok(mut f) = file {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "[{now}] Oxyterm {} : {msg}", env!("CARGO_PKG_VERSION"));
    }
}

/// Windows : boîte de message, sinon l'application disparaît sans rien dire.
fn show_failure(msg: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW};
        let text = format!("Oxyterm s'est arrêté sur une erreur :\n\n{msg}\n\nJournal : {}", log_path().display());
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (text, title) = (wide(&text), wide("Oxyterm"));
        // SAFETY : chaînes UTF-16 terminées par un zéro, valides pendant l'appel.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR | MB_SETFOREGROUND) };
    }
    #[cfg(not(windows))]
    let _ = msg;
}
