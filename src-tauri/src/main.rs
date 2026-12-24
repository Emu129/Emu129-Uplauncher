// Pas de console derrière la fenêtre sous Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod self_update;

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
        .manage(UpdateState::default())
        .invoke_handler(tauri::generate_handler![update_status])
        .setup(|app| {
            log::info!("Uplauncher {} started", app.package_info().version);
            // Lancée ici et pas par la page : une version dont l'écran serait cassé peut encore se mettre à jour.
            tauri::async_runtime::spawn(self_update::run(app.handle().clone()));
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("cannot start the uplauncher");
}
