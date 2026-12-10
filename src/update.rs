//! Mises à jour : dernière version publiée sur GitHub (« Releases »),
//! téléchargement, vérification de l'empreinte SHA-256 et remplacement de
//! l'exécutable, ou de l'application `Oxyterm.app` sous macOS.
//!
//! Publication progressive (CI, push d'un tag `vX.Y.Z`) : la version est
//! créée en pré-version, chaque plateforme y dépose son fichier (voir
//! [`asset_name`]) et sa signature `<fichier>.minisig` dès qu'il est compilé ;
//! quand toutes y sont, `SHA256SUMS` et sa signature `SHA256SUMS.minisig` sont
//! ajoutés et la version devient la dernière publiée. Oxyterm prend la plus
//! récente qui contient déjà son fichier signé (les versions antérieures à
//! 0.2.2 ne lisaient que la dernière publiée et `SHA256SUMS`). Les signatures
//! sont faites avec la clé secrète du dépôt (secret GitHub
//! `MINISIGN_SECRET_KEY`) et vérifiées ici avec la clé publique
//! `.github/minisign.pub`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Dépôt GitHub où sont publiées les versions.
pub const REPO: &str = "Leizar06001/Oxyterm";
/// Version de ce programme.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Fichier des empreintes, au format de `sha256sum`, et sa signature.
const SUMS: &str = "SHA256SUMS";
const SUMS_SIG: &str = "SHA256SUMS.minisig";
/// Clé publique minisign des versions publiées.
const PUBLIC_KEY: &str = include_str!("../.github/minisign.pub");

/// Version publiée plus récente que celle-ci.
#[derive(Clone, Debug)]
pub struct Release {
    /// Numéro, sans le « v » du tag.
    pub version: String,
    /// Notes de version (Markdown de GitHub).
    pub notes: String,
    /// Page de la version sur GitHub.
    pub page: String,
    asset: Option<Asset>,
    /// Signature du fichier de cette plateforme (`<fichier>.minisig`).
    asset_sig: Option<Asset>,
    sums: Option<Asset>,
    sums_sig: Option<Asset>,
}

impl Release {
    /// La version contient un fichier pour cette plateforme et de quoi le
    /// vérifier : sa propre signature, ou les empreintes signées.
    pub fn installable(&self) -> bool {
        self.asset.is_some() && (self.asset_sig.is_some() || (self.sums.is_some() && self.sums_sig.is_some()))
    }
}

#[derive(Clone, Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    draft: bool,
}

/// AppImage en cours d'exécution (variable posée par son lanceur).
fn appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Nom du fichier publié pour cette plateforme.
pub fn asset_name() -> Option<String> {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "linux" if appimage().is_some() => Some(format!("Oxyterm-{arch}.AppImage")),
        "linux" => Some(format!("oxyterm-linux-{arch}")),
        "windows" => Some(format!("oxyterm-windows-{arch}.exe")),
        "macos" => Some(format!("Oxyterm-macos-{}.zip", if arch == "aarch64" { "arm64" } else { arch })),
        _ => None,
    }
}

/// `1.2.3` ou `v1.2.3` → (1, 2, 3). Un suffixe (`-beta.1`, `+build`) est ignoré.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next().unwrap_or(Some(0))?;
    let patch = parts.next().unwrap_or(Some(0))?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// `candidate` est une version plus récente que `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        // TLS et certificats racines du système.
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(format!("Oxyterm/{CURRENT}"))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .new_agent()
}

/// Version plus récente que celle-ci, si elle existe : la plus récente qui
/// contient déjà le fichier signé de cette plateforme (même si les autres
/// plateformes sont encore en cours de publication).
pub fn check() -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=10");
    let mut resp = match agent().get(&url).header("Accept", "application/vnd.github+json").call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(ureq::Error::StatusCode(403 | 429)) => bail!("GitHub limite le nombre de requêtes, réessayez plus tard"),
        Err(e) => bail!("GitHub injoignable : {e}"),
    };
    let list: Vec<ApiRelease> = resp.body_mut().read_json().context("réponse de GitHub illisible")?;
    Ok(pick_release(list, CURRENT, asset_name().as_deref()))
}

