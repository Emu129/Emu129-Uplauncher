//! Installation et mise à jour du jeu : ce que la page affiche et demande. Le travail est fait par `install`.

mod error;
mod install;
mod manifest;
mod play;

pub use install::http_client;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::account;

use error::{Error, Result};
use install::{Check, Installed, Progress, Source, Space};
use manifest::Player;
use play::{Paths, PlayProblem, Session};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// Uplauncher resté ouvert : au-delà, le jeu est revérifié avant d'être lancé.
const RECHECK_DELAY: Duration = Duration::from_secs(10 * 60);
const WATCH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(
    tag = "step",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GameStatus {
    /// L'Uplauncher se met d'abord à jour lui-même.
    #[default]
    Waiting,
    Checking,
    NotInstalled {
        directory: PathBuf,
        space: Space,
    },
    Installing {
        progress: Progress,
        /// Une version est déjà là : c'est une mise à jour ou une réparation.
        update: bool,
    },
    Installed {
        version: String,
        directory: PathBuf,
        /// Pourquoi la mise à jour ou la réparation n'a pas pu se faire. Le jeu reste utilisable.
        problem: Option<&'static str>,
        /// Lecteur avec lequel le jeu s'ouvrira.
        player: Player,
        has_flash: bool,
    },
    Failed {
        reason: &'static str,
        directory: PathBuf,
    },
}

/// Fenêtres du jeu ouvertes par cet Uplauncher.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PlayStatus {
    windows: usize,
    problem: Option<PlayProblem>,
}

#[derive(Default)]
pub struct GameState(Mutex<Game>);

#[derive(Default)]
pub struct PlayState {
    session: Mutex<Session>,
    status: Mutex<PlayStatus>,
}

#[derive(Default)]
struct Game {
    status: GameStatus,
    /// Dossier affiché, choisi par le joueur ou proposé.
    directory: PathBuf,
    /// Une seule tâche à la fois, même si un bouton est cliqué deux fois.
    busy: bool,
    last_check: Option<Instant>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    game_directory: Option<PathBuf>,
    #[serde(default)]
    player: Player,
}

#[tauri::command]
pub fn game_status(state: State<'_, GameState>) -> GameStatus {
    state.0.lock().unwrap().status.clone()
}

/// Ouvre le choix du dossier. Ne change rien si le joueur annule.
#[tauri::command]
pub fn choose_directory(app: AppHandle) {
    in_background(&app, |app| {
        let Some(chosen) = app.dialog().file().blocking_pick_folder() else {
            return Ok(());
        };
        let chosen = chosen
            .into_path()
            .map_err(|e| Error::Write(std::io::Error::other(e)))?;
        propose(app, &chosen)
    });
}

#[tauri::command]
pub fn install_game(app: AppHandle) {
    in_background(&app, |app| install(app, &directory(app), Check::Quick));
}

#[tauri::command]
pub fn repair_game(app: AppHandle) {
    in_background(&app, |app| install(app, &directory(app), Check::Full));
}

/// Change de lecteur : télécharge Flash s'il est choisi, le retire sinon.
#[tauri::command]
pub fn choose_player(app: AppHandle, player: Player) {
    in_background(&app, move |app| {
        if is_playing(app) {
            return Ok(());
        }
        log::info!("Player chosen: {}", player.name());
        let settings = read_settings(app);
        write_settings(app, &Settings { player, ..settings })?;
        install(app, &directory(app), Check::Quick)
    });
}

/// Reprend après une erreur : l'installation si elle avait commencé, sinon la proposition d'installer.
#[tauri::command]
pub fn retry_game(app: AppHandle) {
    in_background(&app, |app| open(app, &directory(app)));
}

#[tauri::command]
pub fn play_status(state: State<'_, PlayState>) -> PlayStatus {
    state.status.lock().unwrap().clone()
}

