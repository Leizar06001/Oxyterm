//! Export et import de la configuration, pour la retrouver sur un autre
//! ordinateur : serveurs (avec leurs rebonds) et tunnels, configurations
//! série, commandes enregistrées. Ni secret (il n'y en a jamais dans la
//! configuration), ni onglets ouverts, ni sessions récentes, ni réglages
//! propres à la machine (éditeur, known_hosts…).
//!
//! Le fichier a les mêmes sections que `config.toml` : on peut aussi importer
//! directement le `config.toml` d'un autre ordinateur.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{Config, SerialProfile, ServerProfile, Snippet};
use crate::tunnel::TunnelSpec;

/// Ce que l'on exporte (ou importe).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parts {
    /// Serveurs SSH et tunnels (un tunnel n'a de sens qu'avec son serveur).
    pub servers: bool,
    pub serial: bool,
    pub snippets: bool,
}

impl Parts {
    pub const ALL: Parts = Parts { servers: true, serial: true, snippets: true };

    pub fn any(self) -> bool {
        self.servers || self.serial || self.snippets
    }
}

/// Contenu d'un fichier d'export (les autres sections d'un `config.toml`
/// sont ignorées à la lecture).
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Bundle {
    #[serde(default, rename = "server", skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<ServerProfile>,
    #[serde(default, rename = "tunnel", skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<TunnelSpec>,
    #[serde(default, rename = "serial_profile", skip_serializing_if = "Vec::is_empty")]
    pub serial_profiles: Vec<SerialProfile>,
    #[serde(default, rename = "snippet", skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<Snippet>,
}

impl Bundle {
    pub fn from_config(config: &Config, parts: Parts) -> Self {
        let mut b = Bundle::default();
        if parts.servers {
            b.servers = config.servers.clone();
            b.tunnels = config.tunnels.clone();
        }
        if parts.serial {
            b.serial_profiles = config.serial_profiles.clone();
        }
        if parts.snippets {
            b.snippets = config.snippets.clone();
        }
        b
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty() && self.tunnels.is_empty() && self.serial_profiles.is_empty() && self.snippets.is_empty()
    }

    /// Résumé : « 3 serveurs, 1 tunnel… ».
    pub fn summary(&self) -> String {
        let mut v = Vec::new();
        for (n, one, many) in [
            (self.servers.len(), "serveur", "serveurs"),
            (self.tunnels.len(), "tunnel", "tunnels"),
            (self.serial_profiles.len(), "configuration série", "configurations série"),
            (self.snippets.len(), "commande", "commandes"),
        ] {
            if n > 0 {
                v.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        }
        if v.is_empty() { "rien".into() } else { v.join(", ") }
    }
}

/// Écrit l'export (droits 0600, comme la configuration).
pub fn export(config: &Config, parts: Parts, path: &Path) -> Result<Bundle> {
    let bundle = Bundle::from_config(config, parts);
    let body = toml::to_string_pretty(&bundle).context("Sérialisation")?;
    let text = format!(
        "# Export de la configuration d'Oxyterm ({}).\n\
         # Fichier > Importer une configuration… sur l'autre ordinateur.\n\
         # Aucun mot de passe n'y figure.\n\n{body}",
        chrono::Local::now().format("%d/%m/%Y %H:%M")
    );
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("Création de {}", dir.display()))?;
    }
    let mut f = crate::sys::private_file()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("Écriture de {}", path.display()))?;
    f.write_all(text.as_bytes()).with_context(|| format!("Écriture de {}", path.display()))?;
    Ok(bundle)
}