/// Parmi les versions publiées, plus récentes que `current` : la plus récente
/// installable sur cette plateforme ; à défaut, la plus récente complète
/// (empreintes publiées), signalée sans pouvoir être installée. Une version
/// en cours de publication sans le fichier de cette plateforme est ignorée.
/// Seuls les tags `vX.Y.Z` comptent : une pré-version de la CI est une
/// version en cours de publication, pas une version d'essai.
fn pick_release(list: Vec<ApiRelease>, current: &str, asset: Option<&str>) -> Option<Release> {
    let mut candidates: Vec<Release> = list
        .into_iter()
        .filter(|r| !r.draft && is_plain_version(&r.tag_name))
        .filter_map(|r| release_from(r, current, asset))
        .collect();
    candidates.sort_by_key(|r| std::cmp::Reverse(parse_version(&r.version)));
    match candidates.iter().position(Release::installable) {
        Some(i) => Some(candidates.swap_remove(i)),
        None => candidates.into_iter().find(|r| r.sums.is_some()),
    }
}

/// `v1.2.3` (sans suffixe comme `-beta`).
fn is_plain_version(tag: &str) -> bool {
    let core = tag.trim().trim_start_matches('v');
    !core.contains(['-', '+']) && parse_version(core).is_some()
}

fn release_from(api: ApiRelease, current: &str, asset: Option<&str>) -> Option<Release> {
    let version = api.tag_name.trim().trim_start_matches('v').to_string();
    if !is_newer(&version, current) {
        return None;
    }
    let find = |name: &str| api.assets.iter().find(|a| a.name == name).cloned();
    Some(Release {
        asset: asset.and_then(find),
        asset_sig: asset.and_then(|a| find(&format!("{a}.minisig"))),
        sums: find(SUMS),
        sums_sig: find(SUMS_SIG),
        version,
        notes: api.body.unwrap_or_default().trim().to_string(),
        page: api.html_url,
    })
}

/// Empreinte attendue pour `name` dans un fichier au format de `sha256sum`.
fn expected_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

/// Vérifie que `data` (le fichier des empreintes) est signé par la clé des
/// versions d'Oxyterm.
fn verify_signature(data: &[u8], signature: &str) -> Result<()> {
    verify_signed(data, signature).map(|_| ())
}

/// Vérifie la signature et renvoie son commentaire signé.
fn verify_signed(data: &[u8], signature: &str) -> Result<String> {
    let key = minisign_verify::PublicKey::decode(PUBLIC_KEY).map_err(|e| anyhow!("clé publique illisible : {e}"))?;
    let sig = minisign_verify::Signature::decode(signature).map_err(|e| anyhow!("signature illisible : {e}"))?;
    key.verify(data, &sig, false).map_err(|_| anyhow!("signature de {SUMS} invalide, mise à jour refusée"))?;
    Ok(sig.trusted_comment().to_string())
}