/// Ouvre une fenêtre du jeu, en plus de celles qui le sont déjà.
#[tauri::command]
pub fn play(app: AppHandle) {
    in_background(&app, play_with_account);
}

/// Pour un serveur local, ou le site injoignable : le jeu s'ouvre sur son propre écran de connexion.
#[tauri::command]
pub fn play_without_account(app: AppHandle) {
    in_background(&app, |app| open_window(app, &[]));
}

fn play_with_account(app: &AppHandle) -> Result<()> {
    // Avant de demander un jeton, qui ne vaut que quelques minutes.
    recheck(app)?;
    let Some(credentials) = account::credentials(app) else {
        return Ok(());
    };
    open_window(
        app,
        &[
            // Le jeton en dernier : Flash affiche le début de cette adresse dans sa fenêtre.
            ("htmlConfiguration", "Perso"),
            ("htmlServer", "En ligne"),
            ("htmlLogin", &credentials.username),
            ("htmlPassword", &credentials.token),
        ],
    )
}

/// Adresse du site : jeu, comptes et relais.
pub fn server(app: &AppHandle) -> String {
    source(app).map_or_else(|_| String::new(), |source| source.server())
}

/// Montre le dossier des journaux : Uplauncher, relais et jeu.
#[tauri::command]
pub fn open_logs(app: AppHandle) {
    let opened = app.path().app_log_dir().map(|directory| {
        app.opener()
            .open_path(directory.to_string_lossy(), None::<&str>)
    });
    if !matches!(opened, Ok(Ok(()))) {
        log::error!("Cannot open the logs folder: {opened:?}");
    }
}

/// Au lancement, une fois l'Uplauncher à jour. `play` : ouvre le jeu aussitôt, s'il est installé.
pub fn run(app: &AppHandle, play: bool) {
    let handle = app.clone();
    thread::spawn(move || account::restore(&handle));
    in_background(app, move |app| {
        let directory = match read_settings(app).game_directory {
            Some(directory) => directory,
            None => default_directory(app)?,
        };
        set_directory(app, &directory);
        open(app, &directory)?;
        if play && Installed::read(&directory).is_some() {
            open_window(app, &[])?;
        }
        Ok(())
    });
}

pub fn is_playing(app: &AppHandle) -> bool {
    app.state::<PlayState>().session.lock().unwrap().windows() > 0
}

/// L'Uplauncher se ferme pour de bon : rien ne doit rester derrière lui.
pub fn stop(app: &AppHandle) {
    let state = app.state::<PlayState>();
    state.session.lock().unwrap().close_all();
}

/// Remet le jeu à jour si l'Uplauncher est ouvert depuis longtemps, sauf si on y joue déjà.
fn recheck(app: &AppHandle) -> Result<()> {
    let last_check = app.state::<GameState>().0.lock().unwrap().last_check;
    if !is_playing(app) && last_check.is_none_or(|last| last.elapsed() > RECHECK_DELAY) {
        install(app, &directory(app), Check::Quick)?;
    }
    Ok(())
}

fn open_window(app: &AppHandle, parameters: &[(&str, &str)]) -> Result<()> {
    recheck(app)?;
    let game = directory(app);
    let paths = Paths {
        reader: chosen_player(app, &Installed::read(&game).unwrap_or_default()),
        flash_trust: flash_trust_directory(app)?,
        game,
        player: player_directory(app)?,
        logs: app.path().app_log_dir().map_err(no_directory)?,
    };
    let server = server(app);
    let opened = {
        let state = app.state::<PlayState>();
        let mut session = state.session.lock().unwrap();
        let first = session.windows() == 0;
        session.open(&paths, &server, parameters).map(|()| first)
    };
    publish_play(app, opened.as_ref().err().copied());
    if let Ok(true) = opened {
        let app = app.clone();
        thread::spawn(move || watch(&app));
    }
    Ok(())
}