pub fn read(path: &Path) -> Result<Bundle> {
    let text = fs::read_to_string(path).with_context(|| format!("Lecture de {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("Fichier invalide : {}", path.display()))
}

/// Bilan d'un import.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub added: Vec<String>,
    /// Déjà présents (même nom, ou même adresse pour un serveur) : laissés tels quels.
    pub skipped: usize,
    /// Clés privées indiquées par un serveur importé mais absentes ici.
    pub missing_keys: Vec<PathBuf>,
    /// Tunnels dont le serveur ne fait pas partie de l'import.
    pub orphan_tunnels: usize,
}

impl Report {
    pub fn message(&self) -> String {
        let mut msg = if self.added.is_empty() {
            "Rien de nouveau à importer".to_string()
        } else {
            format!("Importé : {}", self.added.join(", "))
        };
        if self.skipped > 0 {
            msg.push_str(&format!(" · {} déjà présent(s), laissé(s) tel(s) quel(s)", self.skipped));
        }
        if self.orphan_tunnels > 0 {
            msg.push_str(&format!(" · {} tunnel(s) sans serveur ignoré(s)", self.orphan_tunnels));
        }
        if !self.missing_keys.is_empty() {
            let keys: Vec<String> = self.missing_keys.iter().map(|k| k.display().to_string()).collect();
            msg.push_str(&format!(" · clé(s) absente(s) sur cet ordinateur : {}", keys.join(", ")));
        }
        msg
    }
}

/// Ajoute à `config` ce que le fichier contient de nouveau. Les identifiants
/// sont renumérotés (et les références des tunnels et rebonds suivent) ;
/// rien d'existant n'est modifié.
pub fn merge(config: &mut Config, bundle: Bundle, parts: Parts) -> Report {
    let mut report = Report::default();
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });

    if parts.servers {
        // Ancien identifiant → identifiant ici (nouveau, ou serveur déjà présent).
        let mut ids: HashMap<u64, u64> = HashMap::new();
        let mut added_servers = Vec::new();
        for mut p in bundle.servers {
            let same = config.servers.iter().find(|s| {
                s.name == p.name || (s.host == p.host && s.port == p.port && s.username == p.username)
            });
            if let Some(s) = same {
                ids.insert(p.id, s.id);
                report.skipped += 1;
                continue;
            }
            let old = p.id;
            p.id = config.next_id();
            p.jump_via = None;
            p.jump_alias = None;
            ids.insert(old, p.id);
            if let Some(k) = p.key_path.as_ref().filter(|k| !k.as_os_str().is_empty() && !k.exists()) {
                report.missing_keys.push(k.clone());
            }
            added_servers.push(p.id);
            config.servers.push(p);
        }
        // Rebonds : vers le serveur correspondant ici, sinon supprimés.
        for s in config.servers.iter_mut().filter(|s| added_servers.contains(&s.id)) {
            s.jump = s.jump.and_then(|j| ids.get(&j).copied()).filter(|j| *j != s.id);
        }
        config.resolve_jumps();

        let mut tunnels = 0;
        for mut t in bundle.tunnels {
            let Some(&server) = ids.get(&t.server_id) else {
                report.orphan_tunnels += 1;
                continue;
            };
            if config.tunnels.iter().any(|o| o.name == t.name) {
                report.skipped += 1;
                continue;
            }
            t.id = config.next_tunnel_id();
            t.server_id = server;
            config.tunnels.push(t);
            tunnels += 1;
        }
        if !added_servers.is_empty() {
            report.added.push(count(added_servers.len(), "serveur", "serveurs"));
        }
        if tunnels > 0 {
            report.added.push(count(tunnels, "tunnel", "tunnels"));
        }
    }

    if parts.serial {
        let mut n = 0;
        for mut p in bundle.serial_profiles {
            if config.serial_profiles.iter().any(|o| o.name == p.name) {
                report.skipped += 1;
                continue;
            }
            p.id = config.next_serial_id();
            config.serial_profiles.push(p);
            n += 1;
        }
        if n > 0 {
            report.added.push(count(n, "configuration série", "configurations série"));
        }
    }

    if parts.snippets {
        let mut n = 0;
        for s in bundle.snippets {
            if config.snippets.iter().any(|o| o.name == s.name) {
                report.skipped += 1;
                continue;
            }
            config.snippets.push(s);
            n += 1;
        }
        if n > 0 {
            report.added.push(count(n, "commande", "commandes"));
        }
    }
    report
}