/// Signature d'un fichier publié : valide, et faite pour ce fichier de cette
/// version (commentaire signé « Oxyterm vX.Y.Z fichier », posé par la CI) :
/// un ancien fichier signé ne peut pas être servi sous un autre numéro.
fn verify_asset(data: &[u8], signature: &str, version: &str, name: &str) -> Result<()> {
    let comment = verify_signed(data, signature).map_err(|_| anyhow!("signature de {name} invalide, fichier abandonné"))?;
    let expected = format!("Oxyterm v{version} {name}");
    if comment != expected {
        bail!("signature de {name} faite pour « {comment} » et non « {expected} », fichier abandonné");
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Télécharge `url` dans `dest` et renvoie l'empreinte SHA-256 du contenu.
fn download(url: &str, size: u64, dest: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<String> {
    let resp = agent().get(url).call().map_err(|e| anyhow!("téléchargement impossible : {e}"))?;
    let total = resp.body().content_length().unwrap_or(size);
    let mut reader = resp.into_body().into_reader();
    let mut file = fs::File::create(dest).with_context(|| format!("écriture impossible : {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).context("téléchargement interrompu")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).with_context(|| format!("écriture impossible : {}", dest.display()))?;
        done += n as u64;
        progress(done, total);
    }
    file.sync_all()?;
    if size > 0 && done != size {
        bail!("téléchargement incomplet ({done} octets sur {size})");
    }
    Ok(hex(&hasher.finalize()))
}

/// Ce qu'il faut lancer pour redémarrer sur la nouvelle version.
#[derive(Clone, Debug)]
pub struct Relaunch(PathBuf);

impl Relaunch {
    pub fn spawn(&self) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        if self.0.extension().is_some_and(|e| e == "app") {
            return Command::new("open").arg("-n").arg(&self.0).spawn().map(|_| ());
        }
        Command::new(&self.0).spawn().map(|_| ())
    }
}

/// Ce qui est remplacé par la nouvelle version.
enum Target {
    /// L'exécutable lui-même.
    Exe(PathBuf),
    /// L'application `….app` qui contient l'exécutable (macOS).
    Bundle(PathBuf),
}

impl Target {
    fn current() -> Result<Self> {
        // AppImage : c'est le fichier AppImage qui est remplacé, pas
        // l'exécutable monté depuis lui.
        if cfg!(target_os = "linux")
            && let Some(image) = appimage()
        {
            return Ok(Target::Exe(image));
        }
        let exe = std::env::current_exe().context("emplacement du programme inconnu")?;
        // Linux : un exécutable remplacé pendant que le programme tourne.
        #[cfg(target_os = "linux")]
        let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from) {
            Some(p) => p,
            None => exe,
        };
        #[cfg(unix)]
        let exe = exe.canonicalize().unwrap_or(exe);
        Ok(match bundle_of(&exe) {
            Some(app) if cfg!(target_os = "macos") => Target::Bundle(app),
            _ => Target::Exe(exe),
        })
    }

    fn path(&self) -> &Path {
        match self {
            Target::Exe(p) | Target::Bundle(p) => p,
        }
    }

    /// Dossier de travail sur le même disque que la cible (renommages atomiques).
    fn stage_dir(&self) -> Result<PathBuf> {
        let parent = self.path().parent().ok_or_else(|| anyhow!("dossier du programme inconnu"))?;
        let stage = parent.join(format!(".oxyterm-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir(&stage)
            .with_context(|| format!("pas le droit d'écrire dans {} (installez la mise à jour à la main)", parent.display()))?;
        Ok(stage)
    }
}

/// `/…/Oxyterm.app/Contents/MacOS/oxyterm` → `/…/Oxyterm.app`.
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let ok = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    ok.then(|| app.to_path_buf())
}

/// Télécharge la version, vérifie son empreinte et l'installe à la place de
/// celle-ci (le programme en cours continue de tourner). `progress(reçus, total)`.
pub fn install(release: &Release, progress: &mut dyn FnMut(u64, u64)) -> Result<Relaunch> {
    let asset = release
        .asset
        .as_ref()
        .ok_or_else(|| anyhow!("la version {} ne contient pas de fichier pour cette plateforme", release.version))?;
    let fetch = |a: &Asset| {
        agent()
            .get(&a.browser_download_url)
            .call()
            .and_then(|mut r| r.body_mut().read_to_string())
            .map_err(|e| anyhow!("lecture de {} impossible : {e}", a.name))
    };
    // Vérification : signature du fichier lui-même, sinon son empreinte tirée
    // de SHA256SUMS signé (versions publiées avant la publication progressive).
    let check = match &release.asset_sig {
        Some(sig) => Check::Signature(fetch(sig)?),
        None => {
            let unsigned = || anyhow!("la version {} n'est pas signée", release.version);
            let sums = release.sums.as_ref().ok_or_else(unsigned)?;
            let sig = release.sums_sig.as_ref().ok_or_else(unsigned)?;
            let sums_text = fetch(sums)?;
            verify_signature(sums_text.as_bytes(), &fetch(sig)?)?;
            Check::Sum(expected_sum(&sums_text, &asset.name).ok_or_else(|| anyhow!("{} absent de {SUMS}", asset.name))?)
        }
    };

    let target = Target::current()?;
    let stage = target.stage_dir()?;
    let result = (|| {
        let file = stage.join(&asset.name);
        let digest = download(&asset.browser_download_url, asset.size, &file, progress)?;
        match &check {
            Check::Sum(expected) if digest != *expected => bail!("empreinte SHA-256 incorrecte, fichier abandonné"),
            Check::Sum(_) => {}
            Check::Signature(sig) => {
                let data = fs::read(&file).with_context(|| format!("relecture de {}", file.display()))?;
                verify_asset(&data, sig, &release.version, &asset.name)?;
            }
        }
        put_in_place(&target, &file, &stage)
    })();
    let _ = fs::remove_dir_all(&stage);
    result?;
    Ok(Relaunch(target.path().to_path_buf()))
}

/// Moyen de vérifier le fichier téléchargé.
enum Check {
    /// Signature minisign du fichier.
    Signature(String),
    /// Empreinte SHA-256 attendue (SHA256SUMS signé).
    Sum(String),
}

#[cfg(not(target_os = "macos"))]
fn put_in_place(target: &Target, file: &Path, _stage: &Path) -> Result<()> {
    replace_exe(target.path(), file)
}

/// macOS : le fichier publié est l'application zippée.
#[cfg(target_os = "macos")]
fn put_in_place(target: &Target, zip: &Path, stage: &Path) -> Result<()> {
    let out = stage.join("extrait");
    let status = Command::new("/usr/bin/ditto")
        .arg("-x")
        .arg("-k")
        .arg(zip)
        .arg(&out)
        .status()
        .context("ditto introuvable")?;
    if !status.success() {
        bail!("archive illisible");
    }
    let new_app = out.join("Oxyterm.app");
    let new_exe = new_app.join("Contents/MacOS/oxyterm");
    if !new_exe.is_file() {
        bail!("archive inattendue : Oxyterm.app introuvable");
    }
    match target {
        Target::Exe(exe) => replace_exe(exe, &new_exe),
        Target::Bundle(app) => {
            let old = stage.join("ancienne.app");
            fs::rename(app, &old).with_context(|| format!("remplacement de {} impossible", app.display()))?;
            if let Err(e) = fs::rename(&new_app, app) {
                let _ = fs::rename(&old, app);
                return Err(e).with_context(|| format!("remplacement de {} impossible", app.display()));
            }
            Ok(())
        }
    }
}

/// Remplace l'exécutable par `new` (même disque).
fn replace_exe(exe: &Path, new: &Path) -> Result<()> {
    let fail = || format!("remplacement de {} impossible", exe.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new, fs::Permissions::from_mode(0o755)).with_context(fail)?;
        // Le programme en cours garde l'ancien fichier ouvert jusqu'à sa fin.
        fs::rename(new, exe).with_context(fail)?;
    }
    #[cfg(windows)]
    {
        // Un exécutable en cours peut être renommé mais pas écrasé.
        let old = old_exe(exe);
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old).with_context(fail)?;
        if let Err(e) = fs::rename(new, exe) {
            let _ = fs::rename(&old, exe);
            return Err(e).with_context(fail);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn old_exe(exe: &Path) -> PathBuf {
    exe.with_extension("old.exe")
}

/// Au lancement : efface l'ancien exécutable laissé par une mise à jour (Windows).
pub fn cleanup() {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(old_exe(&exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.10"), Some((0, 10, 0)));
        assert_eq!(parse_version("2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("abc"), None);
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v0.10.0", "0.9.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("n'importe quoi", "0.1.0"));
    }

    #[test]
    fn sums_file() {
        let text = "abc123  oxyterm-linux-x86_64\nDEF456 *oxyterm-windows-x86_64.exe\n\n";
        assert_eq!(expected_sum(text, "oxyterm-linux-x86_64").as_deref(), Some("abc123"));
        assert_eq!(expected_sum(text, "oxyterm-windows-x86_64.exe").as_deref(), Some("def456"));
        assert_eq!(expected_sum(text, "oxyterm"), None);
    }

    #[test]
    fn release_assets() {
        let api: ApiRelease = serde_json::from_str(
            r#"{"tag_name":"v9.0.0","body":" Notes ","html_url":"https://example.invalid/r",
                "assets":[{"name":"oxyterm-linux-x86_64","browser_download_url":"https://example.invalid/a","size":3},
                          {"name":"SHA256SUMS","browser_download_url":"https://example.invalid/s","size":1},
                          {"name":"SHA256SUMS.minisig","browser_download_url":"https://example.invalid/g","size":1}]}"#,
        )
        .unwrap();
        let r = release_from(api, "0.1.0", Some("oxyterm-linux-x86_64")).unwrap();
        assert_eq!(r.version, "9.0.0");
        assert_eq!(r.notes, "Notes");
        assert!(r.installable());

        let api: ApiRelease = serde_json::from_str(r#"{"tag_name":"v9.0.0","html_url":"x","assets":[]}"#).unwrap();
        assert!(!release_from(api, "0.1.0", Some("oxyterm-linux-x86_64")).unwrap().installable());
        let api: ApiRelease = serde_json::from_str(r#"{"tag_name":"v0.1.0","html_url":"x"}"#).unwrap();
        assert!(release_from(api, "0.1.0", None).is_none(), "même version : rien à faire");
    }

    /// Version de la liste de GitHub, avec ces fichiers.
    fn api(tag: &str, files: &[&str]) -> ApiRelease {
        let assets: Vec<String> = files
            .iter()
            .map(|f| format!(r#"{{"name":"{f}","browser_download_url":"https://example.invalid/{f}","size":1}}"#))
            .collect();
        serde_json::from_str(&format!(r#"{{"tag_name":"{tag}","html_url":"x","assets":[{}]}}"#, assets.join(","))).unwrap()
    }

    #[test]
    fn progressive_releases() {
        const LINUX: &str = "oxyterm-linux-x86_64";
        let full = [LINUX, "oxyterm-windows-x86_64.exe", SUMS, SUMS_SIG];
        let pick = |list: Vec<ApiRelease>| pick_release(list, "0.2.1", Some(LINUX)).map(|r| (r.version.clone(), r.installable()));
        // En cours de publication, mais le fichier signé de cette plateforme est là.
        assert_eq!(pick(vec![api("v0.2.3", &[LINUX, "oxyterm-linux-x86_64.minisig"]), api("v0.2.2", &full)]), Some(("0.2.3".into(), true)));
        // En cours sans ce fichier : la précédente, complète.
        assert_eq!(pick(vec![api("v0.2.3", &["Oxyterm-macos-arm64.zip"]), api("v0.2.2", &full)]), Some(("0.2.2".into(), true)));
        // En cours sans ce fichier, rien d'autre : rien à signaler.
        assert_eq!(pick(vec![api("v0.2.3", &["Oxyterm-macos-arm64.zip", "Oxyterm-macos-arm64.zip.minisig"])]), None);
        // Complète mais sans fichier pour ce système : signalée, non installable.
        assert_eq!(pick(vec![api("v0.2.3", &["oxyterm-windows-x86_64.exe", SUMS, SUMS_SIG])]), Some(("0.2.3".into(), false)));
        // Fichier sans signature : pas installable.
        assert_eq!(pick(vec![api("v0.2.3", &[LINUX])]), None);
        // Brouillons, étiquettes d'essai et versions anciennes : ignorés.
        let mut draft = api("v0.3.0", &full);
        draft.draft = true;
        assert_eq!(pick(vec![draft, api("v0.4.0-beta", &full), api("v0.2.1", &full), api("v0.1.0", &full)]), None);
    }

    #[test]
    fn app_bundle() {
        assert_eq!(
            bundle_of(Path::new("/Applications/Oxyterm.app/Contents/MacOS/oxyterm")),
            Some(PathBuf::from("/Applications/Oxyterm.app"))
        );
        assert_eq!(bundle_of(Path::new("/home/moi/.cargo/bin/oxyterm")), None);
    }

    #[cfg(unix)]
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxyterm-update-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn exe_is_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("exe");
        let (exe, new) = (dir.join("oxyterm"), dir.join("nouveau"));
        fs::write(&exe, "ancien").unwrap();
        fs::write(&new, "nouveau").unwrap();
        replace_exe(&exe, &new).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "nouveau");
        assert_eq!(fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(!new.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Application zippée comme le fait `macos/build-app.sh` (`ditto`).
    #[cfg(target_os = "macos")]
    #[test]
    fn app_bundle_is_replaced_from_zip() {
        let dir = temp_dir("app");
        let make_app = |root: &Path, content: &str| {
            let macos = root.join("Oxyterm.app/Contents/MacOS");
            fs::create_dir_all(&macos).unwrap();
            fs::write(macos.join("oxyterm"), content).unwrap();
        };
        make_app(&dir.join("publiee"), "nouveau");
        let zip = dir.join("Oxyterm-macos-arm64.zip");
        let ok = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(dir.join("publiee/Oxyterm.app"))
            .arg(&zip)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let apps = dir.join("Applications");
        make_app(&apps, "ancien");
        let app = apps.join("Oxyterm.app");
        let target = Target::Bundle(app.clone());
        let stage = target.stage_dir().unwrap();
        put_in_place(&target, &zip, &stage).unwrap();
        fs::remove_dir_all(&stage).unwrap();
        assert_eq!(fs::read_to_string(app.join("Contents/MacOS/oxyterm")).unwrap(), "nouveau");
        assert_eq!(fs::read_dir(&apps).unwrap().count(), 1, "rien d'autre ne reste à côté de l'application");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Interroge vraiment GitHub : `cargo test -- --ignored github_answers`.
    #[test]
    #[ignore = "accès réseau"]
    fn github_answers() {
        check().unwrap();
    }

    /// Signature d'essai faite avec la clé secrète des versions (message
    /// « oxyterm-test\\n ») : la clé publique intégrée la reconnaît.
    const TEST_SIGNATURE: &str = "untrusted comment: signature from rsign secret key\nRUR5Ekbi8kU3DqzZdWIo8o8xtpeC2I7xE45VIShXIKY/cyzimbIak1JVeminQrYAFlQXWT05BIyuty7jfumPAHK2c/uNfUpyxwQ=\ntrusted comment: essai\n39nTMlwwBclkoUUAA3Vf9TUym0V0to/asbzy3qrLktR0wd7decGi/kGCcxEljP1fG+yP+tTF0aFGWAUqCfwsBg==";

    /// Signature d'essai d'un fichier publié, faite avec la clé des versions
    /// et le commentaire que pose la CI (contenu « contenu du fichier »).
    const TEST_ASSET_SIGNATURE: &str = "untrusted comment: signature from rsign secret key\nRUR5Ekbi8kU3Dvad13a0TmkTqerKpvy6x5I83tBF0bhSKMpehaY2swh6JfKmSWEq8yJLVLIGlwiV+vOuAqA1g7O7M/868XZ0AwQ=\ntrusted comment: Oxyterm v9.9.9 fichier-essai\nGj30f536naUiNZ/8Em8jMTacqTFUpdgv51/T45h9Bs1YX/biAzWRhvoms6DY/Cp6FljzFf6RiGi1mLU/c50RBQ==";

    #[test]
    fn asset_signature_is_bound_to_version_and_file() {
        verify_asset(b"contenu du fichier", TEST_ASSET_SIGNATURE, "9.9.9", "fichier-essai").unwrap();
        assert!(verify_asset(b"contenu du fichier", TEST_ASSET_SIGNATURE, "9.9.8", "fichier-essai").is_err(), "autre version");
        assert!(verify_asset(b"contenu du fichier", TEST_ASSET_SIGNATURE, "9.9.9", "autre-fichier").is_err(), "autre fichier");
        assert!(verify_asset(b"contenu modifie", TEST_ASSET_SIGNATURE, "9.9.9", "fichier-essai").is_err(), "contenu modifié");
        // Signature d'essai : commentaire signé « essai ».
        let comment = verify_signed(b"oxyterm-test\n", TEST_SIGNATURE).unwrap();
        assert_eq!(comment, "essai");
        let err = verify_asset(b"oxyterm-test\n", TEST_SIGNATURE, "0.2.3", "oxyterm-linux-x86_64").unwrap_err();
        assert!(format!("{err}").contains("Oxyterm v0.2.3 oxyterm-linux-x86_64"), "{err}");
        assert!(verify_asset(b"autre contenu", TEST_SIGNATURE, "0.2.3", "x").is_err());
    }

    #[test]
    fn release_signature() {
        verify_signature(b"oxyterm-test\n", TEST_SIGNATURE).unwrap();
        assert!(verify_signature(b"oxyterm-test modifie\n", TEST_SIGNATURE).is_err());
        assert!(verify_signature(b"oxyterm-test\n", "n'importe quoi").is_err());
    }

    #[test]
    fn digest_is_lowercase_hex() {
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
