//! Fenêtres du jeu et relais vers le serveur.
//!
//! L'Uplauncher tient le relais : fermer une fenêtre du jeu ne coupe pas les autres. Le relais s'arrête avec la
//! dernière fenêtre, ou avec l'Uplauncher, même s'il plante : il surveille l'entrée standard que nous lui tenons.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::install;
use super::manifest::Player;

const RELAY_START_TIMEOUT: Duration = Duration::from_secs(20);
const RELAY_STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Une fenêtre qui se ferme en erreur aussi vite n'a pas été fermée par le joueur.
const CRASH_DELAY: Duration = Duration::from_secs(15);
/// Dossier du client dans l'adresse qu'il croit avoir : Ruffle range ses réglages à ce nom.
const SPOOFED_URL: &str = "http://127.0.0.1/client/loader.swf";

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayProblem {
    /// L'ancien client, ou autre chose, occupe les ports du relais.
    PortInUse,
    CannotStart,
    /// Le lecteur Flash est un programme Intel : une puce Apple a besoin de Rosetta 2.
    RosettaMissing,
    Crashed,
}

/// Où lire et écrire pour lancer le jeu.
pub struct Paths {
    pub game: PathBuf,
    /// Réglages et sauvegardes du joueur, hors du jeu : une mise à jour n'y touche jamais.
    pub player: PathBuf,
    pub logs: PathBuf,
    pub reader: Player,
    pub flash_trust: PathBuf,
}

/// Le relais, les fenêtres ouvertes, et de quoi bloquer la mise à jour tant qu'elles le sont.
#[derive(Default)]
pub struct Session {
    relay: Option<Relay>,
    windows: Vec<(Child, Instant)>,
}

struct Relay {
    process: Child,
    _lock: File,
}

impl Session {
    pub fn windows(&self) -> usize {
        self.windows.len()
    }

    /// Ouvre une fenêtre du jeu, et le relais avec la première. `parameters` : options de connexion pour le client.
    pub fn open(
        &mut self,
        paths: &Paths,
        server: &str,
        parameters: &[(&str, &str)],
    ) -> Result<(), PlayProblem> {
        if self.relay.as_mut().is_some_and(Relay::is_stopped) {
            log::error!("The relay stopped by itself");
            self.relay = None;
        }
        if self.relay.is_none() {
            self.relay = Some(Relay::start(paths, server)?);
        }
        let first = self.windows.is_empty();
        let window = open_window(paths, parameters, first).map_err(|error| {
            log::error!("Cannot start the game: {error}");
            if is_rosetta_missing(&error) {
                PlayProblem::RosettaMissing
            } else {
                PlayProblem::CannotStart
            }
        });
        match window {
            Ok(window) => {
                self.windows.push((window, Instant::now()));
                log::info!("Game window opened, {} in total", self.windows.len());
                Ok(())
            }
            Err(problem) => {
                self.stop_unused_relay();
                Err(problem)
            }
        }
    }

    /// Retire les fenêtres fermées, et arrête le relais après la dernière.
    pub fn update(&mut self) -> Option<PlayProblem> {
        let mut problem = None;
        self.windows
            .retain_mut(|(window, opened)| match window.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => {
                    log::info!("Game window closed: {status}");
                    if !status.success() && opened.elapsed() < CRASH_DELAY {
                        problem = Some(PlayProblem::Crashed);
                    }
                    false
                }
                Err(error) => {
                    log::error!("Game window lost: {error}");
                    false
                }
            });
        self.stop_unused_relay();
        problem
    }

    pub fn close_all(&mut self) {
        for (window, _) in &mut self.windows {
            let _ = window.kill();
            let _ = window.wait();
        }
        self.windows.clear();
        self.stop_unused_relay();
    }

    fn stop_unused_relay(&mut self) {
        if self.windows.is_empty() {
            if let Some(relay) = self.relay.take() {
                relay.stop();
            }
        }
    }
}