/// Exports et configurations trouvés aux endroits habituels (dossier
/// personnel, Téléchargements, Bureau), du plus récent au plus ancien.
pub fn candidates(home: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for dir in [home.to_path_buf(), home.join("Downloads"), home.join("Téléchargements"), home.join("Desktop"), home.join("Bureau")] {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("oxyterm") && name.ends_with(".toml") {
                let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                found.push((when, e.path()));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).take(8).collect()
}

/// Chemin proposé pour un export : `~/oxyterm-export-AAAAMMJJ.toml`.
pub fn default_export_path(home: &Path) -> PathBuf {
    home.join(format!("oxyterm-export-{}.toml", chrono::Local::now().format("%Y%m%d")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial::SerialSettings;

    fn server(id: u64, name: &str, host: &str, jump: Option<u64>) -> ServerProfile {
        let mut p = ServerProfile::new(id);
        p.name = name.into();
        p.host = host.into();
        p.jump = jump;
        p
    }

    fn source() -> Config {
        let mut c = Config {
            servers: vec![
                server(1, "bastion", "b.example.org", None),
                server(2, "interne", "10.0.0.5", Some(1)),
                server(3, "commun", "c.example.org", None),
            ],
            ..Config::default()
        };
        c.servers[1].key_path = Some("/chemin/inexistant/id_oxyterm".into());
        c.resolve_jumps();
        c.tunnels = vec![TunnelSpec { id: 1, name: "pg".into(), server_id: 2, ..TunnelSpec::default() }];
        c.serial_profiles = vec![SerialProfile {
            id: 1,
            name: "ESP32".into(),
            group: String::new(),
            settings: SerialSettings { port: "/dev/ttyUSB0".into(), ..SerialSettings::default() },
        }];
        c.snippets = vec![Snippet { name: "maj".into(), command: "apt update".into(), run: true }];
        c
    }

    #[test]
    fn export_then_import_on_another_machine() {
        let dir = std::env::temp_dir().join(format!("oxyterm-portable-{}", std::process::id()));
        let path = dir.join("export.toml");
        let src = source();
        let written = export(&src, Parts::ALL, &path).unwrap();
        assert_eq!(written.summary(), "3 serveurs, 1 tunnel, 1 configuration série, 1 commande");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("jump_via"), "le rebond résolu n'est pas écrit");

        // L'autre machine a déjà « commun » (id 1) et un autre serveur.
        let mut dst = Config {
            servers: vec![server(1, "commun", "c.example.org", None), server(2, "perso", "p.lan", None)],
            ..Config::default()
        };
        let report = merge(&mut dst, read(&path).unwrap(), Parts::ALL);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.missing_keys, vec![PathBuf::from("/chemin/inexistant/id_oxyterm")]);
        assert_eq!(dst.servers.len(), 4);
        let id = |name: &str| dst.servers.iter().find(|s| s.name == name).unwrap().id;
        let interne = dst.servers.iter().find(|s| s.name == "interne").unwrap();
        assert_eq!(interne.jump, Some(id("bastion")), "le rebond suit la renumérotation");
        assert_eq!(interne.jump_via.as_ref().map(|j| j.host.as_str()), Some("b.example.org"));
        assert_eq!(dst.tunnels[0].server_id, id("interne"), "le tunnel suit son serveur");
        assert_eq!(dst.serial_profiles[0].settings.port, "/dev/ttyUSB0");
        assert_eq!(dst.snippets.len(), 1);
        let ids: std::collections::HashSet<u64> = dst.servers.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 4, "identifiants uniques");

        // Réimporter n'ajoute rien.
        let again = merge(&mut dst, read(&path).unwrap(), Parts::ALL);
        assert!(again.added.is_empty(), "{again:?}");
        assert_eq!(dst.servers.len(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_export_and_full_config_import() {
        let src = source();
        let only_serial = Bundle::from_config(&src, Parts { servers: false, serial: true, snippets: false });
        assert_eq!(only_serial.summary(), "1 configuration série");
        // Un config.toml complet (avec réglages, onglets…) se lit comme un export.
        let full = toml::to_string_pretty(&src).unwrap();
        let b: Bundle = toml::from_str(&full).unwrap();
        assert_eq!(b.servers.len(), 3);
        // Tunnels sans leur serveur : ignorés.
        let mut dst = Config::default();
        let mut b = Bundle::from_config(&src, Parts::ALL);
        b.servers.retain(|s| s.name != "interne");
        let report = merge(&mut dst, b, Parts::ALL);
        assert_eq!(report.orphan_tunnels, 1);
        assert!(dst.tunnels.is_empty());
        let bastion_jump = dst.servers.iter().find(|s| s.name == "bastion").unwrap().jump;
        assert_eq!(bastion_jump, None);
    }
}
