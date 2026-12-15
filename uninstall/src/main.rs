//! Désinstalleur d'Oxyterm pour Windows (`desinstaller-oxyterm.exe`).
//!
//! Oxyterm n'a pas d'installeur : c'est un exécutable posé où l'on veut, qui
//! se met à jour lui-même. Le désinstalleur, placé dans le même dossier,
//! supprime après confirmation :
//! - les exécutables `oxyterm*.exe` de son dossier (dont l'ancienne version
//!   `….old.exe` laissée par une mise à jour) et les dossiers de mise à jour
//!   interrompue `.oxyterm-update-*` ;
//! - les réglages et la liste des serveurs (`%APPDATA%\oxyterm`) ;
//! - les fichiers temporaires (`%LOCALAPPDATA%\oxyterm`) ;
//! - les mots de passe mémorisés par Oxyterm dans le Gestionnaire
//!   d'identification de Windows.
//!
//! Il garde les fichiers de l'utilisateur : clés SSH et `known_hosts` (dossier
//! `.ssh`, partagé avec OpenSSH), journaux de sessions (`oxyterm-logs`).

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(windows)]
fn main() -> ExitCode {
    windows::run()
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!(
        "Ce désinstalleur est pour Windows.\n\
         Linux : « sudo apt remove oxyterm » (paquet .deb), sinon supprimez l'AppImage ou l'exécutable.\n\
         macOS : mettez Oxyterm.app à la corbeille."
    );
    ExitCode::FAILURE
}

/// Ce qui est supprimé : règles communes, vérifiées par les tests sur tout
/// système (le reste ne compile que sous Windows).
#[cfg_attr(not(windows), allow(dead_code))]
mod rules {
    /// Exécutable d'Oxyterm : `oxyterm.exe`, `oxyterm-windows-x86_64.exe`, son
    /// ancienne version `….old.exe`, une copie `oxyterm_old.exe`…
    pub fn is_app_exe(name: &str) -> bool {
        let name = name.to_lowercase();
        name.starts_with("oxyterm") && name.ends_with(".exe")
    }

    /// Dossier de travail d'une mise à jour interrompue (voir `src/update.rs`).
    pub fn is_update_stage(name: &str) -> bool {
        name.starts_with(".oxyterm-update-")
    }

    /// Dossier de données d'Oxyterm (dernier élément « oxyterm ») : garde-fou
    /// avant de le supprimer avec tout son contenu.
    pub fn is_app_data_dir(path: &std::path::Path) -> bool {
        path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("oxyterm"))
    }

    /// Mot de passe ou phrase de passe enregistré par Oxyterm (`src/secrets.rs`) :
    /// le stockage de Windows du crate keyring nomme l'entrée
    /// `<compte>.<service>`, avec le service « oxyterm » et un compte
    /// `password:…` ou `passphrase:…`.
    pub fn is_app_credential(target: &str) -> bool {
        target.ends_with(".oxyterm") && (target.starts_with("password:") || target.starts_with("passphrase:"))
    }

    /// Chemin utilisable entre guillemets dans une ligne de `cmd.exe` (`%`
    /// y serait remplacé, même entre guillemets).
    pub fn cmd_quotable(path: &str) -> bool {
        !path.contains(['%', '"'])
    }
}

