# Uplauncher d'Alaxar

Le programme que le joueur installe une seule fois. À terme, il installe le jeu, le met à jour, connecte le joueur et
lance le jeu (epic [EMU129-100](https://rawz06.atlassian.net/browse/EMU129-100)). Pour l'instant, il se met à jour
lui-même, installe le jeu, le tient à jour et le lance.

Ce dépôt ne contient aucun fichier d'Ankama.

## Contenu

- `ui/` : l'écran, une page web sans étape de construction.
- `src-tauri/` : le programme, en Rust avec [Tauri 2](https://v2.tauri.app). `src/self_update.rs` mène la mise à jour,
  `src/game/` l'installation et le lancement du jeu.
- `tools/update-manifest.mjs` : fabrique `latest.json`, la description de la dernière version.
- `tools/check-uplauncher.mjs` : essai réel de la mise à jour et de l'installation sur le système courant, avec
  le petit jeu de `tools/test-game.mjs`.

## Développer

Il faut Node 22, Rust et les [bibliothèques de Tauri](https://v2.tauri.app/start/prerequisites/).

```
npm install
npm run dev
npm test
```

`node tools/check-uplauncher.mjs` construit deux versions, installe la première et vérifie qu'elle passe à la seconde,
puis
installe un jeu de test en deux fois et le met à jour. Il remplace l'Uplauncher installé sur la machine.
`cargo test -- --ignored production`, dans `src-tauri`, installe le vrai jeu dans un dossier temporaire.

## Mise à jour automatique

À chaque lancement, l'Uplauncher lit `latest.json` dans la dernière Release de ce dépôt, ou à défaut sur
`https://dofus.rawz06.fr/uplauncher/` (rien n'y est encore publié : cette adresse permet de changer d'hébergement sans
faire réinstaller les joueurs). Une version plus récente est téléchargée, vérifiée, installée, puis l'Uplauncher se
relance. Sans réseau, il s'ouvre tel quel.

- Un paquet qui n'est pas signé par notre clé, ou signé pour une autre version, est refusé.
- Sous Linux, l'AppImage se remplace elle-même : elle doit être dans un dossier modifiable par le joueur.
- Les programmes n'ont pas de certificat Apple ni Windows : le système avertit à la première installation.
- Journal `uplauncher.log` : `%LOCALAPPDATA%\org.emu129.uplauncher\logs`, `~/Library/Logs/org.emu129.uplauncher` ou
  `~/.local/share/org.emu129.uplauncher/logs`.

## Installation et mise à jour du jeu

Une fois l'Uplauncher à jour, il lit `https://dofus.rawz06.fr/game/manifest.json`, publié par Emu129-client-ruffle et
signé avec la même clé. Le joueur garde le dossier proposé (dans ses données, sans droit administrateur) ou en choisit un
autre, voit la taille et la place libre, puis clique sur « Installer ».

- `client/` : les fichiers du jeu ; `ruffle/` et `relay/` : le lecteur et le relais du système ; `.alaxar/` : l'état.
- Chaque fichier est comparé à son empreinte avant d'être écrit. Abîmé, il est retéléchargé.
- Après une coupure ou une fermeture, les fichiers déjà bons sont gardés et l'archive reprend au premier qui manque.
- Un dossier qui contient déjà autre chose n'est jamais mélangé au jeu : un sous-dossier `Alaxar` y est créé.
- À chaque lancement, la nouvelle liste est comparée à celle de la version installée : seuls les fichiers et composants
  modifiés sont téléchargés. Ceux qui n'existent plus sont supprimés, ceux du joueur ne sont pas touchés.
- Tout se prépare dans `.alaxar/update/` et se met en place à la fin : une mise à jour interrompue laisse l'ancienne
  version. Si c'est la mise en place qui est interrompue, elle se termine au lancement suivant, même sans réseau.
- « Réparer » relit tous les fichiers, retélécharge ceux qui sont abîmés et remet Ruffle et le relais à neuf.
- Sans réseau, ou si la mise à jour échoue, le jeu installé reste utilisable.
- `.alaxar/lock` est verrouillé pendant l'installation. Un programme qui utilise le jeu doit le verrouiller aussi (en
  partagé) : la mise à jour attendra qu'il soit fermé.
- Le dossier et le lecteur choisis sont notés dans `settings.json`, dans le dossier de réglages `org.emu129.uplauncher` du joueur.

## Lancement du jeu

« Jouer » démarre le relais (`relay.Relay <site> --serve`, d'Emu129-client-ruffle), puis Ruffle. Chaque clic suivant
ouvre une fenêtre de plus, avec le même relais.

- Le relais s'arrête avec la dernière fenêtre du jeu, ou avec l'Uplauncher, même s'il plante.
- Fermer l'Uplauncher pendant qu'on joue ne fait que le cacher : il s'arrête avec le jeu. Le rouvrir le montre à nouveau.
- Réglages et sauvegardes du joueur : `player/`, dans les données de l'Uplauncher. Ceux de l'ancien client de bureau y sont
  copiés la première fois.
- Le bouton « Journaux » ouvre le dossier de `uplauncher.log`, `relay.log` et `game.log`.
- `Alaxar --play` lance le jeu dès qu'il est à jour, sans cliquer.

### Ruffle ou Flash

« Lecteur du jeu » choisit Ruffle (par défaut) ou le lecteur Flash d'Adobe. Les deux ouvrent les mêmes fichiers de
`client/` : passer à Flash ne télécharge que le lecteur (`flash/`, 10 Mo au plus), revenir à Ruffle le supprime.

- Flash n'a pas d'options : la connexion passe dans l'adresse du client (`loader.swf?htmlLogin=…`), que Flash affiche en
  partie dans sa fenêtre sous Mac et Linux. Le jeton ne sert qu'une fois.
- `alaxar.cfg`, dans le dossier `#Security/FlashPlayerTrust` de Flash, autorise le dossier du client à aller sur le réseau.
- Flash range lui-même ses réglages du jeu : ils ne sont pas partagés avec Ruffle.
- Sur Mac, c'est un programme Intel : une puce M a besoin de Rosetta 2.

Pour essayer le vrai jeu sur les trois systèmes : Actions, Build, Run workflow, avec « real_game ». Chaque essai le
télécharge trois fois sur le serveur, il ne tourne donc pas à chaque PR.

## Connexion

Pour chaque fenêtre, l'Uplauncher demande au site un jeton à usage unique, valable 5 minutes, que le client envoie à la
place du mot de passe (`src-tauri/src/account.rs`).

- **Mot de passe du jeu** : `POST /api/session`, puis `POST /api/session/play-token` donne un premier jeton.
- **Authelia**, si le serveur la propose (`GET /api/oidc`) : le navigateur s'ouvre sur `/desktop-login/`, qui renvoie ce
  jeton sur `127.0.0.1`.

Ce premier jeton est échangé contre une clé (`POST /api/launcher/login`), qui en donne un nouveau à chaque « Jouer »
(`POST /api/launcher/play-token`). « Rester connecté » la garde dans le coffre du système : Gestionnaire d'identification
de Windows, Trousseau de Mac, Secret Service de Linux. Sinon elle est annulée à la fermeture. « Changer de compte »
l'annule toujours, côté serveur aussi.

Ni le mot de passe, ni la clé, ni les jetons ne sont écrits dans un fichier ou dans le journal. « Jouer sans me
connecter » ouvre le jeu sur son propre écran de connexion, pour un serveur local par exemple.

## Clé de signature

Sans elle, la CI construit et teste, mais ne publie rien. **Perdue, plus aucun Uplauncher installé ne peut se mettre à
jour** : garde une copie de la clé et de son mot de passe hors de GitHub. À faire une fois :

1. `npx @tauri-apps/cli signer generate -w alaxar.key`, avec un mot de passe.
2. Ce dépôt, Settings, Secrets and variables, Actions : créer `TAURI_SIGNING_PRIVATE_KEY` (contenu de `alaxar.key`) et
   `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
3. Mettre le contenu de `alaxar.key.pub` dans `pubkey`, dans `src-tauri/tauri.conf.json`.

## Publier

Chaque push sur `main` publie une version : 1.0.0, puis 1.1.0, 1.2.0... Ce numéro est celui de l'Uplauncher seul, le jeu a
le sien (EMU129-313). Pour changer de numéro majeur, pousser le tag à la main ; la version suivante part de lui.
