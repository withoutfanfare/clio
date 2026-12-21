//! Replay on the configured store. The saved examples belong to this device.
use crate::{AppState, BackendState, CommandError};
use clio_core::quality::checks::{
    self, Check, Gap, ResultRow,
    files::{self, Saved},
};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

fn folder(app: &AppHandle) -> Result<PathBuf, CommandError> {
    app.path()
        .app_local_data_dir()
        .map(|p| p.join("recall-checks"))
        .map_err(|_| CommandError::Config("Private checks folder unavailable.".into()))
}

#[tauri::command]
pub async fn cmd_recall_checks(
    app: AppHandle,
    namespace: String,
) -> Result<Vec<Saved>, CommandError> {
    Ok(files::list(&folder(&app)?, &namespace)?)
}

#[tauri::command]
pub async fn cmd_save_recall_check(app: AppHandle, check: Check) -> Result<Saved, CommandError> {
    Ok(files::save(&folder(&app)?, check)?)
}

#[tauri::command]
pub async fn cmd_remove_recall_check(
    app: AppHandle,
    namespace: String,
    id: String,
) -> Result<(), CommandError> {
    Ok(files::remove(&folder(&app)?, &namespace, &id)?)
}

#[tauri::command]
pub async fn cmd_run_recall_check(app: AppHandle, check: Check) -> Result<ResultRow, CommandError> {
    check.validate()?;
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json("memory_recall_check", serde_json::to_value(&check)?)
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        let embedding = match (&local.settings.embeddings, &local.backend) {
            (clio_core::embeddings::EmbeddingConfig::Local { .. }, BackendState::Ready(b)) => {
                clio_core::fusion::query_embedding_inline(
                    &local.settings.scoring,
                    Some(&check.question),
                    |q| Ok((b.embed_one(q)?, b.model_name().to_string())),
                )
            }
            _ => None,
        };
        Ok(checks::run(
            &local.conn,
            &check,
            &local.settings,
            embedding,
        )?)
    })
    .await
    .map_err(|_| CommandError::Core("Recall check failed.".into()))?
}

#[tauri::command]
pub async fn cmd_report_gap(app: AppHandle, gap: Gap) -> Result<bool, CommandError> {
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json("memory_report_gap", serde_json::to_value(&gap)?)
            .await;
    }
    let state = app.state::<AppState>();
    let local = state.local()?;
    Ok(checks::report_gap(&local.conn, &gap)?)
}
