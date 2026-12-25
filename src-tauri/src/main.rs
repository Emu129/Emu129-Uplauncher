// Pas de console derrière la fenêtre sous Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod game;
mod self_update;

use game::{choose_directory, game_status, install_game, repair_game, retry_game, GameState};
use self_update::{update_status, UpdateState};
use tauri_plugin_log::{Target, TargetKind};

fn main() {
    tauri::Builder::default()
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
        .manage(UpdateState::default())
        .manage(GameState::default())
        .invoke_handler(tauri::generate_handler![
            update_status,
            game_status,
            choose_directory,
            install_game,
            repair_game,
            retry_game
        ])
        .setup(|app| {
            log::info!("Uplauncher {} started", app.package_info().version);
            // Lancée ici et pas par la page : une version dont l'écran serait cassé peut encore se mettre à jour.
            let app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                self_update::run(app.clone()).await;
                game::run(&app);
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("cannot start the uplauncher");
}