impl Relay {
    fn start(paths: &Paths, server: &str) -> Result<Self, PlayProblem> {
        let failed = |error: io::Error| {
            log::error!("Cannot start the relay: {error}");
            PlayProblem::CannotStart
        };
        let lock = install::lock_for_playing(&paths.game).map_err(|error| {
            log::error!("Cannot use the game: {error}");
            PlayProblem::CannotStart
        })?;
        let java = if cfg!(windows) { "java.exe" } else { "java" };
        let mut log_option = OsString::from("-Demu129.log=");
        log_option.push(paths.logs.join("relay.log"));
        let mut process = command(&paths.game.join("relay").join("bin").join(java))
            .arg(log_option)
            .args(["-m", "relay/relay.Relay", server, "--serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let output = process.stdout.take().expect("piped above");
        let relay = Self {
            process,
            _lock: lock,
        };

        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(output).read_line(&mut line);
            let _ = sender.send(line);
        });
        let answer = receiver
            .recv_timeout(RELAY_START_TIMEOUT)
            .unwrap_or_default();
        match answer.trim() {
            "READY" => {
                log::info!("Relay ready for {server}");
                Ok(relay)
            }
            answer => {
                log::error!("Relay not started: {answer:?}");
                relay.stop();
                Err(if answer == "PORT_IN_USE" {
                    PlayProblem::PortInUse
                } else {
                    PlayProblem::CannotStart
                })
            }
        }
    }

    fn is_stopped(&mut self) -> bool {
        !matches!(self.process.try_wait(), Ok(None))
    }

