//! Installation du jeu : ce que la page affiche et demande. Le travail est fait par `install`.

mod error;
mod install;
mod manifest;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use error::{Error, Result};
use install::{Installed, Progress, Source, Space};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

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
    },
    Installed {
        version: String,
        directory: PathBuf,
    },
    Failed {
        reason: &'static str,
        directory: PathBuf,
    },
}

#[derive(Default)]
pub struct GameState(Mutex<Game>);

#[derive(Default)]
struct Game {
    status: GameStatus,
    /// Dossier affiché, choisi par le joueur ou proposé.
    directory: PathBuf,
    /// Une seule tâche à la fois, même si un bouton est cliqué deux fois.
    busy: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    game_directory: Option<PathBuf>,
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
    in_background(&app, |app| install(app, &directory(app)));
}

/// Reprend après une erreur : l'installation si elle avait commencé, sinon la proposition d'installer.
#[tauri::command]
pub fn retry_game(app: AppHandle) {
    in_background(&app, |app| open(app, &directory(app)));
}

/// Au lancement, une fois l'Uplauncher à jour.
pub fn run(app: &AppHandle) {
    in_background(app, |app| {
        let directory = match read_settings(app).game_directory {
            Some(directory) => directory,
            None => default_directory(app)?,
        };
        set_directory(app, &directory);
        open(app, &directory)
    });
}

fn open(app: &AppHandle, directory: &Path) -> Result<()> {
    if let Some(installed) = Installed::read(directory) {
        show_installed(app, installed, directory);
        Ok(())
    } else if install::is_started(directory) {
        log::info!("Resuming the installation");
        install(app, directory)
    } else {
        propose(app, directory)
    }
}

fn propose(app: &AppHandle, chosen: &Path) -> Result<()> {
    set_directory(app, chosen);
    let directory = &install::target_directory(chosen)?;
    set_directory(app, directory);
    if let Some(installed) = Installed::read(directory) {
        write_settings(app, directory)?;
        show_installed(app, installed, directory);
        return Ok(());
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

fn install(app: &AppHandle, directory: &Path) -> Result<()> {
    publish(app, GameStatus::Checking);
    write_settings(app, directory)?;
    let last = Mutex::new(None::<Instant>);
    let installed = install::install(&source(app)?, directory, &|progress| {
        let mut last = last.lock().unwrap();
        if last.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL) {
            *last = Some(Instant::now());
            publish(app, GameStatus::Installing { progress });
        }
    })?;
    show_installed(app, installed, directory);
    Ok(())
}

fn show_installed(app: &AppHandle, installed: Installed, directory: &Path) {
    log::info!("Game {} ready", installed.version);
    publish(
        app,
        GameStatus::Installed {
            version: installed.version,
            directory: directory.into(),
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

fn write_settings(app: &AppHandle, directory: &Path) -> Result<()> {
    let settings = Settings {
        game_directory: Some(directory.into()),
    };
    let path = settings_path(app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(&settings).unwrap())?;
    Ok(())
}