/// Suit les fenêtres du jeu jusqu'à la fermeture de la dernière.
fn watch(app: &AppHandle) {
    let mut count = usize::MAX;
    while count > 0 {
        thread::sleep(WATCH_INTERVAL);
        let (problem, windows) = {
            let state = app.state::<PlayState>();
            let mut session = state.session.lock().unwrap();
            (session.update(), session.windows())
        };
        if windows != count || problem.is_some() {
            count = windows;
            publish_play(app, problem);
        }
    }
    // Fenêtre fermée par le joueur pendant qu'il jouait : l'Uplauncher ne restait que pour le relais.
    let hidden = app
        .get_webview_window("main")
        .is_some_and(|window| matches!(window.is_visible(), Ok(false)));
    if hidden {
        log::info!("Last game window closed, exiting");
        app.exit(0);
    }
}

fn publish_play(app: &AppHandle, problem: Option<PlayProblem>) {
    let state = app.state::<PlayState>();
    let windows = state.session.lock().unwrap().windows();
    let status = PlayStatus { windows, problem };
    *state.status.lock().unwrap() = status.clone();
    if let Err(error) = app.emit("play-status", status) {
        log::warn!("Status not sent to the window: {error}");
    }
}

/// Où Flash lit les dossiers qui ont le droit d'aller sur le réseau.
fn flash_trust_directory(app: &AppHandle) -> Result<PathBuf> {
    let paths = app.path();
    let home = || paths.home_dir().map_err(no_directory);
    let flash = match std::env::consts::OS {
        "windows" => paths
            .data_dir()
            .map_err(no_directory)?
            .join("Macromedia/Flash Player"),
        "macos" => home()?.join("Library/Preferences/Macromedia/Flash Player"),
        _ => home()?.join(".macromedia/Flash_Player"),
    };
    Ok(flash.join("#Security").join("FlashPlayerTrust"))
}

fn chosen_player(app: &AppHandle, installed: &Installed) -> Player {
    installed.player(read_settings(app).player)
}

/// Réglages du joueur, avec ceux de l'ancien client de bureau la première fois.
fn player_directory(app: &AppHandle) -> Result<PathBuf> {
    let paths = app.path();
    let player = paths
        .app_local_data_dir()
        .map_err(no_directory)?
        .join("player");
    let data = paths.local_data_dir().map_err(no_directory)?;
    let old = match std::env::consts::OS {
        "windows" => data.join("Emu129").join("Client-Ruffle").join("ruffle"),
        "macos" => data.join("Emu129"),
        _ => data.join("emu129"),
    };
    play::import_player_data(&player, &old);
    Ok(player)
}

fn open(app: &AppHandle, directory: &Path) -> Result<()> {
    if install::is_started(directory) {
        if Installed::read(directory).is_none() {
            log::info!("Resuming the installation");
        }
        install(app, directory, Check::Quick)
    } else {
        propose(app, directory)
    }
}

fn propose(app: &AppHandle, chosen: &Path) -> Result<()> {
    set_directory(app, chosen);
    let directory = &install::target_directory(chosen)?;
    set_directory(app, directory);
    if Installed::read(directory).is_some() {
        return install(app, directory, Check::Quick);
    }
    publish(app, GameStatus::Checking);
    let source = source(app)?;
    let space = source.space(&source.manifest()?, directory)?;
    log::info!("Game not installed, {} bytes to download", space.download);
    publish(
        app,
        GameStatus::NotInstalled {
            directory: directory.clone(),
            space,
        },
    );
    Ok(())
}

