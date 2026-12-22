use tauri::{AppHandle, Manager, State};

use clio_core::models::{MemoryStats, RecentEntry};

use crate::{AppState, CommandError};

#[tauri::command]
pub async fn cmd_stats(
    state: State<'_, AppState>,
    namespace: Option<String>,
) -> Result<MemoryStats, CommandError> {
    if let Some(remote) = state.remote() {
        return remote
            .call_json(
                "memory_stats",
                serde_json::json!({ "namespace": namespace, "response_format": "json" }),
            )
            .await;
    }

    let app = state.local()?;
    let stats = clio_core::stats::memory_stats(&app.conn, namespace.as_deref())?;
    Ok(stats)
}

#[tauri::command]
pub async fn cmd_activity(
    state: State<'_, AppState>,
    namespace: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<RecentEntry>, CommandError> {
    if let Some(remote) = state.remote() {
        return remote
            .call_json(
                "memory_activity",
                serde_json::json!({
                    "namespace": namespace,
                    "limit": limit.unwrap_or(20),
                    "response_format": "json",
                }),
            )
            .await;
    }

    let app = state.local()?;
    let entries =
        clio_core::stats::recent_activity(&app.conn, namespace.as_deref(), limit.unwrap_or(20))?;
    Ok(entries)
}

#[tauri::command]
pub async fn cmd_memory_quality(
    app: AppHandle,
    namespace: Option<String>,
) -> Result<clio_core::quality::Report, CommandError> {
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json(
                "memory_quality",
                serde_json::json!({
                    "namespace": namespace, "response_format":"json"
                }),
            )
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(clio_core::quality::report(
            &local.conn,
            namespace.as_deref(),
            local.settings.scoring.working_memory,
        )?)
    })
    .await
    .map_err(|e| CommandError::Core(format!("Quality report failed: {e}")))?
}

#[tauri::command]
pub async fn cmd_quality_feedback(
    app: AppHandle,
    memory_id: String,
    updated_at: String,
    verdict: String,
    delivery_id: Option<String>,
) -> Result<bool, CommandError> {
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json(
                "memory_quality_feedback",
                serde_json::json!({
                    "memory_id":memory_id, "updated_at":updated_at, "verdict":verdict,
                    "delivery_id":delivery_id
                }),
            )
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(clio_core::quality::feedback_for_delivery(
            &local.conn,
            &memory_id,
            &updated_at,
            &verdict,
            delivery_id.as_deref(),
        )?)
    })
    .await
    .map_err(|e| CommandError::Core(format!("Quality feedback failed: {e}")))?
}

#[tauri::command]
pub async fn cmd_continuity(
    app: AppHandle,
    namespace: String,
    fact_key: Option<String>,
) -> Result<clio_core::continuity::Report, CommandError> {
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json(
                "memory_continuity",
                serde_json::json!({ "namespace": namespace, "fact_key": fact_key }),
            )
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(clio_core::continuity::report(
            &local.conn,
            &namespace,
            None,
            None,
            fact_key.as_deref(),
        )?)
    })
    .await
    .map_err(|e| CommandError::Core(format!("Project handover failed: {e}")))?
}

/// Pure preview. Confirmation uses the same local or remote store as New memory.
#[tauri::command]
pub fn cmd_prepare_reading(
    namespace: String,
    fact_key: String,
    value: String,
    source: String,
    observed_at: Option<String>,
) -> Result<clio_core::models::RememberInput, CommandError> {
    Ok(clio_core::continuity::prepare_reading(
        &namespace,
        &fact_key,
        &value,
        &source,
        observed_at.as_deref(),
    )?)
}

#[tauri::command]
pub async fn cmd_review_commitment(
    app: AppHandle,
    namespace: String,
    memory_id: String,
    evidence_id: String,
    revision: String,
    action: String,
    remaining: Option<String>,
) -> Result<bool, CommandError> {
    let decision = clio_core::continuity::Decision {
        namespace,
        memory_id,
        evidence_id,
        revision,
        action,
        remaining,
    };
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json("memory_review_commitment", serde_json::json!(decision))
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(clio_core::continuity::decide(&local.conn, &decision)?)
    })
    .await
    .map_err(|e| CommandError::Core(format!("Commitment review failed: {e}")))?
}

#[tauri::command]
pub async fn cmd_local_reliability() -> Result<serde_json::Value, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| CommandError::Core("Home folder unavailable.".into()))?;
        let spool = std::env::var_os("CLIO_CAPTURE_SPOOL").map(std::path::PathBuf::from);
        Ok(clio_core::continuity::reliability(
            std::path::Path::new(&home),
            spool.as_deref(),
        ))
    })
    .await
    .map_err(|e| CommandError::Core(format!("Local checks failed: {e}")))?
}
