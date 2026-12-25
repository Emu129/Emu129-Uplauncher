// Pas de console derrière la fenêtre sous Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod game;
mod self_update;

use account::AccountState;
use game::{GameState, PlayState};
use self_update::UpdateState;
use tauri::{AppHandle, Manager, RunEvent, WindowEvent};
use tauri_plugin_log::{Target, TargetKind};

/// Lance le jeu dès qu'il est à jour, sans attendre un clic.
const PLAY_OPTION: &str = "--play";

fn main() {
    let app = tauri::Builder::default()
        // En premier : un second Uplauncher montre la fenêtre du premier et s'arrête là.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_window(app);
        }))
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .targets([
                    Target::new(TargetKind::Stdout),
                    Target::new(TargetKind::LogDir {
                        file_name: Some("uplauncher".into()),
                    }),
                ])
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(UpdateState::default())
        .manage(GameState::default())
        .manage(PlayState::default())
        .manage(AccountState::default())
        .invoke_handler(tauri::generate_handler![
            self_update::update_status,
            game::game_status,
            game::choose_directory,
            game::install_game,
            game::repair_game,
            game::retry_game,
            game::choose_player,
            game::play_status,
            game::play,
            game::play_without_account,
            game::open_logs,
            account::account_status,
            account::login,
            account::login_with_authelia,
            account::cancel_login,
            account::logout
        ])
        .on_window_event(|window, event| {
            // Le relais vit avec l'Uplauncher : tant qu'on joue, fermer sa fenêtre ne fait que la cacher.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if game::is_playing(window.app_handle()) {
                    log::info!("Window hidden while the game is open");
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .setup(|app| {
            log::info!("Uplauncher {} started", app.package_info().version);
            // Lancée ici et pas par la page : une version dont l'écran serait cassé peut encore se mettre à jour.
            let app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                self_update::run(app.clone()).await;
                game::run(&app, std::env::args().any(|option| option == PLAY_OPTION));
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("cannot start the uplauncher");
    app.run(|app, event| match event {
        RunEvent::Exit => {
            game::stop(app);
            account::stop(app);
        }
        // Clic sur l'icône du Dock.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(app),
        _ => {}
    });
}

pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
