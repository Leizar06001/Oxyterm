// Sous Windows : application graphique, sans fenêtre de console.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    // Avant tout thread : modifie l'environnement du processus.
    oxyterm::sys::adopt_login_shell_path();
    oxyterm::ui::run()
}