    fn stop(mut self) {
        // Il s'arrête de lui-même quand son entrée se ferme.
        drop(self.process.stdin.take());
        let deadline = Instant::now() + RELAY_STOP_TIMEOUT;
        while !self.is_stopped() {
            if Instant::now() > deadline {
                log::warn!("The relay does not stop, killing it");
                let _ = self.process.kill();
                let _ = self.process.wait();
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        log::info!("Relay stopped");
    }
}

/// EBADARCH de macOS : programme fait pour un autre processeur.
fn is_rosetta_missing(error: &io::Error) -> bool {
    cfg!(target_os = "macos") && error.raw_os_error() == Some(86)
}

/// `parameters` : ce que le client lit pour se connecter sans rien demander.
fn open_window(paths: &Paths, parameters: &[(&str, &str)], new_log: bool) -> io::Result<Child> {
    fs::create_dir_all(&paths.logs)?;
    // Un seul journal pour toutes les fenêtres ouvertes ensemble.
    let log = paths.logs.join("game.log");
    if new_log {
        File::create(&log)?;
    }
    let output = File::options().append(true).open(log)?;
    let mut command = match paths.reader {
        Player::Ruffle => ruffle(paths, parameters)?,
        Player::Flash => flash(paths, parameters)?,
    };
    command
        .current_dir(paths.game.join("client"))
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()
}

fn ruffle(paths: &Paths, parameters: &[(&str, &str)]) -> io::Result<Command> {
    let program = match std::env::consts::OS {
        "windows" => "Dofus.exe",
        "macos" => "Dofus.app/Contents/MacOS/Dofus",
        _ => "dofus",
    };
    let saves = paths.player.join("saves");
    fs::create_dir_all(&saves)?;
    let mut command = command(&paths.game.join("ruffle").join(program));
    command
        .arg("--config")
        .arg(paths.player.join("config"))
        .arg("--save-directory")
        .arg(&saves)
        .arg("--cache-directory")
        .arg(paths.player.join("cache"))
        // Serveur local (450 et 5555) et relais (14500 et 15555), rien d'autre.
        .args(
            ["450", "5555", "14500", "15555"]
                .map(|port| format!("--socket-allow=127.0.0.1:{port}")),
        )
        .args(["--tcp-connections", "deny"])
        .args(["--filesystem-access-mode", "allow"])
        .args(["--no-gui", "--letterbox", "on"])
        .args(["--width", "1100", "--height", "860"])
        // Ouvert comme simple fichier, le client refuse de démarrer.
        .args(["--spoof-url", SPOOFED_URL, "-PallowResize=true"])
        // Affiché par le client au démarrage : Ruffle, lui, se dit toujours sous Linux.
        .arg(format!("-Pplatform={}", std::env::consts::OS))
        .args(frame_rate(&saves))
        .args(
            parameters
                .iter()
                .map(|(name, value)| format!("-P{name}={value}")),
        )
        .arg("loader.swf")
        // Sans ça, Ruffle signale des dizaines de fois par seconde les écarts du client avec Flash.
        .env("RUST_LOG", "error");
    Ok(command)
}

/// Le lecteur d'Adobe, sans modification. Il n'a pas d'options : tout passe par l'adresse du client.
fn flash(paths: &Paths, parameters: &[(&str, &str)]) -> io::Result<Command> {
    let program = match std::env::consts::OS {
        "windows" => "flashplayer.exe",
        "macos" => "Flash Player.app/Contents/MacOS/Flash Player",
        _ => "flashplayer",
    };
    let client = paths.game.join("client");
    trust(&paths.flash_trust, &client)?;
    let directory = paths.game.join("flash");
    let mut command = command(&directory.join(program));
    command.arg(address(&client.join("loader.swf"), parameters)?);
    #[cfg(target_os = "linux")]
    {
        // Bibliothèques que les systèmes récents n'ont plus, avant celles du joueur.
        let kept = command
            .get_envs()
            .find(|(name, _)| *name == "LD_LIBRARY_PATH")
            .map_or_else(
                || std::env::var_os("LD_LIBRARY_PATH"),
                |(_, value)| value.map(OsString::from),
            )
            .unwrap_or_default();
        let paths = std::iter::once(directory.join("lib"))
            .chain(std::env::split_paths(&kept).filter(|path| !path.as_os_str().is_empty()));
        let paths = std::env::join_paths(paths).map_err(io::Error::other)?;
        command.env("LD_LIBRARY_PATH", paths);
    }
    Ok(command)
}

/// Sans cette autorisation, qui ne vaut que pour le dossier du client, il refuse de démarrer. La marque du début
/// (BOM) dit à Flash que le chemin est en UTF-8 : il peut contenir des accents.
fn trust(directory: &Path, client: &Path) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let client = client.to_string_lossy();
    fs::write(directory.join("alaxar.cfg"), format!("\u{feff}{client}\n"))
}

fn address(file: &Path, parameters: &[(&str, &str)]) -> io::Result<String> {
    let mut url = reqwest::Url::from_file_path(file)
        .map_err(|()| io::Error::other(format!("not a full path: {}", file.display())))?;
    if !parameters.is_empty() {
        url.query_pairs_mut().extend_pairs(parameters);
    }
    // Une espace, et pas un « + », que Flash garderait peut-être tel quel.
    let query = url.query().map(|query| query.replace('+', "%20"));
    url.set_query(query.as_deref());
    Ok(url.into())
}

/// Le pack Remastered est fait pour 60 images/s. La cadence d'un film Flash est fixée au démarrage : Ruffle est donc
/// lancé à 60, sauf si le joueur a choisi le pack « Classique ». framerate60 prévient le client.
fn frame_rate(saves: &Path) -> &'static [&'static str] {
    let options = saves
        .join("127.0.0.1")
        .join("client")
        .join("loader.swf")
        .join("ANKOPTIONSSO.sol");
    if fs::read(options).is_ok_and(|data| is_classic_pack(&data)) {
        &[]
    } else {
        &["--frame-rate", "60", "-Pframerate60=true"]
    }
}

/// Cherche « classic » juste après la clé AssetsPack (format AMF du fichier .sol).
fn is_classic_pack(options: &[u8]) -> bool {
    let find = |data: &[u8], text: &[u8]| data.windows(text.len()).position(|part| part == text);
    find(options, b"AssetsPack").is_some_and(|start| {
        let end = options.len().min(start + 24);
        find(&options[start..end], b"classic").is_some()
    })
}