fn install(app: &AppHandle, directory: &Path, check: Check) -> Result<()> {
    publish(app, GameStatus::Checking);
    let settings = Settings {
        game_directory: Some(directory.into()),
        ..read_settings(app)
    };
    write_settings(app, &settings)?;
    let previous = Installed::read(directory);
    let last = Mutex::new(None::<Instant>);
    let result = source(app).and_then(|source| {
        install::install(&source, directory, check, &|progress| {
            let mut last = last.lock().unwrap();
            if last.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL) {
                *last = Some(Instant::now());
                let update = previous.is_some();
                publish(app, GameStatus::Installing { progress, update });
            }
        })
    });
    app.state::<GameState>().0.lock().unwrap().last_check = Some(Instant::now());
    match (result, &previous) {
        (Ok(installed), _) => show_installed(app, &installed, directory, None),
        (Err(error), Some(previous)) if !install::is_half_placed(directory) => {
            log::warn!("Game kept as it is: {error}");
            show_installed(app, previous, directory, Some(error.code()));
        }
        (Err(error), _) => return Err(error),
    }
    Ok(())
}

fn show_installed(
    app: &AppHandle,
    installed: &Installed,
    directory: &Path,
    problem: Option<&'static str>,
) {
    log::info!("Game {} ready", installed.version);
    publish(
        app,
        GameStatus::Installed {
            version: installed.version.clone(),
            directory: directory.into(),
            problem,
            player: chosen_player(app, installed),
            has_flash: installed.has_flash,
        },
    );
}

/// Travaille hors du fil de la fenêtre, et affiche l'erreur s'il y en a une.
fn in_background(app: &AppHandle, action: impl FnOnce(&AppHandle) -> Result<()> + Send + 'static) {
    {
        let state = app.state::<GameState>();
        let mut game = state.0.lock().unwrap();
        if game.busy {
            return;
        }
        game.busy = true;
    }
    let app = app.clone();
    thread::spawn(move || {
        let result = action(&app);
        // Libéré avant d'afficher : le bouton « Réessayer » doit marcher dès qu'il est visible.
        app.state::<GameState>().0.lock().unwrap().busy = false;
        if let Err(error) = result {
            log::error!("Game installation: {error}");
            let reason = error.code();
            let directory = directory(&app);
            publish(&app, GameStatus::Failed { reason, directory });
        }
    });
}

fn publish(app: &AppHandle, status: GameStatus) {
    app.state::<GameState>().0.lock().unwrap().status = status.clone();
    if let Err(error) = app.emit("game-status", status) {
        log::warn!("Status not sent to the window: {error}");
    }
}

fn directory(app: &AppHandle) -> PathBuf {
    app.state::<GameState>().0.lock().unwrap().directory.clone()
}

fn set_directory(app: &AppHandle, directory: &Path) {
    app.state::<GameState>().0.lock().unwrap().directory = directory.into();
}

/// Dans le dossier du joueur : aucun droit administrateur n'est demandé.
fn default_directory(app: &AppHandle) -> Result<PathBuf> {
    let data = app.path().app_local_data_dir().map_err(no_directory)?;
    Ok(data.join("game"))
}

fn no_directory(error: tauri::Error) -> Error {
    Error::Write(std::io::Error::other(error))
}

/// L'adresse et la clé viennent de tauri.conf.json, inclus dans le programme.
fn source(app: &AppHandle) -> Result<Source> {
    let setting = |plugin: &str, name: &str| {
        app.config()
            .plugins
            .0
            .get(plugin)
            .and_then(|plugin| plugin.get(name)?.as_str())
            .unwrap_or_default()
    };
    Source::new(
        setting("game", "url"),
        setting("updater", "pubkey"),
        &format!(
            "{}-{}",
            match std::env::consts::OS {
                "macos" => "darwin",
                os => os,
            },
            std::env::consts::ARCH
        ),
        read_settings(app).player,
    )
}

fn settings_path(app: &AppHandle) -> Result<PathBuf> {
    let directory = app.path().app_config_dir().map_err(no_directory)?;
    Ok(directory.join("settings.json"))
}

fn read_settings(app: &AppHandle) -> Settings {
    settings_path(app)
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn write_settings(app: &AppHandle, settings: &Settings) -> Result<()> {
    let path = settings_path(app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(settings).unwrap())?;
    Ok(())
}
