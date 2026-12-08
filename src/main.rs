// Sous Windows : application graphique, sans fenêtre de console.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    oxyterm::ui::run()
}
