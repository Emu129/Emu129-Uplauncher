//! Mise à jour de l'Uplauncher par lui-même, à chaque lancement.
//!
//! Le module officiel de Tauri lit latest.json, télécharge le paquet du système et refuse tout paquet qui n'est pas
//! signé par notre clé. Sans réseau, ou si quelque chose échoue, l'Uplauncher reste ouvert dans sa version actuelle.

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::UpdaterExt;

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "step", rename_all = "camelCase")]
pub enum UpdateStatus {
    #[default]
    Checking,
    Downloading {
        version: String,
        percent: Option<u8>,
    },
    Installing {
        version: String,
    },
    UpToDate,
    Failed,
}

#[derive(Default)]
pub struct UpdateState(Mutex<UpdateStatus>);

#[derive(Serialize)]
pub struct Snapshot {
    version: String,
    status: UpdateStatus,
}

/// État au moment où la page s'ouvre : elle a pu manquer les premiers événements.
#[tauri::command]
pub fn update_status(app: AppHandle, state: State<'_, UpdateState>) -> Snapshot {
    log::info!("Window ready");
    Snapshot {
        version: app.package_info().version.to_string(),
        status: state.0.lock().unwrap().clone(),
    }
}

pub async fn run(app: AppHandle) {
    if let Err(error) = update(&app).await {
        log::error!("Update failed, version kept: {error}");
        publish(&app, UpdateStatus::Failed);
    }
}

async fn update(app: &AppHandle) -> tauri_plugin_updater::Result<()> {
    let updater = app.updater_builder().timeout(CHECK_TIMEOUT).build()?;
    let Some(mut update) = updater.check().await? else {
        log::info!("Uplauncher up to date");
        publish(app, UpdateStatus::UpToDate);
        return Ok(());
    };
    // Le délai court ne vaut que pour la vérification, pas pour le téléchargement.
    update.timeout = None;
    let version = update.version.clone();
    log::info!("Updating to {version}");

    let mut received = 0u64;
    let mut shown = None;
    let bytes = update
        .download(
            |chunk, total| {
                received += chunk as u64;
                let percent = percent(received, total);
                if percent != shown {
                    shown = percent;
                    publish(
                        app,
                        UpdateStatus::Downloading {
                            version: version.clone(),
                            percent,
                        },
                    );
                }
            },
            || {},
        )
        .await?;

    publish(
        app,
        UpdateStatus::Installing {
            version: version.clone(),
        },
    );
    log::info!("Installing {version}");
    // Sous Windows, install() ferme l'application : c'est l'installateur qui la relance.
    update.install(bytes)?;
    log::info!("Restarting");
    // Sinon la nouvelle version croirait l'ancienne encore ouverte, et s'effacerait devant elle.
    tauri_plugin_single_instance::destroy(app);
    app.restart()
}

fn percent(received: u64, total: Option<u64>) -> Option<u8> {
    total
        .filter(|total| *total > 0)
        .map(|total| (received.saturating_mul(100) / total).min(100) as u8)
}

fn publish(app: &AppHandle, status: UpdateStatus) {
    *app.state::<UpdateState>().0.lock().unwrap() = status.clone();
    if let Err(error) = app.emit("update-status", status) {
        log::warn!("Status not sent to the window: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_is_unknown_without_a_total() {
        assert_eq!(percent(10, None), None);
        assert_eq!(percent(10, Some(0)), None);
    }

    #[test]
    fn percent_never_exceeds_one_hundred() {
        assert_eq!(percent(50, Some(200)), Some(25));
        assert_eq!(percent(300, Some(200)), Some(100));
    }
}