/// Une commande sans console sous Windows, et sans les réglages de notre propre AppImage sous Linux : ses
/// bibliothèques ne sont pas faites pour le jeu.
fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    if let Some(image) = std::env::var_os("APPDIR") {
        for (name, value) in std::env::vars_os() {
            match without_image(&value, Path::new(&image)) {
                Some(kept) if kept.is_empty() => command.env_remove(&name),
                Some(kept) => command.env(&name, kept),
                None => continue,
            };
        }
    }
    command
}

/// Retire d'une variable les chemins qui sont dans l'AppImage. None si elle n'en contient pas.
#[cfg(target_os = "linux")]
fn without_image(value: &std::ffi::OsStr, image: &Path) -> Option<OsString> {
    let paths: Vec<PathBuf> = std::env::split_paths(value).collect();
    if !paths.iter().any(|path| path.starts_with(image)) {
        return None;
    }
    std::env::join_paths(paths.iter().filter(|path| !path.starts_with(image))).ok()
}

/// Reprend une fois les réglages et sauvegardes de l'ancien client de bureau, sans y toucher.
pub fn import_player_data(player: &Path, old: &Path) {
    if player.exists() || !old.join("saves").is_dir() {
        return;
    }
    let copied = ["saves", "config"]
        .into_iter()
        .filter(|name| old.join(name).is_dir())
        .try_for_each(|name| copy_directory(&old.join(name), &player.join(name)));
    match copied {
        Ok(()) => log::info!("Settings of the previous client imported"),
        Err(error) => log::warn!("Settings of the previous client not imported: {error}"),
    }
}

