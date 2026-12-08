# Oxyterm

Client SSH/SFTP graphique pour Linux, écrit en Rust (egui + libssh2), inspiré de MobaXterm.
Première étape : gestion des serveurs, navigation dans les dossiers et transferts de fichiers.

## Fonctionnalités

- **Gestionnaire de serveurs** : ajout, modification, duplication, suppression, groupes, recherche.
  Import en lecture seule des hôtes de `~/.ssh/config` (`HostName`, `User`, `Port`, `IdentityFile`).
- **Connexion rapide** : `utilisateur@hôte:port` dans la barre du haut.
- **Authentification** : agent SSH (toutes les clés chargées sont essayées), clé privée (phrase de
  passe demandée si nécessaire), mot de passe, keyboard-interactive (OTP / 2FA). Le mode
  « Automatique » essaie dans l'ordre : clé du profil, agent, `~/.ssh/id_*`, mot de passe.
- **Vérification des clés d'hôte** via `~/.ssh/known_hosts`, compatible OpenSSH : entrées hachées,
  jokers, `[hôte]:port`, `@revoked`. Si la clé est inconnue, l'empreinte SHA256 s'affiche et doit
  être acceptée. Si la clé a changé, la connexion est refusée avec un avertissement.
  Le fichier n'est jamais réécrit : on y ajoute seulement des lignes.
- **Deux volets côte à côte**, chacun affichant cet ordinateur ou n'importe quel serveur
  (liste en haut du volet, ou clic droit sur un serveur → « Afficher dans le volet gauche / droit ») :
  - barre de chemin éditable, dossier parent, dossier personnel, actualisation ;
  - colonnes triables (nom, taille, date, droits) ;
  - sélection multiple (Ctrl / Maj), filtre, affichage ou non des fichiers cachés.
- **Opérations** : créer un dossier, renommer, supprimer (récursivement, après confirmation),
  modifier les permissions, copier le chemin. Côté local : ouvrir avec l'application par défaut.
- **Transferts** (protocole SFTP) :
  - envoi et téléchargement, récursifs pour les dossiers ;
  - **copie directe d'un serveur à l'autre** quand les deux volets affichent des serveurs : les
    données passent en flux par cette machine (lecture sur l'un, écriture sur l'autre), sans
    fichier temporaire local et sans que les serveurs aient besoin de se joindre ;
  - glisser-déposer entre les volets, y compris sur un sous-dossier ;
  - double-clic sur un fichier, boutons Envoyer / Télécharger / Copier ;
  - file d'attente avec progression, débit, temps restant, annulation et relance ;
  - conservation des dates de modification et des droits ;
  - téléchargement dans un fichier `.part` renommé à la fin ;
  - si le fichier existe : demander, écraser, ignorer, ou écraser s'il est différent.
- Les transferts passent par **une connexion SSH dédiée** : la navigation reste fluide pendant
  un gros transfert. Les mots de passe ne sont gardés qu'en mémoire, le temps de la session.

> Pourquoi SFTP plutôt que SCP ? SCP ne sait ni lister un dossier, ni renommer, ni supprimer.
> SFTP, le sous-système de fichiers de SSH (activé par défaut sur OpenSSH), fait tout cela et
> transfère aussi bien. C'est également ce qu'utilise le navigateur de fichiers de MobaXterm.

## Compilation

Prérequis (Debian/Ubuntu) : Rust ≥ 1.94 et les bibliothèques de développement OpenSSL / libssh2.

```sh
sudo apt install build-essential pkg-config libssl-dev libssh2-1-dev
cargo build --release
./target/release/oxyterm
```

Installation dans `~/.cargo/bin` : `cargo install --path .`

## Utilisation

| Action | Comment |
|---|---|
| Ouvrir une session | double-clic sur un serveur, ou « Connexion rapide » |
| Transférer | glisser d'un volet à l'autre, double-clic sur un fichier, boutons Envoyer / Télécharger / Copier |
| Deux serveurs côte à côte | choisir un serveur dans la liste en haut du volet « Local » |
| Menu contextuel | clic droit sur un fichier ou dossier |
| Actualiser | F5 |
| Renommer | F2 |
| Supprimer | Suppr |
| Dossier parent | Retour arrière, ou double-clic sur `..` |
| Tout sélectionner | Ctrl+A |
| Ouvrir / transférer la sélection | Entrée |

Le glisser-déposer depuis le gestionnaire de fichiers du système fonctionne sous X11 et XWayland.
winit ne le gère pas encore en Wayland natif : utilisez le volet local dans ce cas. Les fichiers
déposés partent vers le volet serveur actif.

## Configuration

`~/.config/oxyterm/config.toml` (droits 0600). Aucun secret n'y est enregistré.

```toml
[settings]
show_hidden = false
conflict_policy = "ask"        # ask | overwrite | skip | overwrite_if_different
connect_timeout_secs = 15
# known_hosts = "/chemin/vers/known_hosts"   # défaut : ~/.ssh/known_hosts

[[server]]
id = 1
name = "Production web"
group = "Production"
host = "203.0.113.10"
port = 22
username = "deploy"
auth = "auto"                  # auto | agent | key | password
key_path = "/home/moi/.ssh/id_ed25519"
remote_dir = "/var/www"        # facultatif (défaut : dossier personnel)
local_dir = "~/projets"        # facultatif
```

La variable `OXYTERM_CONFIG` permet d'utiliser un autre fichier.

## Tests

```sh
cargo test
```

Le test d'intégration `tests/sftp_integration.rs` lance un `sshd` jetable sur 127.0.0.1 (port
libre, clés générées pour l'occasion, sans toucher à `~/.ssh`). Il vérifie :

- l'acceptation d'une clé d'hôte inconnue, puis le refus d'une clé modifiée ;
- l'authentification par clé chiffrée ;
- l'envoi et le téléchargement récursifs, comparés octet par octet ;
- la copie directe entre deux serveurs (arborescence, remplacement, refus d'un conflit, refus de
  copier un dossier dans lui-même) ;
- les conflits, le renommage, chmod et la suppression récursive.

## Architecture

```
src/
├── config.rs      profils, réglages, import ~/.ssh/config
├── knownhosts.rs  vérification / ajout des clés d'hôte (format OpenSSH)
├── ssh.rs         connexion, authentification, opérations SFTP
├── session.rs     thread de navigation (une connexion par volet distant)
├── transfer.rs    file de transferts (thread dédié, une connexion par serveur concerné)
├── prompt.rs      questions des threads réseau vers l'interface
├── fsentry.rs     entrées de fichiers, tri, formatage
└── ui/            interface egui : onglets, volets, dialogues
```

L'interface ne fait jamais d'appel réseau. Elle envoie des commandes aux threads SSH par des
canaux et reçoit leurs événements : listages, erreurs, questions comme un mot de passe, une clé
d'hôte ou un conflit.

## Pistes pour la suite

- Terminal SSH dans un onglet (la structure en onglets / sessions est prévue pour)
- Édition d'un fichier distant avec un éditeur local (téléchargement, puis renvoi à l'enregistrement)
- Mots de passe dans le trousseau du système (Secret Service)
- Tunnels SSH, rebond (ProxyJump), transferts parallèles
- Copie serveur → serveur « en direct » (scp lancé sur le serveur source, avec transfert d'agent),
  quand les deux serveurs peuvent se joindre
