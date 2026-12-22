//! Review queue adapters. All workspaces are included, as in `memory_inbox`.
use crate::{AppState, CommandError};
use clio_core::{
    models::Memory,
    review::{ReviewEdits, ReviewGroup, ReviewItem},
};
use tauri::{AppHandle, Manager, State};

fn decode_remote_inbox(value: serde_json::Value) -> Result<Vec<ReviewItem>, CommandError> {
    #[derive(serde::Deserialize)]
    struct InboxResponse {
        items: Vec<ReviewItem>,
        includes_edited: bool,
    }
    let unsupported = || {
        CommandError::Core(
        "This backend cannot confirm that edited captures remain in the inbox. Update the backend before reviewing captures here.".into(),
    )
    };
    let response: InboxResponse = serde_json::from_value(value).map_err(|_| unsupported())?;
    if !response.includes_edited {
        return Err(unsupported());
    }
    Ok(response.items)
}

#[tauri::command]
pub async fn cmd_inbox_list(state: State<'_, AppState>) -> Result<Vec<ReviewItem>, CommandError> {
    if let Some(remote) = state.remote() {
        let response = remote
            .call_json(
                "memory_inbox",
                serde_json::json!({
                    "action": "list", "limit": 100, "response_format": "json",
                    "include_status_scope": true
                }),
            )
            .await?;
        return decode_remote_inbox(response);
    }
    let app = state.local()?;
    Ok(clio_core::review::list_pending(&app.conn, 100)?)
}

#[tauri::command]
pub async fn cmd_inbox_groups(
    app: AppHandle,
    proposal_cursor: Option<String>,
    review_id: Option<String>,
) -> Result<Vec<ReviewGroup>, CommandError> {
    if review_id.is_some() && proposal_cursor.is_some() {
        return Err(CommandError::Core(
            "Choose a capture or an evidence page.".into(),
        ));
    }
    const GROUPS: u32 = 100;
    const PROPOSALS: u32 = clio_core::review::DEFAULT_PROPOSAL_LIMIT;
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json(
                "memory_inbox",
                serde_json::json!({
                    "action": "groups", "limit": GROUPS, "response_format": "json",
                    "proposal_limit": PROPOSALS, "proposal_cursor": proposal_cursor,
                    "review_id": review_id,
                }),
            )
            .await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(match (&review_id, &proposal_cursor) {
            (Some(id), _) => clio_core::review::group_for_review(&local.conn, id)?,
            (None, Some(cursor)) => {
                clio_core::review::list_group_after(&local.conn, cursor, PROPOSALS)?
            }
            (None, None) => clio_core::review::list_groups(&local.conn, GROUPS, PROPOSALS)?,
        })
    })
    .await
    .map_err(|e| CommandError::Core(format!("Inbox listing failed: {e}")))?
}

#[tauri::command]
pub async fn cmd_inbox_resolve(
    app: AppHandle,
    review_id: String,
    decision: String,
    revision: String,
) -> Result<Memory, CommandError> {
    if !matches!(decision.as_str(), "same" | "supersede" | "separate") {
        return Err(CommandError::Core(
            "Choose same, supersede or separate.".into(),
        ));
    }
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote.call_json(
            "memory_inbox",
            serde_json::json!({"action": decision, "review_id": review_id, "revision": revision}),
        ).await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        let memory = clio_core::review::resolve_duplicate(
            &local.conn,
            &review_id,
            &decision,
            &revision,
            &local.settings,
        )?;
        local.cache.clear_all();
        Ok(memory)
    })
    .await
    .map_err(|e| CommandError::Core(format!("Inbox decision failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::decode_remote_inbox;
    use serde_json::json;

    #[test]
    fn empty_old_backend_inbox_is_not_treated_as_a_complete_queue() {
        assert!(decode_remote_inbox(json!([])).is_err());
        assert!(decode_remote_inbox(json!({ "items": [] })).is_err());
        assert!(decode_remote_inbox(json!({ "items": [], "includes_edited": false })).is_err());
    }

    #[test]
    fn empty_inbox_is_valid_when_the_backend_confirms_edited_visibility() {
        assert!(
            decode_remote_inbox(json!({ "items": [], "includes_edited": true }))
                .unwrap()
                .is_empty()
        );
    }
}

#[tauri::command]
pub async fn cmd_inbox_approve(
    state: State<'_, AppState>,
    review_id: String,
    expected_revision: String,
) -> Result<Memory, CommandError> {
    if let Some(remote) = state.remote() {
        return remote
            .call_json(
                "memory_inbox",
                serde_json::json!({"action": "approve_checked", "review_id": review_id, "expected_revision": expected_revision}),
            )
            .await;
    }
    let app = state.local()?;
    let memory = clio_core::review::approve_review_checked(
        &app.conn,
        &review_id,
        &app.settings,
        &expected_revision,
    )?;
    app.cache.clear_all();
    Ok(memory)
}

#[tauri::command]
pub async fn cmd_inbox_reject(
    state: State<'_, AppState>,
    review_id: String,
    revision: String,
) -> Result<ReviewItem, CommandError> {
    if let Some(remote) = state.remote() {
        return remote
            .call_json(
                "memory_inbox",
                serde_json::json!({"action": "reject_checked", "review_id": review_id, "revision": revision}),
            )
            .await;
    }
    let app = state.local()?;
    Ok(clio_core::review::reject_review_checked(
        &app.conn, &review_id, &revision,
    )?)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn cmd_inbox_edit(
    state: State<'_, AppState>,
    review_id: String,
    expected_revision: String,
    namespace: Option<String>,
    kind: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    tags: Option<Vec<String>>,
    importance: Option<i32>,
) -> Result<ReviewItem, CommandError> {
    if expected_revision.is_empty() {
        return Err(CommandError::Core(
            "Update the backend and refresh the capture before editing it.".into(),
        ));
    }
    if importance.is_some_and(|value| !(1..=5).contains(&value)) {
        return Err(CommandError::Core(
            "Importance must be between 1 and 5.".into(),
        ));
    }
    if let Some(remote) = state.remote() {
        return remote.call_json("memory_inbox", serde_json::json!({
            "action": "edit_checked", "review_id": review_id, "expected_revision": expected_revision,
            "namespace": namespace,
            "kind": kind, "title": title, "summary": summary, "tags": tags, "importance": importance,
        })).await;
    }
    let app = state.local()?;
    Ok(clio_core::review::edit_review_at(
        &app.conn,
        &review_id,
        &ReviewEdits {
            namespace,
            kind,
            title: title.map(Some),
            summary: summary.map(Some),
            tags,
            importance,
            confidence: None,
        },
        Some(&expected_revision),
    )?)
}
