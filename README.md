# Uplauncher d'Alaxar

Le programme que le joueur installe une seule fois. À terme, il installe le jeu, le met à jour, connecte le joueur et
lance le jeu (epic [EMU129-100](https://rawz06.atlassian.net/browse/EMU129-100)). Pour l'instant, c'est le socle : une
fenêtre qui s'installe et se met à jour elle-même.

Ce dépôt ne contient aucun fichier d'Ankama.

## Contenu

- `ui/` : l'écran, une page web sans étape de construction.
- `src-tauri/` : le programme, en Rust avec [Tauri 2](https://v2.tauri.app). `src/self_update.rs` mène la mise à jour.
- `tools/update-manifest.mjs` : fabrique `latest.json`, la description de la dernière version.
- `tools/check-self-update.mjs` : essai réel de la mise à jour sur le système courant.

## Développer

Il faut Node 22, Rust et les [bibliothèques de Tauri](https://v2.tauri.app/start/prerequisites/).

```
npm install
npm run dev
npm test
```

`node tools/check-self-update.mjs` construit deux versions, installe la première et vérifie qu'elle passe à la seconde.
Il remplace l'Uplauncher installé sur la machine.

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

## Clé de signature

Sans elle, la CI construit et teste, mais ne publie rien. **Perdue, plus aucun Uplauncher installé ne peut se mettre à
jour** : garde une copie de la clé et de son mot de passe hors de GitHub. À faire une fois :

1. `npx @tauri-apps/cli signer generate -w alaxar.key`, avec un mot de passe.
2. Ce dépôt, Settings, Secrets and variables, Actions : créer `TAURI_SIGNING_PRIVATE_KEY` (contenu de `alaxar.key`) et
   `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
3. Mettre le contenu de `alaxar.key.pub` dans `pubkey`, dans `src-tauri/tauri.conf.json`.

## Publier

Chaque push sur `main` publie une version : dernier tag `vX.Y.Z`, dernier chiffre augmenté. Pour changer de numéro
majeur ou mineur, pousser le tag à la main ; la version suivante part de lui.