#[cfg(windows)]
mod windows {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO,
        MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
    };

    use super::rules::{cmd_quotable, is_app_credential, is_app_data_dir, is_app_exe, is_update_stage};

    pub fn run() -> ExitCode {
        let me = std::env::current_exe().ok();
        let dir = me.as_deref().and_then(Path::parent).map(Path::to_path_buf);

        let running = running_apps();
        if !running.is_empty() {
            message(
                &format!("Oxyterm est ouvert ({}).\n\nFermez-le, puis relancez la désinstallation.", running.join(", ")),
                MB_OK | MB_ICONWARNING,
            );
            return ExitCode::FAILURE;
        }

        let (exes, stages) = match (&dir, &me) {
            (Some(d), Some(me)) => app_files(d, me),
            _ => (Vec::new(), Vec::new()),
        };
        let data = data_dirs();
        let creds = app_credentials();
        if exes.is_empty() && data.is_empty() && creds.is_empty() {
            message(
                "Rien à désinstaller : ni Oxyterm dans ce dossier, ni réglages, ni mot de passe mémorisé.\n\n\
                 Si Oxyterm est dans un autre dossier, placez ce désinstalleur à côté de lui.",
                MB_OK | MB_ICONINFORMATION,
            );
            return ExitCode::SUCCESS;
        }

        let mut text = String::from("Désinstaller Oxyterm de cet ordinateur ?\n\nSeront supprimés :\n");
        let folder = dir.as_deref().map(|d| d.display().to_string()).unwrap_or_default();
        if exes.is_empty() {
            text += &format!(
                "• le programme : aucun exécutable Oxyterm dans {folder}. S'il est ailleurs, supprimez-le à la main \
                 (ou placez ce désinstalleur à côté de lui).\n"
            );
        } else {
            let names: Vec<String> = exes.iter().map(|p| file_name(p)).collect();
            text += &format!("• le programme : {} (dans {folder})\n", names.join(", "));
        }
        for (what, path) in &data {
            text += &format!("• {what} : {}\n", path.display());
        }
        text += &match creds.len() {
            0 => "• mots de passe mémorisés : aucun\n".to_string(),
            n => format!("• les mots de passe mémorisés par Oxyterm ({n}, Gestionnaire d'identification)\n"),
        };
        text += "\nSont gardés : vos clés SSH et le fichier known_hosts (dossier .ssh), les journaux de sessions \
                 (oxyterm-logs).\n\nPour garder la liste des serveurs, utilisez d'abord « Fichier → Exporter la \
                 configuration » d'Oxyterm, ou copiez le fichier config.toml du dossier des réglages.";
        if message(&text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
            return ExitCode::SUCCESS;
        }

        let mut errors = Vec::new();
        for exe in &exes {
            if let Err(e) = fs::remove_file(exe) {
                errors.push(format!("{} : {e}", exe.display()));
            }
        }
        for stage in &stages {
            let _ = fs::remove_dir_all(stage);
        }
        for (_, path) in &data {
            if let Err(e) = fs::remove_dir_all(path) {
                errors.push(format!("{} : {e}", path.display()));
            }
        }
        let failed_creds = creds.iter().filter(|(_, raw)| !delete_credential(raw)).count();
        if failed_creds > 0 {
            errors.push(format!("{failed_creds} mot(s) de passe non supprimé(s) du Gestionnaire d'identification"));
        }

        if errors.is_empty() {
            let mut done = String::from("Oxyterm est désinstallé.");
            if exes.is_empty() {
                done += "\n\nLe programme lui-même n'était pas dans ce dossier : supprimez-le à la main.";
            }
            message(&done, MB_OK | MB_ICONINFORMATION);
            if let Some(me) = &me {
                delete_later(me);
            }
            ExitCode::SUCCESS
        } else {
            message(
                &format!(
                    "Désinstallation incomplète :\n\n• {}\n\nFermez ce qui utiliserait ces fichiers, puis relancez le \
                     désinstalleur.",
                    errors.join("\n• ")
                ),
                MB_OK | MB_ICONERROR,
            );
            ExitCode::FAILURE
        }
    }

    fn file_name(p: &Path) -> String {
        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Exécutables d'Oxyterm et dossiers de mise à jour interrompue de `dir`
    /// (sans le désinstalleur lui-même).
    fn app_files(dir: &Path, me: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut exes, mut stages) = (Vec::new(), Vec::new());
        let Ok(items) = fs::read_dir(dir) else { return (exes, stages) };
        for item in items.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_file() && is_app_exe(&name) && !same_file(&path, me) {
                exes.push(path);
            } else if kind.is_dir() && is_update_stage(&name) {
                stages.push(path);
            }
        }
        exes.sort();
        (exes, stages)
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        }
    }

    /// Dossiers de données d'Oxyterm qui existent : les mêmes chemins que
    /// ceux du programme (`Config::default_path`, `edit::cache_root`).
    fn data_dirs() -> Vec<(&'static str, PathBuf)> {
        let Some(p) = directories::ProjectDirs::from("", "", "oxyterm") else { return Vec::new() };
        let mut out: Vec<(&'static str, PathBuf)> = Vec::new();
        for (what, dir) in [
            ("les réglages et la liste des serveurs", p.config_dir().parent()),
            ("les fichiers temporaires", p.cache_dir().parent()),
        ] {
            let Some(dir) = dir else { continue };
            if is_app_data_dir(dir) && dir.is_dir() && !out.iter().any(|(_, d)| d == dir) {
                out.push((what, dir.to_path_buf()));
            }
        }
        out
    }

    /// Processus d'Oxyterm en cours (noms des exécutables).
    fn running_apps() -> Vec<String> {
        let me = std::process::id();
        let mut names = Vec::new();
        // SAFETY : instantané libéré par CloseHandle ; `entry.dwSize` est
        // renseigné comme l'exige Process32FirstW.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return names;
            }
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut entry) != 0;
            while more {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if entry.th32ProcessID != me && is_app_exe(&name) && !names.contains(&name) {
                    names.push(name);
                }
                more = Process32NextW(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
        }
        names
    }

    /// Identifiants enregistrés par Oxyterm : (nom lisible, nom exact en
    /// UTF-16 terminé par un zéro, pour la suppression).
    fn app_credentials() -> Vec<(String, Vec<u16>)> {
        let mut out = Vec::new();
        let mut count = 0u32;
        let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY : CredEnumerateW renvoie `count` pointeurs valides jusqu'à
        // CredFree ; les noms sont copiés avant la libération.
        unsafe {
            // Échec : aucun identifiant (ERROR_NOT_FOUND) ou accès refusé.
            if CredEnumerateW(std::ptr::null(), 0, &mut count, &mut list) == 0 {
                return out;
            }
            for i in 0..count as usize {
                let cred = &**list.add(i);
                if cred.Type != CRED_TYPE_GENERIC || cred.TargetName.is_null() {
                    continue;
                }
                let mut len = 0;
                while *cred.TargetName.add(len) != 0 {
                    len += 1;
                }
                let raw = std::slice::from_raw_parts(cred.TargetName, len);
                let name = String::from_utf16_lossy(raw);
                if is_app_credential(&name) {
                    out.push((name, raw.iter().copied().chain(std::iter::once(0)).collect()));
                }
            }
            CredFree(list as *const _);
        }
        out
    }

    fn delete_credential(target: &[u16]) -> bool {
        // SAFETY : `target` est terminé par un zéro.
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 }
    }

    fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (text, title) = (wide(text), wide("Désinstaller Oxyterm"));
        // SAFETY : chaînes UTF-16 terminées par un zéro, valides pendant l'appel.
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style | MB_SETFOREGROUND)
        }
    }

    /// Supprime le désinstalleur une fois terminé (un programme en cours ne
    /// peut pas effacer son propre fichier sous Windows) : `cmd.exe`, sans
    /// fenêtre, attend deux secondes puis l'efface.
    fn delete_later(me: &Path) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let path = me.display().to_string();
        if !cmd_quotable(&path) {
            return;
        }
        let cmd = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let _ = std::process::Command::new(cmd)
            .raw_arg(format!("/d /c ping -n 3 127.0.0.1 >nul & del /f /q \"{path}\""))
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::rules::*;
    use std::path::Path;

    #[test]
    fn app_executables() {
        for name in ["oxyterm.exe", "Oxyterm.EXE", "oxyterm-windows-x86_64.exe", "oxyterm-windows-x86_64.old.exe", "oxyterm_old.exe"] {
            assert!(is_app_exe(name), "{name}");
        }
        for name in ["desinstaller-oxyterm.exe", "oxyterm.toml", "monoxyterm.exe", "oxyterm"] {
            assert!(!is_app_exe(name), "{name}");
        }
        assert!(is_update_stage(".oxyterm-update-1234"));
        assert!(!is_update_stage("oxyterm-update-1234"));
    }

    #[test]
    fn data_dir_guard() {
        assert!(is_app_data_dir(Path::new("/x/AppData/Roaming/oxyterm")));
        assert!(is_app_data_dir(Path::new("/x/AppData/Local/Oxyterm")));
        assert!(!is_app_data_dir(Path::new("/x/AppData/Roaming")));
        assert!(!is_app_data_dir(Path::new("/x/AppData/Roaming/oxyterm/config")));
    }

    #[test]
    fn credentials() {
        assert!(is_app_credential("password:moi@serveur:22.oxyterm"));
        assert!(is_app_credential(r"passphrase:C:\Users\moi\.ssh\id_ed25519.oxyterm"));
        assert!(!is_app_credential("password:moi@serveur:22.autre"));
        assert!(!is_app_credential("git:https://github.com"));
        assert!(!is_app_credential("oxyterm"));
    }

    #[test]
    fn cmd_paths() {
        assert!(cmd_quotable(r"C:\Outils\Oxyterm & co\desinstaller-oxyterm.exe"));
        assert!(!cmd_quotable(r"C:\100%\desinstaller-oxyterm.exe"));
    }
}