fn copy_directory(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un script tout juste écrit ne se lance pas si un autre test démarre un programme au même instant.
    #[cfg(unix)]
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Faux relais et faux jeu : de simples scripts, au même endroit et avec le même dialogue que les vrais.
    #[cfg(unix)]
    fn fake_game(relay: &str) -> (tempfile::TempDir, Paths) {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let game = folder.path().join("game");
        let window = if cfg!(target_os = "macos") {
            "ruffle/Dofus.app/Contents/MacOS/Dofus"
        } else {
            "ruffle/dofus"
        };
        for (path, script) in [("relay/bin/java", relay), (window, "exec sleep 60")] {
            let path = game.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for directory in ["client", ".alaxar"] {
            fs::create_dir_all(game.join(directory)).unwrap();
        }
        let paths = Paths {
            game,
            player: folder.path().join("player"),
            logs: folder.path().join("logs"),
            reader: Player::Ruffle,
            flash_trust: folder.path().join("trust"),
        };
        (folder, paths)
    }

    #[cfg(unix)]
    #[test]
    fn the_relay_lives_until_the_last_window_is_closed() {
        let _guard = ONE_AT_A_TIME.lock();
        let (folder, paths) = fake_game("echo READY; cat; echo > \"$0.stopped\"");
        let stopped = paths.game.join("relay/bin/java.stopped");
        let mut session = Session::default();
        session.open(&paths, "https://localhost", &[]).unwrap();
        session.open(&paths, "https://localhost", &[]).unwrap();
        assert_eq!(session.windows(), 2);

        // Sans code de succès et aussitôt : comme un plantage. L'autre fenêtre continue.
        session.windows[0].0.kill().unwrap();
        session.windows[0].0.wait().unwrap();
        assert_eq!(session.update(), Some(PlayProblem::Crashed));
        assert_eq!(session.windows(), 1);
        assert!(session.relay.is_some() && !stopped.exists());

        session.close_all();
        assert!(session.relay.is_none() && stopped.exists());
        drop(folder);
    }

    #[cfg(unix)]
    #[test]
    fn says_when_another_client_is_open() {
        let _guard = ONE_AT_A_TIME.lock();
        let (_folder, paths) = fake_game("echo PORT_IN_USE; exit 3");
        let result = Session::default().open(&paths, "https://localhost", &[]);
        assert_eq!(result, Err(PlayProblem::PortInUse));
    }

    #[cfg(unix)]
    #[test]
    fn ruffle_receives_the_system_and_the_login() {
        let (_folder, paths) = fake_game("");
        let command = ruffle(&paths, &[("htmlServer", "En ligne")]).unwrap();
        let arguments: Vec<_> = command.get_args().collect();
        let platform = format!("-Pplatform={}", std::env::consts::OS);
        assert!(arguments.contains(&platform.as_ref()));
        assert!(arguments.contains(&"-PhtmlServer=En ligne".as_ref()));
        assert_eq!(arguments.last().unwrap(), &"loader.swf");
    }

    #[test]
    fn flash_receives_the_login_in_its_address() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let file = Path::new(root)
            .join("mes jeux")
            .join("é+")
            .join("loader.swf");
        let address = address(
            &file,
            &[("htmlServer", "En ligne"), ("htmlPassword", "~a+&b")],
        );
        let address = address.unwrap();
        assert!(address.starts_with("file:///"));
        assert!(address.ends_with("?htmlServer=En%20ligne&htmlPassword=%7Ea%2B%26b"));
        assert!(address.contains("/mes%20jeux/%C3%A9"));
        let path = reqwest::Url::parse(&address).unwrap().to_file_path();
        assert_eq!(path.unwrap(), file);
    }

    #[test]
    fn flash_trusts_only_the_folder_of_the_client() {
        let folder = tempfile::tempdir().unwrap();
        let client = Path::new("/jeux/é/client");
        trust(&folder.path().join("trust"), client).unwrap();
        let written = fs::read_to_string(folder.path().join("trust/alaxar.cfg")).unwrap();
        assert_eq!(written, "\u{feff}/jeux/é/client\n");
    }

    #[test]
    fn plays_at_60_frames_unless_the_classic_pack_is_chosen() {
        let saves = tempfile::tempdir().unwrap();
        assert_eq!(frame_rate(saves.path()).len(), 3);
        let options = saves.path().join("127.0.0.1/client/loader.swf");
        fs::create_dir_all(&options).unwrap();
        let options = options.join("ANKOPTIONSSO.sol");
        fs::write(&options, b"\0\x0aAssetsPack\x02\0\x0aremastered\0").unwrap();
        assert_eq!(frame_rate(saves.path()).len(), 3);
        fs::write(&options, b"\0\x0aAssetsPack\x02\0\x07classic\0").unwrap();
        assert!(frame_rate(saves.path()).is_empty());
    }

    #[test]
    fn imports_the_settings_of_the_previous_client_once() {
        let folder = tempfile::tempdir().unwrap();
        let (player, old) = (folder.path().join("player"), folder.path().join("old"));
        import_player_data(&player, &old);
        assert!(!player.exists());
        fs::create_dir_all(old.join("saves/127.0.0.1")).unwrap();
        fs::write(old.join("saves/127.0.0.1/a.sol"), "first").unwrap();
        import_player_data(&player, &old);
        let copied = player.join("saves/127.0.0.1/a.sol");
        assert_eq!(fs::read_to_string(&copied).unwrap(), "first");
        fs::write(old.join("saves/127.0.0.1/a.sol"), "second").unwrap();
        import_player_data(&player, &old);
        assert_eq!(fs::read_to_string(copied).unwrap(), "first");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_game_does_not_use_the_libraries_of_the_appimage() {
        let image = Path::new("/tmp/.mount_Alaxar");
        let clean = |value: &str| without_image(value.as_ref(), image);
        assert_eq!(clean("/usr/bin:/bin"), None);
        assert_eq!(
            clean("/tmp/.mount_Alaxar/usr/lib:/usr/lib"),
            Some("/usr/lib".into())
        );
        assert_eq!(clean("/tmp/.mount_Alaxar/usr/lib"), Some("".into()));
    }
}
