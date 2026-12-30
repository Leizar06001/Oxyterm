# Oxyterm

Client SSH/SFTP graphique pour Linux (Windows et macOS : expérimental), écrit en Rust
(egui + libssh2), inspiré de MobaXterm :
gestion des serveurs, terminal SSH et local, navigation et transferts de fichiers (y compris
d'un serveur à l'autre), édition à distance, tunnels SSH et terminal série.

## Fonctionnalités

- **Accueil** : une carte par type de session (fichiers SFTP, fichiers + terminal, terminal SSH,
  terminal local, port série, tunnels), les sessions récentes, la connexion rapide et la
  configuration. Le bouton « ➕ » de la barre d'onglets propose les mêmes choix partout.
- **Liste de gauche à onglets** : « SSH » (serveurs), « Série » (configurations enregistrées et
  ports détectés, avec une pastille verte quand l'appareil est branché) et « Tunnels » (état,
  démarrage et arrêt d'un clic). Chacun a sa recherche et son menu contextuel. Ouverte au
  lancement et quand plus aucun onglet n'est ouvert, la liste se replie d'elle-même à
  l'ouverture d'un onglet en un bandeau d'icônes (», 🖧, 🔌, 🔀) qui la rouvre ; « « » la replie
  à la main, « 📌 » la fixe (elle ne se replie plus d'elle-même).
- **Gestionnaire de serveurs** : ajout, modification, duplication, suppression, groupes, recherche.
  Import en lecture seule des hôtes de `~/.ssh/config` (`HostName`, `User`, `Port`, `IdentityFile`,
  `ProxyJump`). Le fichier est suivi : un hôte qui y est ajouté apparaît de lui-même dans la liste
  (préférences, section Connexion, pour l'arrêter). Un serveur supprimé dans Oxyterm ne revient pas,
  sauf avec « 📥 Importer ».
- **Rebond (ProxyJump)** : un serveur peut passer par un autre serveur enregistré (bastion), choisi
  dans sa fiche ; les rebonds s'enchaînent (A par B, B par C). Fichiers, transferts, terminal et
  tunnels passent tous par le rebond ; ses identifiants ne sont demandés qu'une fois par onglet.
- **Transfert de l'agent SSH** (`ssh -A`, option de la fiche du serveur, macOS et Linux) : dans le
  terminal, `git`, `ssh`… utilisent les clés de l'agent de cet ordinateur sans qu'elles le
  quittent. À réserver aux serveurs de confiance.
- **Connexion rapide** : `utilisateur@hôte:port` dans la barre du haut ou sur l'accueil.
- **Palette de commandes** (Cmd/Ctrl+Maj+P, ou Outils) : taper quelques lettres ouvre un serveur
  (fichiers, terminal, fichiers + terminal), une configuration série, un port détecté, un onglet
  ouvert, démarre ou arrête un tunnel, ou lance une action (préférences, nouvelle clé…). Les
  accents et l'ordre des mots ne comptent pas.
- **Clés SSH** : clic droit sur un serveur → « Installer une clé SSH… » crée une clé Ed25519 (ou en
  choisit une de `~/.ssh`), l'ajoute à `~/.ssh/authorized_keys` du serveur (comme `ssh-copy-id`,
  le mot de passe est demandé une dernière fois), vérifie qu'une connexion par la seule clé
  fonctionne, puis règle le serveur pour l'utiliser. Une clé existante n'est jamais écrasée ;
  avec une phrase de passe, elle est chiffrée (format OpenSSH). Fichier → « Créer une clé SSH… »
  pour la créer seulement.
- **Export / import de la configuration** (menu Fichier) : serveurs avec leurs rebonds et
  tunnels, configurations série, commandes enregistrées, dans un fichier à reprendre sur un autre
  ordinateur (jamais de mot de passe). L'import ajoute ce qui manque sans rien modifier
  (identifiants renumérotés, doublons ignorés) et accepte aussi le `config.toml` d'un autre
  ordinateur ; les clés privées absentes de cet ordinateur sont signalées.
- **Onglets** en badges (pastille d'état, titre et croix de fermeture ensemble) : clic du milieu
  pour fermer, clic droit pour reconnecter, dupliquer ou fermer les
  autres ; Ctrl+Tab et Ctrl+Maj+Tab pour passer de l'un à l'autre. Les onglets ouverts à la
  fermeture (fichiers avec leurs dossiers, terminaux, ports série) sont rouverts au lancement
  suivant, y compris après une mise à jour (désactivable dans Fichier → Préférences).
- **Authentification** : agent SSH (toutes les clés chargées sont essayées), clé privée (phrase de
  passe demandée si nécessaire), mot de passe, keyboard-interactive (OTP / 2FA). Le mode
  « Automatique » essaie dans l'ordre : clé du profil, agent, `~/.ssh/id_*`, mot de passe.
- **Vieux serveurs** (dropbear des routeurs et cartes embarquées) : la clé d'hôte `ssh-rsa`
  (SHA-1), les clés RSA signées en SHA-1 et le contrôle `hmac-sha1` restent acceptés, en dernier
  choix seulement (comme `HostKeyAlgorithms +ssh-rsa` d'OpenSSH). libssh2 les désactive par défaut
  depuis la version 1.11.1 : `.cargo/config.toml` les réactive à la compilation, et un test le
  vérifie.
- **Vérification des clés d'hôte** via `~/.ssh/known_hosts`, compatible OpenSSH : entrées hachées,
  jokers, `[hôte]:port`, `@revoked`. Si la clé est inconnue, l'empreinte SHA256 s'affiche et doit
  être acceptée. Si la clé a changé (machine réinstallée ou remplacée, ou connexion interceptée),
  une alerte montre l'ancienne et la nouvelle empreinte : « Annuler », ou « Remplacer la clé et se
  connecter », qui retire l'ancienne entrée comme `ssh-keygen -R` (copie de l'ancien fichier en
  `known_hosts.old`) et enregistre la nouvelle. Sinon, on ne fait qu'ajouter des lignes au fichier.
- **Deux volets côte à côte**, chacun affichant cet ordinateur ou n'importe quel serveur
  (liste en haut du volet, ou clic droit sur un serveur → « Afficher dans le volet gauche / droit ») :
  - barre de chemin éditable, dossier parent, dossier personnel, actualisation ;
  - ⭐ dossiers favoris, propres à chaque serveur enregistré et à cet ordinateur : aller à un
    favori, ajouter ou retirer le dossier affiché ;
  - colonnes triables (nom, taille, date, droits), redimensionnables sauf « Nom » qui prend la
    place restante ; dans un volet étroit, toutes les colonnes restent et la liste défile
    horizontalement (Maj + molette, ou glisser à deux doigts sur un pavé tactile) ;
  - **disposition libre** : chaque fenêtre de l'onglet (les deux explorateurs, le terminal) a une
    poignée ☰ ; la glisser sur le bord d'une autre fenêtre l'y accole (à gauche, à droite, au-dessus,
    en dessous), au centre les échange (Échap annule ; un aperçu montre la place). Menu
    « ☰ Disposition » : « Enregistrer comme disposition par défaut » (reprise par les nouveaux
    onglets), revenir à celle-ci, ou à celle d'origine ;
  - les séparations entre fenêtres se glissent (les proportions sont gardées quand la fenêtre
    change) ; un double-clic redonne des parts égales ;
  - sélection multiple (Ctrl / Maj), filtre, affichage ou non des fichiers cachés ;
  - « ↔ Inverser » échange le contenu des deux explorateurs (connexions, dossiers, sélections et
    largeurs sont gardés) ; la flèche du bouton de transfert suit la place de l'autre explorateur ;
  - « 🖥 Terminal » ouvre un terminal à côté des fichiers (à droite, ou en bas : bouton ⬇ / ➡),
    sur le serveur du volet actif et sans redemander le mot de passe ; les deux volets reprennent
    alors des largeurs égales. Le bouton 📂 y fait un `cd` vers le dossier affiché ; la liste en
    tête du terminal change de serveur. « 💻 Volet local » masque les fichiers de cet ordinateur
    pour ne garder que le serveur et son terminal ;
  - « Fichiers + terminal » (accueil, ➕ ou clic droit sur un serveur) ouvre les deux d'un coup :
    le terminal démarre une fois les fichiers connectés, avec la même authentification.
- **Opérations** : créer un dossier, renommer, supprimer (récursivement, après confirmation),
  modifier les permissions, copier le chemin. Côté local : ouvrir avec l'application par défaut.
- **Transferts** (protocole SFTP) :
  - envoi et téléchargement, récursifs pour les dossiers ;
  - **copie directe d'un serveur à l'autre** quand les deux volets affichent des serveurs : les
    données passent en flux par cette machine (lecture sur l'un, écriture sur l'autre), sans
    fichier temporaire local et sans que les serveurs aient besoin de se joindre ;
  - glisser-déposer entre les volets, y compris sur un sous-dossier ;
  - double-clic sur un fichier, boutons Envoyer / Télécharger / Copier ;
  - **plusieurs fichiers à la fois** (4 par défaut, réglable de 1 à 8 dans Fichier → Préférences) :
    chacun sur sa propre connexion, ouverte avec les identifiants déjà donnés (jamais de nouvelle
    question : sinon, un fichier à la fois). Beaucoup plus rapide pour de nombreux petits fichiers
    ou sur une liaison lointaine. Une seule question de conflit à la fois ; « pour tous » vaut pour
    toutes les connexions ;
  - file d'attente avec progression, débit, temps restant, annulation et relance ;
  - conservation des dates de modification et des droits ;
  - téléchargement dans un fichier `.part` renommé à la fin ; si la connexion est perdue, ce
    début est gardé et « Relancer » reprend le téléchargement à sa suite (si le fichier distant
    n'a pas changé entre-temps) ;
  - si le fichier existe : demander, écraser, ignorer, ou écraser s'il est différent.
- Les transferts passent par **des connexions SSH dédiées** : la navigation reste fluide pendant
  un gros transfert.
- **Comparer les dossiers** (bouton « ⚖ Comparer » au-dessus des volets) : les dossiers des deux
  volets (cet ordinateur ou des serveurs) sont comparés, sous-dossiers compris (taille, date à la
  seconde près ; liens symboliques non suivis). La liste montre ce qui n'existe que d'un côté, ce
  qui est plus récent d'un côté, ce qui diffère par la taille. Chaque ligne a son sens de copie
  (➡, ⬅ ou rien), proposé d'office ; « Synchroniser » met les copies dans la file de transferts
  habituelle (la règle « si le fichier existe » s'applique). Rien n'est jamais supprimé.
- **Mots de passe mémorisés** : la case « Mémoriser dans le trousseau du système » de la fenêtre
  de mot de passe (ou de phrase de passe d'une clé) l'enregistre dans le trousseau du système :
  GNOME Keyring ou KWallet (Secret Service) sous Linux, Trousseau sous macOS, Gestionnaire
  d'identification sous Windows. Il n'est alors plus demandé. Jamais dans le fichier de
  configuration. Un mot de passe mémorisé refusé par le serveur est retiré du trousseau ; clic
  droit sur un serveur → « Oublier le mot de passe mémorisé » le retire aussi. Sans la case, le
  mot de passe n'est gardé qu'en mémoire, le temps de la session.
- **Édition d'un fichier distant avec un éditeur local** (clic droit → « Modifier avec l'éditeur
  local ») : le fichier est téléchargé dans `~/.cache/oxyterm/edit` (macOS :
  `~/Library/Caches/oxyterm/edit`), ouvert dans l'éditeur, et
  renvoyé à chaque enregistrement. Si le fichier a changé sur le serveur entre-temps, Oxyterm
  demande avant d'écraser. L'éditeur se règle dans Fichier → Préférences (vide : application
  par défaut du bureau). Sous macOS, `Oxyterm.app` reprend au lancement le `PATH` du shell de
  connexion : `code`, `subl`… sont trouvés comme dans un terminal.
- **Terminal SSH** (accueil, ➕, clic droit sur un serveur ou bouton 🖥 sous la liste) et
  **terminal local** (accueil, ➕ ou Outils → Terminal local, avec votre shell ; PowerShell dans
  une pseudo-console ConPTY sous Windows) :
  - émulation xterm complète (`alacritty_terminal`) : 256 couleurs et couleurs 24 bits, écran
    alternatif (`vim`, `htop`, `less`), collage encadré, titre de fenêtre, historique de 10 000
    lignes, molette transmise aux programmes plein écran ;
  - la taille du terminal suit celle de la fenêtre ;
  - **maintien de la connexion** : sans trafic, un message part vers le serveur toutes les 30 s
    (préférences, section Connexion ; 0 pour ne jamais en envoyer), pour que box et pare-feu ne
    coupent pas un terminal inactif. Le serveur y répond toujours : sans réponse à trois messages
    de suite, le terminal affiche « connexion perdue » au lieu de rester figé (comme
    `ServerAliveInterval` et `ServerAliveCountMax` d'OpenSSH). L'explorateur de fichiers, les
    tunnels et les rebonds envoient les mêmes messages ;
  - **souris** pour les programmes qui la demandent (`htop`, `mc`, `vim` avec `mouse=a`, `tmux`) :
    clics, glisser, molette, aux formats SGR, UTF-8 ou historique ; Maj+clic garde la sélection et
    le menu du terminal ;
  - **⊞ Scinder** : jusqu'à quatre terminaux dans un même onglet (côte à côte, puis en grille), sur
    la même machine et sans redemander le mot de passe ; le terminal actif est encadré, « 🗙 » en
    ferme un ; utile avec 📡 l'envoi simultané ;
  - **📊 surveillance** du serveur sous un terminal SSH : processeur, mémoire, disque `/`, charge
    et durée de fonctionnement, relevés toutes les 3 s dans `/proc` (serveurs Linux) par une
    connexion à part qui réutilise les identifiants du terminal et ne pose jamais de question
    (sinon la barre ne s'affiche pas) ; 📊 l'active ou la désactive pour tous les terminaux ;
  - **⏺ Journal** : la session (texte affiché, sans couleurs ni séquences d'échappement) est
    écrite dans `~/oxyterm-logs/ssh-<serveur>-<date>.log` ;
  - police : Cmd/Ctrl + `+` / `−` / `0` (commune à tous les terminaux et enregistrée) ; couleurs :
    Sombre, Clair, Solarized ou Gruvbox (Fichier → Préférences) ;
  - recherche dans l'historique : Cmd+F sous macOS, Ctrl+Maj+F ailleurs (Ctrl+F reste au shell),
    ou clic droit → Rechercher ; Entrée pour le résultat plus ancien, Maj+Entrée plus récent ;
  - liens : Cmd/Ctrl + clic ouvre une adresse `http(s)://` ou un lien OSC 8 (soulignés au survol
    avec Cmd/Ctrl) ;
  - ⚡ commandes enregistrées (aussi dans le terminal série) : envoyées d'un clic, exécutées ou
    seulement tapées, une par ligne ; « Gérer les commandes… » les modifie ;
  - 📡 envoi simultané : ce qui est tapé dans un terminal marqué part aussi dans tous les autres
    terminaux marqués (Outils : tous à la fois) ; la barre d'état le signale ;
  - « Relancer » (ou Entrée une fois la session terminée) rouvre une session sans redemander le
    mot de passe ; « Fichiers » ouvre le même serveur dans un onglet SFTP ;
  - si l'affichage ne suit pas (un `cat` énorme), le serveur est freiné au lieu de remplir la
    mémoire.
- **Tunnels SSH** (onglet « Tunnels » de la liste de gauche ; « 📜 Détails et journal » ouvre la
  page complète) :
  - local (`-L`) : un port de cette machine mène à un service vu depuis le serveur ;
  - distant (`-R`) : un port ouvert sur le serveur mène à un service de cette machine ;
  - dynamique (`-D`) : proxy SOCKS 4a / 5 local dont les connexions sortent par le serveur ;
  - démarrage automatique au lancement, connexions ouvertes et volume échangé, journal ;
  - une connexion SSH par tunnel ; un tunnel inactif répond aux sondes du serveur
    (`ClientAliveInterval`) et reste ouvert.
- **Terminal série** (onglet « Série » de la liste de gauche, accueil ou ➕) pour la console d'une
  carte (Arduino, ESP32, routeur, U-Boot, Zephyr…) :
  - **configurations enregistrées** : nom, groupe, port, vitesse, format, touche Entrée, écho,
    horodatage. Double-clic pour ouvrir et se connecter ; « 💾 » dans l'onglet enregistre les
    réglages en cours. Une configuration garde son port : si l'appareil est débranché, rien
    n'est ouvert à sa place ;
  - détection des ports USB avec le nom du produit, chemin libre (`/dev/ttyS0`, `/dev/rfcomm0`…) ;
  - vitesse et format (bits, parité, stop, contrôle de flux), modifiables port ouvert ;
  - lignes DTR et RTS, break, fin de ligne envoyée par Entrée (CR, LF, CR+LF), écho local ;
  - horodatage : l'heure de réception (à la milliseconde) au début de chaque ligne ;
  - **📈 Traceur** : les nombres de chaque ligne reçue deviennent des courbes sous le terminal,
    comme le traceur de l'IDE Arduino (`21.5 40`, `temp:21.5,hum:40`, `temp=21.5`,
    `Température : 21.5 °C`) ; durée affichée, figer, masquer une courbe, copier les mesures en
    CSV ;
  - « Hex » : données reçues en hexadécimal, 16 octets par ligne suivis de leur texte, et champ
    d'envoi d'octets (`01 A2 FF`, `0x0D,0x0A`…) ;
  - « Reconnexion » (activée par défaut) : appareil débranché, l'onglet guette son retour et
    rouvre le port tout seul (jamais après « Déconnecter ») ;
  - émulation VT100 / xterm complète (couleurs, curseur, `alacritty_terminal`), historique de
    10 000 lignes, sélection à la souris, copie ;
  - « ⏺ Journal » : enregistrement des données reçues (brutes) dans `~/oxyterm-logs`.

  Il faut appartenir au groupe `dialout` (`sudo usermod -aG dialout $USER`, puis rouvrir la
  session). À l'ouverture du port, Linux active DTR : beaucoup de cartes Arduino et ESP32
  redémarrent alors, comme avec tout autre logiciel de terminal.
- **Préférences** (Fichier → Préférences), par sections : Interface (thème clair, sombre ou du
  système ; taille de l'interface ; liste de gauche fixée), Terminal (couleurs, police, historique,
  copie à la sélection, barre de surveillance), Fichiers et transferts (fichiers cachés, conduite
  si le fichier existe, transferts simultanés, explorateur des nouveaux serveurs, éditeur, dossier
  des journaux), Connexion (délai), Démarrage (onglets rouverts, mises à jour). Tout s'applique
  sans redémarrer.
- **Mises à jour** : au lancement (puis une fois par jour), Oxyterm regarde sur GitHub si une
  version plus récente est publiée ; si oui, un bouton « ⬆ Oxyterm X.Y.Z » apparaît dans la barre
  de menus. « Télécharger et installer » récupère le fichier de cette plateforme, vérifie la
  signature des empreintes (minisign, clé publique `.github/minisign.pub` intégrée au programme)
  puis l'empreinte SHA-256 du fichier, et remplace le programme (ou `Oxyterm.app` sous macOS) ;
  « Redémarrer maintenant » lance la nouvelle version. « Ignorer cette version » : elle n'est
  plus signalée au lancement. Aide → « Rechercher les mises à jour… » vérifie à la
  demande ; la vérification au lancement se désactive dans Fichier → Préférences. Le programme
  doit pouvoir écrire dans son propre dossier (sinon, la page de la version est proposée).

- **Explorateur de fichiers par serveur** (fiche du serveur, comme le « type d'explorateur SSH » de
  MobaXterm) :
  - **Auto** (par défaut, recommandé) : SFTP, et SCP sur la même connexion si le serveur n'offre
    pas SFTP ;
  - **SFTP** : le sous-système de fichiers de SSH, actif sur OpenSSH ;
  - **SCP**, pour les serveurs sans SFTP (routeurs, OpenWrt avec dropbear, systèmes embarqués) :
    les fichiers passent par `scp`, la liste et les opérations par des commandes du shell (`stat`,
    ou `ls -la` sur busybox ; `mkdir`, `mv`, `rm`, `chmod`), lancées par `sh -c`. Pas de reprise
    des téléchargements ; avec `ls -la` seul, les dates sont à la minute (l'édition à distance peut
    alors croire, à tort, un fichier modifié sur le serveur). Les clés SSH s'installent aussi ;
  - **Aucun** : terminal seulement (double-clic ouvre le terminal).

  Un serveur sans SFTP refusé en mode SFTP l'indique, avec le conseil de passer en Auto ou en SCP.
  Les fiches écrites avant le mode Auto (où SFTP était le défaut, non écrit) passent en Auto.

## Compilation

Prérequis (Debian/Ubuntu) : Rust ≥ 1.94 et les bibliothèques de développement OpenSSL / libssh2.
Le port série ne demande rien de plus (les ports sont lus dans `/sys`, sans libudev).

```sh
sudo apt install build-essential pkg-config libssl-dev libssh2-1-dev
cargo build --release
./target/release/oxyterm
```

Installation dans `~/.cargo/bin` : `cargo install --path .`

libssh2 est compilé avec Oxyterm. `.cargo/config.toml` lui passe `CFLAGS` pour garder `ssh-rsa`
et `hmac-sha1` (vieux serveurs) ; une variable `CFLAGS` déjà définie dans l'environnement
l'emporte : ajoutez-y alors `-DLIBSSH2_RSA_SHA1_ENABLE -DLIBSSH2_HMAC_SHA1_ENABLE`.

Versions publiées (page « Releases » de GitHub) : paquet `.deb` (Debian, Ubuntu…,
`sudo apt install ./oxyterm_*.deb`, avec raccourci dans le menu des applications), AppImage
(`chmod +x Oxyterm-x86_64.AppImage`, puis la lancer ; OpenSSL compris) ou exécutable seul. La mise à
jour intégrée remplace l'AppImage ou l'exécutable ; un `.deb` se met à jour en installant le `.deb`
de la nouvelle version.

### Windows et macOS

Le même code compile sous Windows (libssh2 y utilise OpenSSL, compilé avec le programme : la cryptographie de Windows n'a ni Ed25519 ni ECDSA, que les serveurs récents exigent) :
`cargo build --release`.

Sous macOS, `./macos/build-app.sh` compile et produit l'application `target/release/Oxyterm.app`
et une image disque `target/release/Oxyterm-<version>-macos-<arch>.dmg` (glisser l'application
dans « Applications »). OpenSSL est compilé avec le programme : rien à installer avec Homebrew,
l'application fonctionne seule à partir de macOS 11. Elle est signée « ad hoc », sans compte
développeur Apple : au premier lancement d'une copie téléchargée, macOS la bloque. L'ouvrir par
clic droit → « Ouvrir », ou Réglages Système → Confidentialité et sécurité → « Ouvrir quand même ».

#### Désinstaller sous Windows

Oxyterm n'a pas d'installeur : c'est un exécutable posé où l'on veut. Placer
`desinstaller-oxyterm.exe` (publié avec chaque version) dans le dossier d'Oxyterm et le lancer :
après confirmation, il supprime les exécutables `oxyterm*.exe` de ce dossier (dont l'ancienne
version `….old.exe` laissée par une mise à jour), les réglages et la liste des serveurs
(`%APPDATA%\oxyterm`), les fichiers temporaires (`%LOCALAPPDATA%\oxyterm`) et les mots de passe
mémorisés par Oxyterm dans le Gestionnaire d'identification, puis s'efface lui-même. Il garde les
clés SSH, `known_hosts` (dossier `.ssh`) et les journaux de sessions. Sans interface graphique
(OpenGL), il fonctionne même si Oxyterm ne démarre plus. Il refuse de commencer tant qu'Oxyterm
est ouvert.

Si Oxyterm s'arrête sur une erreur (au démarrage par exemple), une boîte de message l'affiche et
l'erreur est ajoutée à `oxyterm-erreurs.log`, à côté de `config.toml`.

Ces versions sont compilées à chaque push mais n'ont pas encore été essayées en usage réel.
Limites connues :

- Windows : la modification des droits d'un fichier local n'existe pas (les droits des fichiers
  distants restent modifiables) ; pas de transfert de l'agent SSH.
- macOS : le terminal local, le port série et l'ouverture des fichiers (`open`) ne sont pas testés.

### Intégration continue

`.github/workflows/ci.yml` s'exécute à chaque push : sous Linux clippy, tous les tests (avec un
`sshd` installé pour l'occasion), la compilation, le `.deb` (cargo-deb) et l'AppImage
(linuxdeploy) ; sous Windows les tests unitaires et la
compilation ; sous macOS les tests unitaires, l'application et son image disque
(`./macos/build-app.sh`). Les exécutables sont téléchargeables
depuis la page de l'exécution, rubrique « Artifacts ». La version Linux utilise les bibliothèques
du système et demande une distribution récente (glibc, OpenSSL 3, libssh2) ; la version macOS
est une image disque contenant `Oxyterm.app`, qui n'a besoin de rien d'autre.

Choisir les systèmes compilés (les machines macOS de GitHub sont rares) :

- lancement manuel : Actions → CI → « Run workflow », une case par système ;
- push d'une branche : `[sans macos]`, `[sans windows]` ou `[sans linux]` dans le message du
  commit saute ce système ; `[skip ci]` ne lance rien ;
- un commit poussé sur `main` et étiqueté n'est compilé qu'une fois (par l'exécution de
  l'étiquette) ; une étiquette de version compile toujours les trois systèmes, et la publication
  attend les trois.

### Publier une version

Une seule fois : le secret GitHub `MINISIGN_SECRET_KEY` (Settings → Secrets and variables →
Actions) contient la clé secrète minisign dont `.github/minisign.pub` est la clé publique. Sans
lui, la publication échoue : les programmes installés refusent une version non signée. Garder une
copie de cette clé en lieu sûr ; si elle est perdue, une nouvelle paire impose une installation
manuelle de la version qui l'introduit.

1. Changer `version` dans `Cargo.toml` (par exemple `0.2.0`), puis commit.
2. `git tag -a v0.2.0 -m "Oxyterm 0.2.0" && git push origin main v0.2.0` (le commit n'est compilé
   qu'une fois).

Publication progressive (les machines macOS de GitHub peuvent tarder) : la version GitHub
« Oxyterm 0.2.0 » est créée tout de suite en pré-version (notes générées à partir des commits) ;
chaque système y ajoute ses fichiers, chacun avec sa signature `<fichier>.minisig`, dès qu'il est
compilé ; quand les trois y sont, `SHA256SUMS` signé est ajouté et la version devient la dernière
publiée. Oxyterm (depuis 0.2.2) propose la version dès que le fichier de son système est arrivé ;
les versions antérieures attendent qu'elle soit complète. Un système en échec (ou une machine
macOS jamais attribuée) se relance seul depuis la page de l'exécution (« Re-run failed jobs »).

Fichiers publiés :

| Fichier | Contenu |
|---|---|
| `oxyterm-linux-x86_64` | exécutable Linux |
| `oxyterm_0.2.0-1_amd64.deb` | paquet Debian / Ubuntu |
| `Oxyterm-x86_64.AppImage` | AppImage Linux (OpenSSL compris) |
| `oxyterm-windows-x86_64.exe` | exécutable Windows |
| `desinstaller-oxyterm.exe` | désinstalleur Windows (voir « Désinstaller sous Windows ») |
| `Oxyterm-0.2.0-macos-arm64.dmg` | image disque macOS, pour une première installation |
| `Oxyterm-macos-arm64.zip` | `Oxyterm.app` zippée, pour la mise à jour intégrée |
| `<fichier>.minisig` | signature de chaque fichier (commentaire signé « Oxyterm v0.2.0 fichier ») |
| `SHA256SUMS` | empreintes des fichiers (ajoutées en dernier) |
| `SHA256SUMS.minisig` | signature des empreintes |

La publication échoue si le tag ne correspond pas à la version de `Cargo.toml`. Les programmes
déjà installés la proposent dès leur prochaine vérification. La mise à jour intégrée cherche ces
noms de fichiers (`src/update.rs`) : les changer des deux côtés à la fois.

## Utilisation

| Action | Comment |
|---|---|
| Ouvrir une session | accueil ou bouton ➕ ; double-clic sur un serveur (fichiers) ou une configuration série ; « Connexion rapide » |
| Transférer | glisser d'un volet à l'autre, double-clic sur un fichier, boutons Envoyer / Télécharger / Copier |
| Deux serveurs côte à côte | choisir un serveur dans la liste en haut du volet « Local » |
| Menu contextuel | clic droit sur un fichier ou dossier |
| Actualiser | F5 |
| Renommer | F2 |
| Supprimer | Suppr |
| Dossier parent | Retour arrière, ou double-clic sur `..` |
| Tout sélectionner | Ctrl+A |
| Ouvrir / transférer la sélection | Entrée |
| Modifier un fichier distant | clic droit → « Modifier avec l'éditeur local » ; suivi dans l'onglet « Éditions » en bas |
| Inverser les volets | bouton « ↔ Inverser » au-dessus des volets, ou menu Session |
| Terminal à côté des fichiers | bouton « 🖥 Terminal » au-dessus des volets, ou menu Session |
| Masquer le volet local | bouton « 💻 Volet local » (terminal affiché, un volet local et un serveur) |
| Largeur des volets | glisser la séparation ; double-clic : parts égales |
| Déplacer une fenêtre (explorateur, terminal) | glisser sa poignée ☰ sur le bord d'une autre fenêtre (centre : échanger) |
| Disposition par défaut | menu « ☰ Disposition » → « Enregistrer comme disposition par défaut » |
| Serveur sans SFTP | rien à faire en Auto (le défaut) ; sinon fiche du serveur → « Explorateur de fichiers » : SCP |
| Changer d'onglet | Ctrl+Tab, Ctrl+Maj+Tab ; clic du milieu ferme un onglet |
| Palette de commandes | Cmd/Ctrl+Maj+P, puis quelques lettres et Entrée |
| Plus de mot de passe | clic droit sur un serveur → « Installer une clé SSH… » |
| Comparer deux dossiers | bouton « ⚖ Comparer » au-dessus des volets |
| Plusieurs terminaux dans un onglet | bouton « ⊞ » de la barre du terminal (4 au plus) |
| Courbes d'un port série | case « 📈 Traceur » de l'onglet série |
| Changer d'ordinateur | Fichier → Exporter la configuration…, puis Importer sur l'autre |
| Liste de gauche | « « » la replie, « » » ou une icône du bandeau la rouvre, « 📌 » la fixe ; repliée, survoler son bandeau l'affiche par-dessus le contenu (désactivable) ; aussi dans le menu Affichage |
| Serveur | double-clic : fichiers, terminal ou les deux (Préférences → Interface) ; au survol, 🖥 et 📁 à droite du nom |
| Onglets | couleur selon le type : fichiers bleu, terminal SSH violet, terminal local sarcelle, port série rose, tunnels orange |
| Ne plus taper le mot de passe | cocher « Mémoriser dans le trousseau du système » à la prochaine connexion |
| Créer un tunnel | onglet « Tunnels » à gauche → ➕, ou clic droit sur un serveur |
| Terminal SSH | accueil, ➕, ou clic droit sur un serveur → « Terminal SSH » |
| Terminal local | accueil, ➕, ou Outils → Terminal local |
| Terminal série | onglet « Série » à gauche : double-clic sur une configuration ou un port détecté |
| Enregistrer une configuration série | « 💾 » dans l'onglet série, ou ➕ dans l'onglet « Série » à gauche |

Dans un terminal : Ctrl+C copie la sélection s'il y en a une (sinon envoie ^C), Ctrl+Maj+C
copie, Ctrl+Maj+V, Maj+Inser ou clic droit → « Coller » collent, Maj+Page préc. / Page suiv. et la
molette parcourent l'historique, Ctrl+plus / Ctrl+moins changent la taille du texte, double-clic
sélectionne un mot. Ctrl+V colle dans un terminal série ; dans un shell, il envoie ^V comme les
terminaux Linux habituels. Alt+lettre envoie Échap puis la lettre (raccourcis de `bash`, `emacs`).

Le glisser-déposer depuis le gestionnaire de fichiers du système fonctionne sous X11 et XWayland.
winit ne le gère pas encore en Wayland natif : utilisez le volet local dans ce cas. Les fichiers
déposés partent vers le volet serveur actif.

## Configuration

`~/.config/oxyterm/config.toml` sous Linux, `~/Library/Application Support/oxyterm/config.toml`
sous macOS, `%APPDATA%\oxyterm\config\config.toml` sous Windows (Aide → À propos affiche le
chemin ; droits 0600). Aucun secret n'y est enregistré : les mots de passe mémorisés sont dans le
trousseau du système. Si le fichier est illisible (erreur de syntaxe après une modification à la
main), il est renommé en `config.toml.invalide-AAAAMMJJ-HHMMSS` au lieu d'être écrasé : corrigez-le
puis remettez-le à sa place.

```toml
[settings]
show_hidden = false
conflict_policy = "ask"        # ask | overwrite | skip | overwrite_if_different
connect_timeout_secs = 15
keepalive_secs = 30            # message de maintien sans trafic (0 : jamais)
follow_ssh_config = true       # serveurs ajoutés à ~/.ssh/config repris dans la liste
editor = "code -n"             # vide : application par défaut (xdg-open)
terminal_position = "right"    # right | bottom : terminal à côté des fichiers
check_updates = true           # recherche d'une nouvelle version sur GitHub au lancement
restore_tabs = true            # rouvrir au lancement les onglets ouverts à la fermeture
terminal_font_size = 13.0
terminal_theme = "dark"        # dark | light | solarized | gruvbox
sidebar_pinned = false         # true : la liste de gauche ne se replie pas à l'ouverture d'un onglet
sidebar_hover = true           # liste repliée : affichée au survol de son bandeau
server_double_click = "files"  # files | terminal | files_terminal
remote_monitor = true          # barre de surveillance sous les terminaux SSH
parallel_transfers = 4         # fichiers transférés en même temps (1 à 8)
ui_theme = "system"            # system | dark | light
ui_zoom = 1.0                  # taille de l'interface (0.7 à 2.0)
scrollback = 10000             # lignes d'historique des terminaux
copy_on_select = false         # copier la sélection d'un terminal dès qu'elle est faite
# new_server_files = "scp"     # explorateur d'un nouveau serveur : auto (défaut, non écrit) | sftp | scp | none
# logs_dir = "~/oxyterm-logs"  # journaux des terminaux et des ports série
# default_layout = …           # disposition par défaut (enregistrée par le menu ☰ Disposition)
# known_hosts = "/chemin/vers/known_hosts"   # défaut : ~/.ssh/known_hosts

[[server]]
id = 1
name = "Production web"
group = "Production"
host = "203.0.113.10"
port = 22
username = "deploy"
auth = "auto"                  # auto | agent | key | password
files = "scp"                  # explorateur : auto (défaut, non écrit) | sftp | scp | none
key_path = "/home/moi/.ssh/id_ed25519"
remote_dir = "/var/www"        # facultatif (défaut : dossier personnel)
local_dir = "~/projets"        # facultatif
jump = 2                       # facultatif : rebond par le serveur 2 (ProxyJump)
forward_agent = true           # facultatif : transfert de l'agent SSH au terminal
bookmarks = ["/var/www", "/etc/nginx"]

[[snippet]]
name = "Espace disque"
command = "df -h"
run = true                     # false : tapée sans être validée

[[tunnel]]
id = 1
name = "Base PostgreSQL"
kind = "local"                 # local | remote | dynamic
server_id = 1
listen_host = "127.0.0.1"      # sur le serveur pour un tunnel distant
listen_port = 5433             # 0 : port libre choisi au démarrage
dest_host = "localhost"        # vue du serveur (local), de cette machine (distant)
dest_port = 5432
autostart = true

[[serial_profile]]
id = 1
name = "ESP32 atelier"
group = "Cartes"               # facultatif

[serial_profile.settings]
port = "/dev/ttyUSB0"          # COM3 sous Windows
baud = 115200
data_bits = 8
parity = "none"                # none | odd | even
stop_bits = 1
flow = "none"                  # none | software | hardware
enter = "cr"                   # cr | lf | crlf
local_echo = false
timestamps = true
```

Les derniers réglages de port série utilisés sont gardés dans `[settings.serial]`, les sessions
récentes de l'accueil dans `[[recent]]`.

La variable `OXYTERM_CONFIG` permet d'utiliser un autre fichier, et `OXYTERM_KEYRING=memory` un
trousseau en mémoire (essais, démonstrations : rien n'est écrit dans le trousseau du système).

## Tests

```sh
cargo test
```

Le test d'intégration `tests/sftp_integration.rs` lance un `sshd` jetable sur 127.0.0.1 (port
libre, clés générées pour l'occasion, sans toucher à `~/.ssh`). Il vérifie :

- l'acceptation d'une clé d'hôte inconnue ; pour une clé modifiée, le refus, puis le remplacement
  de l'ancienne entrée (`known_hosts.old` gardé) ;
- l'authentification par clé chiffrée ;
- l'envoi et le téléchargement récursifs, comparés octet par octet ;
- la copie directe entre deux serveurs (arborescence, remplacement, refus d'un conflit, refus de
  copier un dossier dans lui-même) ;
- les conflits, le renommage, chmod et la suppression récursive ;
- l'édition à distance (renvoi à l'enregistrement, conflit si le fichier a changé sur le serveur).

`tests/tunnel_integration.rs` utilise un `sshd` du même genre, qui sonde le client chaque seconde.
Il vérifie les trois types de tunnel avec plusieurs connexions simultanées et plusieurs Mo dans
chaque sens, SOCKS 4a et 5, la tenue d'un tunnel inactif sans consommer de processeur, la
libération du port à l'arrêt (même pendant une question), le port déjà pris, et qu'une seule
phrase de passe est demandée quand plusieurs tunnels démarrent ensemble.

`tests/shell_integration.rs` ouvre un shell `/bin/sh` sur un `sshd` jetable, puis sur cette
machine : commandes, taille du terminal et changement de taille, 20 Mo de sortie sans perte,
code de sortie, perte de la connexion. Un test de l'interface vérifie que la saisie arrive au
shell et qu'Entrée relance une session terminée. Votre propre shell n'est jamais lancé par les tests.

`tests/keyring_integration.rs` vérifie qu'une phrase de passe n'est mémorisée que sur demande,
qu'elle est ensuite réutilisée sans question, et qu'elle est retirée si elle est refusée. Les tests
utilisent un trousseau en mémoire : celui du système n'est jamais touché.

`tests/serial_integration.rs` ouvre un pseudo-terminal comme port série : réception et envoi
d'octets bruts, changement de vitesse port ouvert, débranchement. Un test de l'interface vérifie
que la saisie dans le terminal (texte, Entrée, flèches, Ctrl+C, collage) arrive à l'appareil.

`tests/parallel_integration.rs` envoie et télécharge 61 fichiers (dont un de 8 Mo) sur quatre
connexions : contenu identique octet par octet, progression exacte, une seule question pour
« écraser tout », et une annulation qui ne laisse aucun fichier incomplet.

`tests/keys_integration.rs` crée une clé chiffrée (lue par `ssh-keygen`), l'installe sur un `sshd`
jetable puis s'y connecte avec elle seule ; une deuxième installation n'ajoute rien. Le fichier
`authorized_keys` visé est celui du dossier du test, jamais `~/.ssh`.

`tests/scp_integration.rs` utilise un `sshd` **sans SFTP** : refus en mode SFTP, passage en SCP
en mode Auto, liste, création, renommage (sans
écraser), droits, suppression, envoi et téléchargement d'une arborescence aux noms piégeux
(espaces, apostrophe, tiret initial) sur plusieurs connexions, remplacement, annulation sans
fichier incomplet, et installation d'une clé SSH par le shell.

`tests/legacy_integration.rs` se connecte à un `sshd` restreint à la clé d'hôte `ssh-rsa`, au
contrôle `hmac-sha1` et aux signatures RSA en SHA-1 (comme dropbear 2019 sur un routeur).

`tests/monitor_integration.rs` lit les relevés d'un `sshd` jetable et vérifie qu'aucune question
n'est posée quand une phrase de passe manque (la surveillance est alors indisponible).

Les tests unitaires couvrent aussi l'export / import (renumérotation, rebonds, tunnels, doublons),
la souris du terminal (encodages, molette, glisser, Maj), le journal de session (séquences
retirées, barres de progression), le traceur série (formats de lignes, mémoire bornée), la
comparaison de dossiers, la palette (accents, ordre) et la grille de terminaux. Ceux de
l'interface vérifient aussi le partage des zones (glisser la poignée,
double-clic, un contenu trop large n'agrandit pas un volet), le masquage du volet local, les
configurations série (une configuration dont l'appareil est absent n'ouvre rien d'autre),
l'horodatage, et que chaque symbole affiché existe dans les polices d'egui.

## Architecture

```
assets/            icône (dessinée par make-icon.py : PNG, .ico Windows) ; build.rs l'intègre
                   à l'exécutable Windows, macos/build-app.sh à Oxyterm.app
src/
├── config.rs      profils, réglages, import ~/.ssh/config
├── knownhosts.rs  vérification / ajout des clés d'hôte (format OpenSSH)
├── ssh.rs         connexion, authentification, opérations SFTP
├── session.rs     thread de navigation (une connexion par volet distant)
├── transfer.rs    file de transferts (thread dédié, une connexion par serveur concerné)
├── edit.rs        édition à distance : copie locale, surveillance, renvoi
├── tunnel.rs      tunnels SSH : un thread et une connexion par tunnel, boucle non bloquante ;
│                  relais des rebonds (ProxyJump)
├── agent_fwd.rs   transfert de l'agent SSH vers le terminal (macOS, Linux)
├── shell.rs       terminaux : shell distant (canal SSH avec pty) ou local (pseudo-terminal)
├── serial.rs      ports série : détection, réglages, thread de lecture et d'écriture
├── prompt.rs      questions des threads réseau vers l'interface
├── secrets.rs     mots de passe mémorisés dans le trousseau du système
├── keys.rs        clés SSH : création Ed25519, installation (authorized_keys), vérification
├── portable.rs    export / import de la configuration entre ordinateurs
├── compare.rs     comparaison de deux arborescences (locales ou distantes)
├── remote.rs      accès aux fichiers d'un serveur : SFTP, ou SCP et commandes du shell
├── monitor.rs     surveillance d'un serveur Linux (/proc) par une connexion à part
├── textlog.rs     journal de session en texte brut (séquences d'échappement retirées)
├── sys.rs         ce qui dépend du système : poll / WSAPoll, réveil des threads, droits
├── fsentry.rs     entrées de fichiers, tri, formatage
├── update.rs      mises à jour : dernière version sur GitHub, téléchargement, remplacement
└── ui/            interface egui : accueil, liste de gauche, onglets, volets, dialogues,
                   terminal, tunnels, partage redimensionnable des zones
macos/             construction d'Oxyterm.app et de l'image disque
packaging/linux/   raccourci de bureau (.deb, AppImage)
uninstall/         désinstalleur Windows (desinstaller-oxyterm.exe), membre du workspace
```

L'interface ne fait jamais d'appel réseau (la recherche et le téléchargement des mises à jour
passent aussi par un thread). Elle envoie des commandes aux threads SSH par des
canaux et reçoit leurs événements : listages, erreurs, questions comme un mot de passe, une clé
d'hôte ou un conflit.

## Pistes pour la suite

- Terminal : transfert de l'agent SSH sous Windows
- Telnet et TCP brut ; import des sessions MobaXterm et PuTTY
- Port série : envoi de fichiers (XMODEM / YMODEM)
- Copie serveur → serveur « en direct » (scp lancé sur le serveur source, avec transfert d'agent),
  quand les deux serveurs peuvent se joindre

## Licence

Oxyterm est un logiciel libre, distribué sous la licence publique générale GNU (GPL) version 3
ou, à votre choix, toute version ultérieure. Le texte complet se trouve dans [LICENSE](LICENSE).

Ce programme est fourni sans aucune garantie : voir la licence pour les détails.
