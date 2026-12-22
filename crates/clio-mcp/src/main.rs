//! Clio MCP Server
//!
//! A Model Context Protocol server exposing the Clio shared memory system.
//! Communicates over stdin/stdout using JSON-RPC. All logging goes to stderr.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::fd::AsRawFd;

use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    Implementation, ListResourceTemplatesResult, ListResourcesResult, PaginatedRequestParams,
    RawResource, RawResourceTemplate, ReadResourceRequestParams, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate, ServerCapabilities, ServerInfo,
};
use rmcp::{ErrorData, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use clio_core::error::ClioError;
use clio_core::models::{
    LinkInput, Memory, RecallItem, RecallQuery, RecallResult, RememberInput, SortOrder, UpdateInput,
};
use clio_core::work_reports;

// ---------------------------------------------------------------------------
// Parameter types for MCP tools
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkReportParams {
    /// Explicit work observation. It never grants acceptance or completion authority.
    #[schemars(schema_with = "work_report_schema")]
    report: work_reports::WorkReport,
}

fn work_report_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object", "additionalProperties": false,
        "required": ["project", "task", "task_title", "source", "session_id", "run_id", "sequence",
            "observed_at", "worktree", "revision", "state", "summary", "next_step", "next_actor", "evidence", "evidence_status"],
        "properties": {
            "project": {"type": "string", "minLength": 1, "maxLength": 240, "description": "Exact explicit project identity; never inferred from cwd."},
            "task": {"type": "string", "minLength": 1, "maxLength": 240},
            "task_title": {"type": "string", "minLength": 1, "maxLength": 240},
            "source": {"type": "string", "minLength": 1, "maxLength": 240},
            "session_id": {"type": "string", "minLength": 1, "maxLength": 240},
            "run_id": {"type": "string", "minLength": 1, "maxLength": 240},
            "sequence": {"type": "integer", "minimum": 0, "description": "Register with zero; increment for each update. Replay the identical payload when retrying."},
            "observed_at": {"type": "integer", "minimum": 0, "description": "Observation time as UTC Unix seconds, no later than server receipt time."},
            "worktree": {"type": "string", "minLength": 1, "maxLength": 2000},
            "revision": {"type": "string", "minLength": 1, "maxLength": 240},
            "state": {"type": "string", "enum": ["running", "waiting", "stopped", "implemented"]},
            "summary": {"type": "string", "maxLength": 1000},
            "next_step": {"type": "string", "maxLength": 1000},
            "next_actor": {"type": "string", "enum": ["agent", "user", "other", "none"]},
            "evidence": {"type": "array", "maxItems": 32, "items": {"type": "string", "minLength": 1, "maxLength": 2000}},
            "evidence_status": {"type": "string", "enum": ["current", "unavailable"]},
            "supersedes": {"anyOf": [{"type": "null"}, {
                "type": "object", "additionalProperties": false, "required": ["source", "run_id"],
                "properties": {
                    "source": {"type": "string", "minLength": 1, "maxLength": 240},
                    "run_id": {"type": "string", "minLength": 1, "maxLength": 240}
                }
            }]}
        }
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkOverviewParams {
    /// Exact explicit project identity. Omit to show all reported projects.
    project: Option<String>,
    /// Nonnegative freshness window in seconds; defaults to 300.
    #[schemars(range(min = 0))]
    stale_after_secs: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkHistoryParams {
    source: String,
    run_id: String,
}

fn work_now() -> Result<i64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("Clock error: {e}"))?
        .as_secs()
        .try_into()
        .map_err(|e| format!("Clock error: {e}"))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RememberParams {
    /// Namespace. Auto-detected if omitted.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,

    /// Kind. `decision` and `constraint` are what briefs surface; otherwise
    /// fact, task, snippet or note (default).
    #[serde(default = "default_kind")]
    kind: String,

    /// Short title.
    #[serde(default)]
    title: Option<String>,

    /// Summary.
    #[serde(default)]
    summary: Option<String>,

    /// Content (required).
    content: String,

    /// Tags.
    #[serde(default)]
    tags: Vec<String>,

    /// Source system.
    #[serde(default)]
    source: Option<String>,

    /// Source reference ID.
    #[serde(default)]
    source_ref: Option<String>,

    /// Confidence 0.0–1.0.
    #[serde(default)]
    confidence: Option<f64>,

    /// Importance 1–5.
    #[serde(default = "default_importance")]
    importance: i32,

    /// Metadata JSON.
    #[serde(default = "default_metadata")]
    metadata: serde_json::Value,

    /// Valid-from ISO-8601.
    #[serde(default)]
    valid_from: Option<String>,

    /// Valid-until ISO-8601.
    #[serde(default)]
    valid_until: Option<String>,

    /// Replace the record with the same source+source_ref instead of inserting.
    #[serde(default)]
    upsert: bool,

    /// json (default, the whole record) | compact (a short receipt).
    #[serde(default = "default_write_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UpdateParams {
    /// Memory ID to update in place.
    memory_id: String,

    /// Reject the write if the memory has changed since this timestamp.
    expected_updated_at: String,

    #[serde(default)]
    namespace: Option<String>,

    #[serde(default)]
    kind: Option<String>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    title: Option<Option<String>>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    summary: Option<Option<String>>,

    #[serde(default)]
    content: Option<String>,

    #[serde(default)]
    tags: Option<Vec<String>>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    source: Option<Option<String>>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    source_ref: Option<Option<String>>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    confidence: Option<Option<f64>>,

    #[serde(default)]
    importance: Option<i32>,

    #[serde(default)]
    metadata: Option<serde_json::Value>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    valid_from: Option<Option<String>>,

    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    valid_until: Option<Option<String>>,

    /// json (default, the whole record) | compact (a short receipt).
    #[serde(default = "default_write_format")]
    response_format: String,
}

fn deserialize_nullable_patch<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RecallParams {
    /// Browse working, long_term, protected or all records. Omit for normal recall.
    #[serde(default)]
    tier: Option<String>,
    /// Include expired memories for historical retrieval.
    #[serde(default)]
    include_expired: bool,

    /// Words to find. Omit to list recent memories.
    #[serde(default)]
    query: Option<String>,

    /// Namespace filter.
    #[serde(default)]
    namespace: Option<String>,

    /// Search across all namespaces (ignores namespace and cwd).
    #[serde(default)]
    global: bool,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,

    /// Kind filter.
    #[serde(default)]
    kind: Option<String>,

    /// Tag filter.
    #[serde(default)]
    tags: Vec<String>,

    /// Require all tags to match.
    #[serde(default = "default_true")]
    match_all_tags: bool,

    /// Minimum importance (1–5).
    #[serde(default)]
    importance_min: Option<i32>,

    /// Maximum importance (1–5).
    #[serde(default)]
    importance_max: Option<i32>,

    /// Sort a listing: updated_desc, updated_asc, importance_desc, importance_asc,
    /// created_desc, created_asc. Has no effect with `query` (best match first).
    #[serde(default)]
    sort_by: Option<String>,

    /// Include archived.
    #[serde(default)]
    include_archived: bool,

    /// Return only archived memories.
    #[serde(default)]
    archived_only: bool,

    /// Max results.
    #[serde(default = "default_limit")]
    limit: u32,

    /// Pagination offset.
    #[serde(default)]
    offset: u32,

    /// markdown (default) | compact (the same fields as JSON) | json (whole
    /// records, several times larger).
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GetParams {
    /// Memory ID.
    memory_id: String,

    /// Format: markdown|json.
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RecentParams {
    /// Include expired memories for historical retrieval.
    #[serde(default)]
    include_expired: bool,

    #[serde(default)]
    namespace: Option<String>,

    #[serde(default)]
    kind: Option<String>,

    #[serde(default)]
    tags: Vec<String>,

    #[serde(default = "default_true")]
    match_all_tags: bool,

    #[serde(default)]
    importance_min: Option<i32>,

    #[serde(default)]
    importance_max: Option<i32>,

    #[serde(default)]
    sort_by: Option<String>,

    #[serde(default)]
    include_archived: bool,

    #[serde(default)]
    archived_only: bool,

    #[serde(default)]
    offset: u32,

    #[serde(default = "default_limit")]
    limit: u32,

    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LinkParams {
    /// Source memory ID.
    from_memory_id: String,

    /// Target memory ID.
    to_memory_id: String,

    /// Relationship type.
    #[serde(default = "default_relationship")]
    relationship: String,

    /// Link metadata.
    #[serde(default = "default_metadata")]
    metadata: serde_json::Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ArchiveParams {
    /// Memory ID.
    memory_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ContinuityParams {
    namespace: Option<String>,
    cwd: Option<String>,
    /// Start at an RFC 3339 timestamp, otherwise the previous session's first delivery.
    since: Option<String>,
    /// Current session, excluded from the previous-session lookup.
    session_id: Option<String>,
    /// Also show dated observations supporting or disputing this key.
    fact_key: Option<String>,
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviewCommitmentParams {
    namespace: String,
    memory_id: String,
    evidence_id: String,
    revision: String,
    /// keep, partial or resolve.
    action: String,
    /// Required only for partial. One user-confirmed remaining action.
    remaining: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct QualityFeedbackParams {
    memory_id: String,
    /// Receipt from memory_quality. Required for unhelpful and incomplete.
    delivery_id: Option<String>,
    updated_at: String,
    verdict: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RecallCheckParams {
    namespace: String,
    question: String,
    expected: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RecallGapParams {
    namespace: String,
    check_id: String,
    kind: String,
    memory_id: Option<String>,
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SuggestionRatings {
    /// Opaque reference printed with this set of Clio suggestions.
    receipt: String,
    /// Numbers that materially helped with this task.
    #[serde(default)]
    useful: Vec<u8>,
    /// Numbers that were clearly irrelevant to this task. Skip uncertain items.
    #[serde(default)]
    unhelpful: Vec<u8>,
    /// Shown source was relevant but the excerpt omitted the answer.
    #[serde(default)]
    incomplete: Vec<u8>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FeedbackParams {
    /// Memory ID.
    memory_id: String,
    /// useful, wrong, stale or missed. A miss needs a session ID.
    verdict: String,
    /// Current session ID; one verdict per memory and session.
    session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UnarchiveParams {
    /// Memory ID.
    memory_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DeleteParams {
    /// Memory ID.
    memory_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MoveNamespaceParams {
    /// Memory ID to move.
    memory_id: String,
    /// Target namespace (e.g. "project:my-app", "global").
    namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct NamespaceDeleteParams {
    /// Namespace to permanently delete. The global namespace is protected.
    namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GetLinksParams {
    /// Memory ID.
    memory_id: String,

    /// outgoing (default), incoming or both.
    #[serde(default)]
    direction: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CaptureParams {
    /// Text to classify.
    text: String,

    /// Namespace override.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionCheckpointParams {
    /// Redacted session-delta digest to distil.
    text: String,

    /// Capturing agent, e.g. claude-session.
    source: String,

    /// Client session identifier.
    session_id: String,

    /// Monotonic transcript cursor marking where this delta ends.
    cursor: i64,

    /// Namespace override applied to every extracted memory.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Git branch active during the session.
    #[serde(default)]
    branch: Option<String>,

    /// Ticket/issue identifier associated with the work.
    #[serde(default)]
    ticket: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchParams {
    /// Include expired memories for historical retrieval.
    #[serde(default)]
    include_expired: bool,

    /// A question or description, in your own words.
    query: String,

    /// Namespace filter.
    #[serde(default)]
    namespace: Option<String>,

    /// Search across all namespaces (ignores namespace and cwd).
    #[serde(default)]
    global: bool,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,

    /// Include archived.
    #[serde(default)]
    include_archived: bool,

    /// Max results.
    #[serde(default = "default_limit")]
    limit: u32,

    /// markdown (default) | compact (the same fields as JSON) | json (whole
    /// records, several times larger).
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct StatsParams {
    /// Namespace filter.
    #[serde(default)]
    namespace: Option<String>,

    /// Format: markdown|json.
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ActivityParams {
    /// Namespace filter.
    #[serde(default)]
    namespace: Option<String>,

    /// Max entries.
    #[serde(default = "default_activity_limit")]
    limit: u32,

    /// Format: markdown|json.
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SuggestLinksParams {
    /// Memory ID.
    memory_id: String,

    /// Minimum cosine similarity 0.0–1.0; lower returns more, looser suggestions.
    #[serde(default = "default_threshold")]
    threshold: f64,

    /// Max suggestions.
    #[serde(default = "default_suggest_limit")]
    limit: u32,

    /// Format: markdown|json.
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ContextParams {
    /// Namespace scope.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,

    /// project-brief, person-brief, decision-history, active-constraints, recent-activity, handoff, custom, long-term (read a cached digest).
    #[serde(default = "default_preset")]
    preset: String,

    /// Keywords for the custom preset; required by handoff (a ticket id or topic).
    #[serde(default)]
    query: Option<String>,

    /// Max memories to include.
    #[serde(default = "default_max_items")]
    max_items: u32,

    /// Character budget for the whole brief.
    #[serde(default)]
    char_budget: Option<u32>,

    /// Include linked memories.
    #[serde(default)]
    include_links: bool,

    /// markdown (default) | compact (the same fields as JSON) | json (whole
    /// records, several times larger).
    #[serde(default = "default_response_format")]
    response_format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct InboxParams {
    /// list | groups | same | supersede | separate | approve | approve_checked | reject | reject_checked | edit | edit_checked.
    action: String,

    /// Proposal revision from list or groups for edit_checked and approve_checked.
    #[serde(default)]
    expected_revision: Option<String>,

    /// Comparison revision from groups, or proposal_revision when no comparison is shown (separate or reject_checked).
    #[serde(default)]
    revision: Option<String>,

    /// Review item ID (same/supersede/separate/approve/reject/edit), or one pending comparison (groups).
    #[serde(default, alias = "id")]
    review_id: Option<String>,

    /// Max pending items (list) or groups (groups).
    #[serde(default = "default_inbox_limit")]
    limit: u32,

    /// Proposals per group (groups), sharing a total budget of 100 per reply.
    #[serde(default = "default_proposal_limit")]
    proposal_limit: u32,

    /// A group's next_cursor: return only the proposals that follow in it.
    #[serde(default)]
    proposal_cursor: Option<String>,

    /// Format: markdown|json (list or groups).
    #[serde(default = "default_response_format")]
    response_format: String,

    /// JSON list: wrap items with confirmation that edited ones are included.
    #[serde(default)]
    include_status_scope: bool,

    /// Edit override: suggested namespace.
    #[serde(default)]
    namespace: Option<String>,

    /// Edit override: suggested kind.
    #[serde(default)]
    kind: Option<String>,

    /// Edit override: suggested title.
    #[serde(default)]
    title: Option<String>,

    /// Edit override: suggested summary.
    #[serde(default)]
    summary: Option<String>,

    /// Edit override: suggested tags.
    #[serde(default)]
    tags: Option<Vec<String>>,

    /// Edit override: suggested importance (1-5).
    #[serde(default)]
    importance: Option<i32>,

    /// Edit override: suggested confidence (0.0-1.0).
    #[serde(default)]
    confidence: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ResumeParams {
    /// The task in a sentence, for the relevant-knowledge section. Omit at
    /// session start.
    #[serde(default)]
    query: Option<String>,

    /// Namespace scope. Auto-detected from cwd if omitted.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Session or topic scope: records what was shown and suppresses repeats.
    #[serde(default)]
    session_id: Option<String>,

    /// Preview automatic hook output. Requires session_id and JSON format.
    #[serde(default)]
    no_record: bool,

    /// Maximum items across all sections.
    #[serde(default = "default_inbox_limit")]
    max_items: u32,

    /// Character budget over the serialised items.
    #[serde(default)]
    char_budget: Option<u32>,

    /// Format: markdown|json.
    #[serde(default = "default_response_format")]
    response_format: String,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,
}

fn resume_brief_md(brief: &clio_core::assembly::ResumeBrief) -> String {
    if brief.sections.is_empty() {
        return format!(
            "# Resume — {}\n\nNothing to resume: no open work or relevant context.",
            brief.namespace
        );
    }
    let mut out = format!("# Resume — {}\n", brief.namespace);
    for section in &brief.sections {
        out.push_str(&format!("\n## {}\n\n", section.heading));
        for item in &section.items {
            let title = item.title.as_deref().unwrap_or("(untitled)");
            out.push_str(&format!(
                "- [{}] **{}** ({}, {})\n",
                item.kind,
                title,
                item.memory_id,
                day(&item.created_at)
            ));
            out.push_str(&format!("  why: {}\n", item.reason));
            out.push_str(&format!("  {}\n", item.content));
        }
    }
    out
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ActionParams {
    /// add | list | eligible | overview | complete | snooze | cancel | attach_external | history.
    action: String,

    /// Attention item or memory ID (complete, snooze, cancel, attach_external,
    /// history).
    #[serde(default, alias = "id")]
    action_id: Option<String>,

    /// Content for a new task memory (add). Alternative to memory_id.
    #[serde(default)]
    content: Option<String>,

    /// Existing memory to attach attention to (add).
    #[serde(default)]
    memory_id: Option<String>,

    /// Namespace: context for add/eligible, filter for list.
    #[serde(default)]
    namespace: Option<String>,

    /// Working dir for namespace detection.
    #[serde(default)]
    cwd: Option<String>,

    /// Who owns the follow-up (add), e.g. user.
    #[serde(default)]
    owner: Option<String>,

    /// Hard due date, ISO-8601 UTC (add).
    #[serde(default)]
    due_at: Option<String>,

    /// Reminder time, ISO-8601 UTC (add).
    #[serde(default)]
    remind_at: Option<String>,

    /// Non-time trigger (add), e.g. project-session.
    #[serde(default)]
    trigger: Option<String>,

    /// What or whom this waits on (add).
    #[serde(default)]
    waiting_on: Option<String>,

    /// What would prove this complete (add).
    #[serde(default)]
    completion_condition: Option<String>,

    /// Session or topic scope for once-per-scope suppression (eligible).
    #[serde(default)]
    scope: Option<String>,

    /// Evidence memory ID recording completion proof (complete).
    #[serde(default)]
    evidence: Option<String>,

    /// Wake time, ISO-8601 UTC (snooze).
    #[serde(default)]
    until: Option<String>,

    /// Why the state changed (complete/cancel).
    #[serde(default)]
    reason: Option<String>,

    /// External system name (attach_external), e.g. things or linear.
    #[serde(default)]
    external_system: Option<String>,

    /// Stable external item ID (attach_external).
    #[serde(default)]
    external_ref: Option<String>,

    /// Status filter (list): open, snoozed, resolved, cancelled.
    #[serde(default)]
    status: Option<String>,

    /// Max items/events to return (list/history).
    #[serde(default = "default_inbox_limit")]
    limit: u32,

    /// Namespace detected by a local remote bridge.
    #[serde(default, rename = "_clio_namespace")]
    #[schemars(skip)]
    clio_namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CacheClearParams {}

// ---------------------------------------------------------------------------
// Serde default helpers
// ---------------------------------------------------------------------------

/// Maximum limit for any query to prevent runaway scans.
const MAX_LIMIT: u32 = 500;

fn default_kind() -> String {
    "note".into()
}

fn default_importance() -> i32 {
    3
}

fn default_metadata() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

fn default_true() -> bool {
    true
}

fn default_limit() -> u32 {
    10
}

fn default_response_format() -> String {
    "markdown".into()
}

/// Writes answer with the whole record unless asked otherwise: programs that
/// call them (the desktop app's remote mode) decode a complete `Memory`.
fn default_write_format() -> String {
    "json".into()
}

fn default_activity_limit() -> u32 {
    20
}

fn default_suggest_limit() -> u32 {
    5
}

fn default_threshold() -> f64 {
    0.7
}

fn default_relationship() -> String {
    "relates_to".into()
}

fn default_preset() -> String {
    "project-brief".into()
}

fn default_max_items() -> u32 {
    20
}

fn default_proposal_limit() -> u32 {
    clio_core::review::DEFAULT_PROPOSAL_LIMIT
}

fn default_inbox_limit() -> u32 {
    20
}

fn resolve_mcp_namespace(
    explicit: Option<&str>,
    local_detected: Option<&str>,
    cwd: Option<&std::path::Path>,
    auto_detect: bool,
) -> String {
    let local_detected = if auto_detect { local_detected } else { None };
    // A bare project name ("clio") means the same namespace in every tool.
    clio_core::context::resolve_namespace(
        explicit.or(local_detected),
        cwd,
        auto_detect,
    )
}

/// The namespace for tools that treat "none given, none detected" as no scope
/// at all (resume, follow-ups) rather than falling back to `global`.
fn optional_mcp_namespace(
    explicit: Option<&str>,
    local_detected: Option<&str>,
    cwd: Option<&std::path::Path>,
    auto_detect: bool,
) -> Option<String> {
    let detected = || {
        local_detected.map(str::to_string).or_else(|| {
            cwd.and_then(clio_core::context::detect_namespace)
                .map(|ctx| ctx.namespace)
        })
    };
    explicit
        .map(str::to_string)
        .or_else(|| auto_detect.then(detected).flatten())
}

fn validate_memory_payload(params: &RememberParams) -> Result<(), String> {
    if params.content.trim().is_empty() {
        return Err("content must not be empty.".into());
    }
    if params.content.len() > 1_048_576 {
        return Err("content must not exceed 1 MiB.".into());
    }
    if params.tags.len() > 50 {
        return Err("at most 50 tags are allowed.".into());
    }
    if serde_json::to_string(&params.metadata).is_ok_and(|value| value.len() > 65_536) {
        return Err("metadata must not exceed 64 KiB when serialised.".into());
    }
    Ok(())
}

fn validate_update_payload(params: &UpdateParams) -> Result<(), String> {
    if params.expected_updated_at.trim().is_empty() {
        return Err("expected_updated_at must not be empty.".into());
    }
    if let Some(content) = params.content.as_deref() {
        if content.trim().is_empty() {
            return Err("content must not be empty.".into());
        }
        if content.len() > 1_048_576 {
            return Err("content must not exceed 1 MiB.".into());
        }
    }
    if params.tags.as_ref().is_some_and(|tags| tags.len() > 50) {
        return Err("at most 50 tags are allowed.".into());
    }
    if params.metadata.as_ref().is_some_and(|metadata| {
        serde_json::to_string(metadata).is_ok_and(|value| value.len() > 65_536)
    }) {
        return Err("metadata must not exceed 64 KiB when serialised.".into());
    }
    Ok(())
}

fn remember_input(params: RememberParams, namespace: String, upsert: bool) -> RememberInput {
    RememberInput {
        namespace,
        kind: params.kind,
        title: params.title,
        summary: params.summary,
        content: params.content,
        tags: params.tags,
        source: params.source,
        source_ref: params.source_ref,
        confidence: params.confidence,
        importance: params.importance,
        metadata: params.metadata,
        valid_from: params.valid_from,
        valid_until: params.valid_until,
        upsert,
    }
}

#[cfg(test)]
mod namespace_tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use clio_core::models::{NamespaceInfo, RememberInput, UpdateInput};
    use rmcp::handler::server::wrapper::Parameters;

    use super::{ClioServer, NamespaceDeleteParams, UpdateParams, resolve_mcp_namespace};

    #[test]
    fn local_detected_namespace_respects_precedence_and_setting() {
        let cases = [
            (
                Some("project:explicit"),
                Some("project:detected"),
                true,
                "project:explicit",
            ),
            (None, Some("project:detected"), true, "project:detected"),
            (None, Some("project:detected"), false, "global"),
        ];

        for (explicit, detected, auto_detect, expected) in cases {
            assert_eq!(
                resolve_mcp_namespace(explicit, detected, None, auto_detect),
                expected
            );
        }
    }

    #[tokio::test]
    async fn workspace_tools_report_counts_and_delete_after_backing_up() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let test_dir = std::env::temp_dir().join(format!(
            "clio-mcp-workspace-delete-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&test_dir).unwrap();
        let db_path = test_dir.join("clio.db");
        let conn = clio_core::db::open(&db_path).unwrap();
        let settings = clio_core::settings::Settings::default();
        for (namespace, content) in [("project:unused", "remove me"), ("project:kept", "keep me")] {
            clio_core::repository::remember(
                &conn,
                &RememberInput {
                    namespace: namespace.into(),
                    kind: "note".into(),
                    title: None,
                    summary: None,
                    content: content.into(),
                    tags: Vec::new(),
                    source: None,
                    source_ref: None,
                    confidence: None,
                    importance: 3,
                    metadata: serde_json::json!({}),
                    valid_from: None,
                    valid_until: None,
                    upsert: false,
                },
                &settings,
            )
            .unwrap();
        }
        let server = ClioServer::new(db_path.clone(), conn, settings, None);
        assert!(server.tool_router.has_route("memory_namespace_details"));
        assert!(server.tool_router.has_route("memory_namespace_delete"));

        let details: Vec<NamespaceInfo> =
            serde_json::from_str(&server.memory_namespace_details().await.unwrap()).unwrap();
        assert_eq!(
            details
                .iter()
                .find(|detail| detail.name == "project:unused")
                .map(|detail| detail.memory_count),
            Some(1)
        );

        let protected = server
            .memory_namespace_delete(Parameters(NamespaceDeleteParams {
                namespace: "global".into(),
            }))
            .await
            .unwrap_err();
        assert_eq!(protected, "the global namespace cannot be deleted.");

        let report: clio_core::cleanup::CleanupReport = serde_json::from_str(
            &server
                .memory_namespace_delete(Parameters(NamespaceDeleteParams {
                    namespace: "project:unused".into(),
                }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(report.memories_purged, 1);
        assert_eq!(report.namespaces_deleted, ["project:unused"]);

        let remaining = server.memory_namespaces().await.unwrap();
        assert!(!remaining.contains("project:unused"));
        assert!(remaining.contains("project:kept"));

        let backup_path = report.backup_path.unwrap();
        let backup = rusqlite::Connection::open(&backup_path).unwrap();
        let backed_up: i64 = backup
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE namespace = 'project:unused'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(backed_up, 1);

        drop(backup);
        drop(server);
        std::fs::remove_file(backup_path).unwrap();
        std::fs::remove_file(db_path).unwrap();
        std::fs::remove_dir(test_dir.join("backups")).unwrap();
        std::fs::remove_dir(test_dir).unwrap();
    }

    #[test]
    fn action_params_default_optional_fields() {
        let params: super::ActionParams = serde_json::from_value(serde_json::json!({
            "action": "eligible"
        }))
        .unwrap();
        assert!(params.action_id.is_none());
        assert!(params.namespace.is_none());
        assert!(params.scope.is_none());

        // `id` is accepted as an alias for action_id.
        let aliased: super::ActionParams = serde_json::from_value(serde_json::json!({
            "action": "complete",
            "id": "0195-some-id"
        }))
        .unwrap();
        assert_eq!(aliased.action_id.as_deref(), Some("0195-some-id"));
    }

    #[test]
    fn session_checkpoint_params_default_optional_context() {
        let params: super::SessionCheckpointParams = serde_json::from_value(serde_json::json!({
            "text": "digest",
            "source": "claude-session",
            "session_id": "session-1",
            "cursor": 40
        }))
        .unwrap();
        assert!(params.namespace.is_none());
        assert!(params.branch.is_none());
        assert!(params.ticket.is_none());
        assert!(params.clio_namespace.is_none());

        // The local remote bridge injects the detected namespace on the wire.
        let bridged: super::SessionCheckpointParams = serde_json::from_value(serde_json::json!({
            "text": "digest",
            "source": "claude-session",
            "session_id": "session-1",
            "cursor": 40,
            "_clio_namespace": "project:clio"
        }))
        .unwrap();
        assert_eq!(bridged.clio_namespace.as_deref(), Some("project:clio"));
    }

    #[test]
    fn update_distinguishes_omitted_nullable_fields_from_clear() {
        let omitted: UpdateParams = serde_json::from_value(serde_json::json!({
            "memory_id": "memory-id",
            "expected_updated_at": "2026-07-28T12:00:00Z"
        }))
        .unwrap();
        let cleared: UpdateParams = serde_json::from_value(serde_json::json!({
            "memory_id": "memory-id",
            "expected_updated_at": "2026-07-28T12:00:00Z",
            "title": null
        }))
        .unwrap();

        assert!(omitted.title.is_none());
        assert!(matches!(cleared.title, Some(None)));

        let wire_patch = serde_json::to_value(UpdateInput {
            title: Some(None),
            ..UpdateInput::default()
        })
        .unwrap();
        assert!(wire_patch.get("title").is_some_and(|value| value.is_null()));
        assert!(wire_patch.get("summary").is_none());

        assert!(
            serde_json::from_value::<UpdateParams>(serde_json::json!({
                "memory_id": "memory-id",
                "title": "unguarded"
            }))
            .is_err()
        );
    }
}

// ---------------------------------------------------------------------------
// Input validation helpers (MCP boundary)
// ---------------------------------------------------------------------------

/// Validate that a memory ID is not empty or whitespace-only.
fn validate_memory_id(id: &str, field_name: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(format!("{field_name} must not be empty."));
    }
    Ok(())
}

/// Validate a response_format value. `json` is always the complete record
/// shape programs decode; `compact` is the small JSON shape where a tool has
/// one, and the same as `json` where it does not.
fn validate_response_format(format: &str) -> Result<(), String> {
    match format {
        "markdown" | "compact" | "json" => Ok(()),
        other => Err(format!(
            "Invalid response_format '{other}'. Must be 'markdown', 'compact' or 'json'."
        )),
    }
}

/// Validate the response_format of a write, before anything is stored.
/// `markdown` is accepted because the instructions tell a model to leave it
/// as the default elsewhere; a write answers it with the short receipt.
fn validate_write_format(format: &str) -> Result<(), String> {
    validate_response_format(format)
}

/// Parse `sort_by`, rejecting an unknown value instead of ignoring it.
fn parse_sort_by(value: Option<&str>) -> Result<Option<SortOrder>, String> {
    value
        .filter(|sort| !sort.trim().is_empty()) // an empty value means "not given"
        .map(|sort| {
            SortOrder::from_str_opt(sort).ok_or_else(|| {
                format!(
                    "Invalid sort_by '{sort}'. Must be one of: updated_desc, updated_asc, \
                     importance_desc, importance_asc, created_desc, created_asc."
                )
            })
        })
        .transpose()
}

/// Reject an importance bound that can match nothing (a minimum above 5, a
/// maximum below 1). A minimum of 0 or a maximum of 10 matches everything.
fn validate_importance_filter(value: Option<i32>, field_name: &str) -> Result<(), String> {
    let impossible = match field_name {
        "importance_min" => value.is_some_and(|v| v > 5),
        _ => value.is_some_and(|v| v < 1),
    };
    if impossible {
        return Err(format!("{field_name} must be between 1 and 5."));
    }
    Ok(())
}

/// Cap a limit value to prevent runaway queries.
fn cap_limit(limit: u32) -> u32 {
    limit.min(MAX_LIMIT)
}

/// Validate threshold is within 0.0–1.0 range.
fn validate_threshold(value: f64, field_name: &str) -> Result<(), String> {
    if !(0.0..=1.0).contains(&value) {
        return Err(format!("{field_name} must be between 0.0 and 1.0."));
    }
    Ok(())
}

/// Validate importance is within 1–5 range.
fn validate_importance(value: i32) -> Result<(), String> {
    if !(1..=5).contains(&value) {
        return Err("importance must be between 1 and 5.".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cached settings (reloaded when stale)
// ---------------------------------------------------------------------------

struct CachedSettings {
    settings: clio_core::settings::Settings,
    loaded_at: std::time::Instant,
}

// ---------------------------------------------------------------------------
// Server struct
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ClioServer {
    db_path: Arc<PathBuf>,
    conn: Arc<Mutex<rusqlite::Connection>>,
    cache: Arc<clio_core::cache::ClioCache>,
    settings_cache: Arc<Mutex<CachedSettings>>,
    embedding_backend: Arc<Option<Box<dyn clio_core::embeddings::EmbeddingBackend>>>,
    tool_router: ToolRouter<Self>,
}

impl ClioServer {
    /// Load settings, returning cached value if fresh (< 30s).
    fn settings(&self) -> Result<clio_core::settings::Settings, String> {
        let mut cache = self
            .settings_cache
            .lock()
            .map_err(|e| format!("settings cache lock error: {e}"))?;
        if cache.loaded_at.elapsed().as_secs() < 30 {
            return Ok(cache.settings.clone());
        }
        match clio_core::settings::load(&self.db_path) {
            Ok(mut s) => {
                if s.embeddings != cache.settings.embeddings {
                    tracing::warn!(
                        "embedding settings changed; restart this MCP process to load the new backend"
                    );
                    s.embeddings = cache.settings.embeddings.clone();
                }
                cache.settings = s.clone();
                cache.loaded_at = std::time::Instant::now();
                Ok(s)
            }
            Err(e) => {
                tracing::warn!("failed to reload settings, using cached: {e}");
                Ok(cache.settings.clone())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tool profile
// ---------------------------------------------------------------------------

/// Environment variable choosing which tools the server offers.
const TOOLS_ENV: &str = "CLIO_MCP_TOOLS";

/// The everyday tools: find, read, store, brief and follow up. Offered alone
/// when `CLIO_MCP_TOOLS=core`, for clients that load every tool definition
/// into context.
const CORE_TOOLS: [&str; 13] = [
    "memory_recall",
    "memory_search",
    "memory_get",
    "memory_remember",
    "memory_update",
    "memory_resume",
    "memory_continuity",
    "memory_context",
    "memory_action",
    "memory_feedback",
    "memory_rate_suggestions",
    "memory_archive",
    // The undo for `memory_archive`: a profile that can hide must be able to restore.
    "memory_unarchive",
];

/// Whether `CLIO_MCP_TOOLS` asks for the core tools only. Unset, empty and
/// `full` all mean every tool; anything else is a startup error rather than a
/// silent fallback.
fn core_tools_requested(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("") | Some("full") => Ok(false),
        Some("core") => Ok(true),
        Some(other) => Err(format!(
            "Invalid {TOOLS_ENV} '{other}'. Must be 'core' or 'full'."
        )),
    }
}

impl ClioServer {
    /// Drop every tool outside [`CORE_TOOLS`]: they are no longer listed and
    /// calling one is an unknown-tool error.
    fn core_tools_only(mut self) -> Self {
        for tool in self.tool_router.list_all() {
            if !CORE_TOOLS.contains(&tool.name.as_ref()) {
                self.tool_router.remove_route(&tool.name);
            }
        }
        self
    }

    /// Server instructions: how to scope a call and which tool to pick. Only
    /// tools this process offers are described.
    fn instructions(&self) -> String {
        const TOOL_NOTES: [(&str, &str); 16] = [
            (
                "memory_resume",
                "start here when beginning or resuming work: open follow-ups, blockers, \
                 constraints, recent decisions and, with `query`, knowledge relevant to the \
                 task, each with why it is shown. Not counted as use for ranking; pass \
                 `session_id` and it records what it showed, so repeats are suppressed.",
            ),
            (
                "memory_continuity",
                "review project changes, open work, evidence and the next step. Use \
                 clio continuity --here in the checkout to add local Git and project log entries.",
            ),
            (
                "memory_review_commitment",
                "record an explicit user decision from a current memory_continuity review.",
            ),
            (
                "memory_recall",
                "find by exact words (a name, identifier, ticket id, short phrase). A \
                 sentence that matches nothing is retried on any key word. Omit `query` to \
                 list recent memories.",
            ),
            (
                "memory_search",
                "find by meaning (a question or description in your own words), with key-word \
                 matches merged in. Without an embedding backend it returns key-word matches only.",
            ),
            (
                "memory_get",
                "read one whole memory by id; list replies carry only an excerpt.",
            ),
            (
                "memory_context",
                "one themed brief. Presets: project-brief, person-brief, decision-history, \
                 active-constraints, recent-activity, handoff, custom. handoff requires \
                 `query` (a ticket id or topic) and returns a pickup brief.",
            ),
            (
                "memory_remember",
                "store one memory you have worded yourself. To update in place pass \
                 `upsert: true` with BOTH `source` and `source_ref`; otherwise a new record \
                 is inserted.",
            ),
            (
                "memory_update",
                "edit a memory by id; needs the `updated_at` you last saw.",
            ),
            (
                "memory_capture",
                "LLM-classified store; low-confidence items queue to the inbox for review \
                 instead of storing immediately.",
            ),
            (
                "memory_inbox",
                "review queued captures (list/approve/reject/edit via `action`).",
            ),
            (
                "memory_session_checkpoint",
                "distil a session delta exactly once, keyed by source + session_id + \
                 cursor. Requires a configured capture model.",
            ),
            (
                "memory_action",
                "follow-ups (open loops). When the user states an explicit decision or \
                 commitment, store it IMMEDIATELY with memory_remember or \
                 memory_action(add) — do not wait for end-of-session distillation, which is \
                 only the safety net. Complete with evidence when done. action:eligible \
                 reports what needs attention now and why.",
            ),
            (
                "memory_rate_suggestions",
                "rate numbered Clio suggestions using the supplied receipt. Omit uncertain items.",
            ),
            (
                "memory_feedback",
                "report useful, wrong or stale memories, or a missed memory found later in the session.",
            ),
            (
                "memory_archive",
                "hide a wrong or outdated memory (soft delete; archived records are \
                 excluded from recall by default).",
            ),
        ];

        let mut text = String::from(
            "Clio: local shared-memory store for AI tools (SQLite-backed).\n\n\
             NAMESPACE: memories are scoped per project. Resolution order is \
             explicit `namespace` -> auto-detect from `cwd` -> `global`. Always pass \
             `cwd` so recall and storage land in the right project.\n\n\
             CHOOSING A TOOL:\n",
        );
        for (tool, note) in TOOL_NOTES {
            if self.tool_router.has_route(tool) {
                text.push_str(&format!("- {tool}: {note}\n"));
            }
        }
        text.push_str(
            "\nTICKET CONVENTION: when working a tracked issue, tag stored memories \
             `ticket:<issue-id>` (lowercase). Tags are FTS-indexed, so a later handoff \
             brief for that id finds them.\n\n\
             REPLY FORMAT (`response_format`): leave it as markdown, the default, for \
             reading: cards of id, namespace, kind, date, title and excerpt. Use \
             `compact` for structured processing: the same fields as one-line JSON, \
             about the same size. Use `json` only when a program needs whole records; \
             it is several times larger. To read one whole memory use memory_get. \
             Writes echo the whole record unless you pass `compact`, which returns a \
             short receipt.",
        );
        text
    }
}

// ---------------------------------------------------------------------------
// Error formatting
// ---------------------------------------------------------------------------

/// Truncate a string to at most `max` characters, safe for multi-byte UTF-8.
fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Convert a `ClioError` into an actionable, user-facing error message.
fn format_clio_error(err: &ClioError) -> String {
    match err {
        ClioError::Validation(msg) => format!("Validation error: {msg}"),
        ClioError::NotFound(id) => format!("Memory not found: {id}"),
        ClioError::Conflict(msg) => format!("Conflict: {msg}"),
        ClioError::Storage(msg) => format!("Storage error: {msg}"),
        ClioError::Config(msg) => format!("Configuration error: {msg}"),
        ClioError::Migration(msg) => format!("Migration error: {msg}"),
        ClioError::Export(msg) => format!("Export error: {msg}"),
        ClioError::Import(msg) => format!("Import error: {msg}"),
    }
}

/// Generate a record embedding without holding the shared SQLite mutex, then
/// persist it only if the record has not changed while provider work ran.
fn embed_memory_if_current(
    conn: &Arc<Mutex<rusqlite::Connection>>,
    backend: &dyn clio_core::embeddings::EmbeddingBackend,
    memory: &Memory,
) -> Result<(), String> {
    let passage = clio_core::embeddings::build_passage(memory);
    let embedding = backend
        .embed_one(&passage)
        .map_err(|e| format_clio_error(&e))?;

    let mut conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
    // One immediate transaction around the check and the write. The mutex
    // above only serialises THIS process; a CLI or daemon pass in another
    // process could update the memory between a bare check and a bare write,
    // and the stale vector would be stored as if it described the new text.
    // BEGIN IMMEDIATE takes the write lock up front, so nothing can slip in
    // between the freshness check and the store.
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("could not open embedding transaction: {e}"))?;
    let current = clio_core::repository::get_many_pub(&tx, std::slice::from_ref(&memory.id))
        .map_err(|e| format_clio_error(&e))?
        .into_iter()
        .next();
    if current.as_ref().map(|m| &m.updated_at) != Some(&memory.updated_at) {
        tracing::debug!(
            memory_id = %memory.id,
            "memory changed before auto-embedding completed; skipping stale vector"
        );
        return Ok(());
    }

    clio_core::embeddings::store_embedding(
        &tx,
        &memory.id,
        backend.model_name(),
        backend.dimensions(),
        &embedding,
    )
    .map_err(|e| format_clio_error(&e))?;
    tx.commit()
        .map_err(|e| format!("could not commit embedding transaction: {e}"))
}

// ---------------------------------------------------------------------------
// Markdown rendering
// ---------------------------------------------------------------------------

/// The bounded preview of a memory shown in list replies: its summary when it
/// has one, otherwise the start of its content.
fn excerpt(m: &Memory) -> String {
    let preview = m.summary.as_deref().unwrap_or(&m.content);
    let cut = truncate_chars(preview, 200);
    if cut.len() < preview.len() {
        format!("{cut}...")
    } else {
        cut.to_string()
    }
}

/// The date part (YYYY-MM-DD) of a stored timestamp.
fn day(timestamp: &str) -> &str {
    timestamp.get(..10).unwrap_or(timestamp)
}

/// One memory in a compact JSON list: the fields of the Markdown card, enough
/// to choose a memory. `memory_get` or `json` returns the whole record.
#[derive(Serialize)]
struct CompactItem<'a> {
    id: &'a str,
    namespace: &'a str,
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<&'a str>,
    /// Creation date (YYYY-MM-DD).
    created: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
}

impl<'a> CompactItem<'a> {
    fn new(m: &'a Memory, rank: Option<f64>) -> Self {
        Self {
            id: &m.id,
            namespace: &m.namespace,
            kind: &m.kind,
            title: m.title.as_deref(),
            excerpt: excerpt(m),
            warning: m.knowledge_state.warning(),
            superseded_by: m.superseded_by.as_deref(),
            created: day(&m.created_at),
            // Keyword rank is BM25 (negative, lower is better); semantic rank is
            // positive, higher is better. The magnitude reads the same way for
            // both: a higher score is a better match.
            score: rank.map(|r| (r.abs() * 1000.0).round() / 1000.0),
        }
    }
}

/// Compact JSON envelope for recall and search.
#[derive(Serialize)]
struct CompactList<'a> {
    total: u32,
    count: u32,
    offset: u32,
    limit: u32,
    archived_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    items: Vec<CompactItem<'a>>,
}

/// Compact JSON for a context brief: each section's memories as compact items.
fn compact_brief_json(brief: &clio_core::assembly::ContextBrief) -> serde_json::Value {
    let sections: Vec<serde_json::Value> = brief
        .sections
        .iter()
        .map(|section| {
            let items: Vec<CompactItem> = section
                .items
                .iter()
                .map(|m| CompactItem::new(m, None))
                .collect();
            serde_json::json!({ "heading": section.heading, "items": items })
        })
        .collect();
    serde_json::json!({
        "namespace": brief.namespace,
        "preset": brief.preset,
        "total_memories_used": brief.total_memories_used,
        "generated_at": brief.generated_at,
        "sections": sections,
    })
}

/// Render a single memory as a Markdown summary card (used in list views).
fn memory_card_md(item: &RecallItem) -> String {
    let m = &item.memory;
    let heading = m.title.as_deref().unwrap_or(&m.id);

    // Compact one-line metadata: `id` · namespace/kind · created date · tags.
    // The date is there so an old status note is not read as a standing fact.
    // Rank and full timestamps stay out to save tokens — they remain in the
    // `json` payload for callers that need them.
    let mut meta = format!(
        "`{}` · {}/{} · {}",
        m.id,
        m.namespace,
        m.kind,
        day(&m.created_at)
    );
    if let Some(warning) = m.knowledge_state.warning() {
        meta.push_str(&format!(" · **{warning}**"));
    }
    if !m.tags.is_empty() {
        meta.push_str(&format!(" · {}", m.tags.join(", ")));
    }

    format!(
        "### {heading}\n{meta}\n> {}\n",
        excerpt(m).replace('\n', "\n> ")
    )
}

/// Render a recall result as Markdown.
fn recall_result_md(result: &RecallResult) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "**{} of {} memories** (offset {}, limit {})\n\n",
        result.count, result.total, result.offset, result.limit
    ));

    for item in &result.items {
        md.push_str(&memory_card_md(item));
        md.push('\n');
    }

    md
}

/// Render a single memory as a detailed Markdown page.
fn memory_detail_md(m: &Memory) -> String {
    let heading = m.title.as_deref().unwrap_or(&m.id);
    let tags_str = if m.tags.is_empty() {
        "none".to_string()
    } else {
        m.tags.join(", ")
    };
    let confidence_str = m
        .confidence
        .map(|c| format!("{c:.2}"))
        .unwrap_or_else(|| "n/a".into());
    let source_str = m.source.as_deref().unwrap_or("n/a");

    let mut md = format!("# {heading}\n\n");
    if let Some(warning) = m.knowledge_state.warning() {
        md.push_str(&format!("**{warning}**\n\n"));
    }
    if let Some(id) = &m.superseded_by {
        md.push_str(&format!("Replacement `{id}`\n\n"));
    }
    md.push_str("| Field | Value |\n");
    md.push_str("|---|---|\n");
    md.push_str(&format!("| ID | {} |\n", m.id));
    md.push_str(&format!("| Namespace | {} |\n", m.namespace));
    md.push_str(&format!("| Kind | {} |\n", m.kind));
    md.push_str(&format!("| Tags | {tags_str} |\n"));
    md.push_str(&format!("| Importance | {} |\n", m.importance));
    md.push_str(&format!("| Confidence | {confidence_str} |\n"));
    md.push_str(&format!("| Source | {source_str} |\n"));
    md.push_str(&format!("| Created | {} |\n", m.created_at));
    md.push_str(&format!("| Updated | {} |\n", m.updated_at));

    if let Some(ref archived) = m.archived_at {
        md.push_str(&format!("| Archived | {archived} |\n"));
    }
    if let Some(ref vf) = m.valid_from {
        md.push_str(&format!("| Valid from | {vf} |\n"));
    }
    if let Some(ref vu) = m.valid_until {
        md.push_str(&format!("| Valid until | {vu} |\n"));
    }

    md.push_str("\n## Content\n\n");
    md.push_str(&m.content);
    md.push_str("\n\n## Metadata\n\n```json\n");
    md.push_str(&serde_json::to_string_pretty(&m.metadata).unwrap_or_default());
    md.push_str("\n```\n");

    md
}

/// What a keyword recall should say before its results: that the search was
/// widened to any word, or where to look next when nothing matched at all.
/// `None` for an ordinary result.
type SharedBackend = Arc<Option<Box<dyn clio_core::embeddings::EmbeddingBackend>>>;

/// The query vector for fused retrieval from the server's loaded backend.
/// `None` (keywords alone) when fusion is off or the backend is absent, fails
/// or overruns the budget.
fn fused_query_embedding(
    scoring: &clio_core::settings::ScoringConfig,
    query: Option<&str>,
    backend: SharedBackend,
) -> Option<clio_core::fusion::QueryEmbedding> {
    clio_core::fusion::query_embedding(scoring, query, move |q| {
        let be = backend.as_ref().as_ref().ok_or_else(|| {
            clio_core::error::ClioError::Config("embedding backend not available".into())
        })?;
        Ok((be.embed_one(q)?, be.model_name().to_string()))
    })
}

/// `memory_search` with `scoring.fusion` on: keyword and semantic results
/// merged in core. Without a usable backend the keyword results stand alone.
fn search_fused(
    conn: &Mutex<rusqlite::Connection>,
    settings: &clio_core::settings::Settings,
    backend: SharedBackend,
    params: SearchParams,
    limit: u32,
) -> Result<String, String> {
    let embedding = fused_query_embedding(&settings.scoring, Some(&params.query), backend);
    let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
    let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
    let detected_ns = resolve_mcp_namespace(
        params.namespace.as_deref(),
        params.clio_namespace.as_deref(),
        cwd_path,
        settings.context.auto_detect,
    );
    let explicit = !params.global && params.namespace.is_some();
    let base = clio_core::fusion::FusedQuery {
        query: params.query,
        namespace: explicit.then(|| detected_ns.clone()),
        include_archived: params.include_archived,
        exclude_expired: !params.include_expired,
        limit,
        scoring: Some(settings.scoring.clone()),
        ..Default::default()
    };
    let scope = (!params.global && !explicit).then_some(detected_ns.as_str());
    let (items, searched_meaning) =
        clio_core::fusion::search(&conn, &base, scope, embedding.as_ref())
            .map_err(|e| format_clio_error(&e))?;

    let len = items.len() as u32;
    let result = RecallResult {
        archived_only: false,
        items,
        total: len,
        limit,
        offset: 0,
        count: len,
    };
    let note = if len == 0 {
        let mut note = String::from(if searched_meaning {
            "No memories match that query by meaning or by key words. Try memory_recall \
             with one or two exact keywords"
        } else {
            "Semantic search was unavailable and no memories match those key words. Try \
             memory_recall with one or two exact keywords"
        });
        if !params.global {
            note.push_str(", or `global: true` to search every project");
        }
        note.push('.');
        Some(note)
    } else {
        (!searched_meaning).then(|| {
            "Semantic search was unavailable, so these are keyword matches only.".to_string()
        })
    };
    Ok(format_recall_response(
        &result,
        &params.response_format,
        note,
    ))
}

fn recall_note(
    result: &RecallResult,
    searched: bool,
    widened: bool,
    global: bool,
) -> Option<String> {
    if result.total > 0 {
        return widened.then(|| {
            "No memory contains every word of the query, so this is a wider search \
             for any of its key words (best match first)."
                .to_string()
        });
    }
    if !searched {
        return None;
    }
    let mut note = String::from("No memories match that query");
    if widened {
        note.push_str(", even searching for any of its key words");
    }
    note.push_str(
        ". Try memory_search (finds by meaning, not exact words) or fewer, different keywords",
    );
    if !global {
        note.push_str(", or `global: true` to search every project");
    }
    note.push('.');
    Some(note)
}

/// Format a list reply. `json` is the complete core envelope, unchanged, that
/// programs decode into `RecallResult`; `compact` is the small JSON shape. A
/// `note` leads the Markdown reply and is the `note` field of the compact one.
fn format_recall_response(result: &RecallResult, format: &str, note: Option<String>) -> String {
    let json = match format {
        "json" => serde_json::to_string(result),
        "compact" => serde_json::to_string(&CompactList {
            total: result.total,
            count: result.count,
            offset: result.offset,
            limit: result.limit,
            archived_only: result.archived_only,
            note,
            items: result
                .items
                .iter()
                .map(|item| CompactItem::new(&item.memory, item.rank))
                .collect(),
        }),
        _ => {
            return match note {
                Some(note) if result.total == 0 => note,
                Some(note) => format!("{note}\n\n{}", recall_result_md(result)),
                None => recall_result_md(result),
            };
        }
    };
    json.unwrap_or_else(|e| format!("Serialisation error: {e}"))
}

/// The reply to a write: the whole stored record (`json`), or with `compact`
/// a receipt — enough to refer to the memory again, plus the `updated_at`
/// that `memory_update` requires — because the caller already holds the
/// content it sent.
fn write_reply(memory: &Memory, format: &str) -> Result<String, String> {
    if format != "json" {
        serde_json::to_string(&serde_json::json!({
            "id": memory.id,
            "namespace": memory.namespace,
            "title": memory.title,
            "updated_at": memory.updated_at,
        }))
    } else {
        serde_json::to_string(memory)
    }
    .map_err(|e| format!("Serialisation error: {e}"))
}

/// Format a single memory as either Markdown or JSON.
fn format_memory_response(memory: &Memory, format: &str) -> String {
    if format != "markdown" {
        serde_json::to_string(memory).unwrap_or_else(|e| format!("Serialisation error: {e}"))
    } else {
        memory_detail_md(memory)
    }
}

/// Format memory stats as Markdown.
fn format_stats_md(stats: &clio_core::models::MemoryStats) -> String {
    let mut md = String::from(
        "# Memory Statistics

",
    );
    md.push_str("| Metric | Value |\n");
    md.push_str("|---|---|\n");
    md.push_str(&format!(
        "| Total memories | {} |
",
        stats.total_memories
    ));
    md.push_str(&format!(
        "| Active | {} |
",
        stats.active_memories
    ));
    md.push_str(&format!(
        "| Archived | {} |
",
        stats.archived_memories
    ));
    md.push_str(&format!(
        "| Total embeddings | {} |
",
        stats.total_embeddings
    ));
    md.push_str(&format!(
        "| Embedding coverage | {:.1}% |
",
        stats.embedding_coverage
    ));
    md.push_str(&format!(
        "| Total links | {} |
",
        stats.total_links
    ));
    md.push_str(&format!(
        "| Link density | {:.2} links/memory |
",
        stats.link_density
    ));

    if !stats.by_namespace.is_empty() {
        md.push_str(
            "
## By Namespace

",
        );
        md.push_str(
            "| Namespace | Count |
|---|---|
",
        );
        for (ns, count) in &stats.by_namespace {
            md.push_str(&format!(
                "| {ns} | {count} |
"
            ));
        }
    }

    if !stats.by_kind.is_empty() {
        md.push_str(
            "
## By Kind

",
        );
        md.push_str(
            "| Kind | Count |
|---|---|
",
        );
        for (kind, count) in &stats.by_kind {
            md.push_str(&format!(
                "| {kind} | {count} |
"
            ));
        }
    }

    if !stats.top_tags.is_empty() {
        md.push_str(
            "
## Top Tags

",
        );
        md.push_str(
            "| Tag | Count |
|---|---|
",
        );
        for (tag, count) in &stats.top_tags {
            md.push_str(&format!(
                "| {tag} | {count} |
"
            ));
        }
    }

    md
}

/// Format activity entries as Markdown.
fn format_activity_md(entries: &[clio_core::models::RecentEntry]) -> String {
    if entries.is_empty() {
        return "No recent activity.".to_string();
    }

    let mut md = String::from(
        "# Recent Activity

",
    );
    md.push_str(
        "| Action | ID | Namespace | Kind | Title | Timestamp |
",
    );
    md.push_str(
        "|---|---|---|---|---|---|
",
    );

    for entry in entries {
        let title = entry.title.as_deref().unwrap_or("(untitled)");
        let id_short = &entry.memory_id[..std::cmp::min(entry.memory_id.len(), 8)];
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |
",
            entry.action, id_short, entry.namespace, entry.kind, title, entry.timestamp
        ));
    }

    md
}

/// Format link suggestions as Markdown.
fn format_suggestions_md(suggestions: &[(Memory, f64)]) -> String {
    if suggestions.is_empty() {
        return "No link suggestions found above the threshold.".to_string();
    }

    let mut md = String::from(
        "# Suggested Links

",
    );
    md.push_str(
        "| ID | Namespace | Kind | Title | Similarity |
",
    );
    md.push_str(
        "|---|---|---|---|---|
",
    );

    for (mem, similarity) in suggestions {
        let title = mem.title.as_deref().unwrap_or("(untitled)");
        let id_short = &mem.id[..std::cmp::min(mem.id.len(), 8)];
        md.push_str(&format!(
            "| {} | {} | {} | {} | {:.4} |
",
            id_short, mem.namespace, mem.kind, title, similarity
        ));
    }

    md
}

/// Format a context brief as Markdown.
fn format_brief_md(brief: &clio_core::assembly::ContextBrief) -> String {
    let mut md = format!("# Context Brief: {}\n\n", brief.preset);
    md.push_str(&format!(
        "**Namespace:** {} | **Generated:** {} | **Memories:** {}\n\n",
        brief.namespace, brief.generated_at, brief.total_memories_used
    ));

    for section in &brief.sections {
        md.push_str(&format!("## {}\n\n", section.heading));

        if section.items.is_empty() {
            md.push_str("_No memories._\n\n");
            continue;
        }

        for mem in &section.items {
            let title = mem.title.as_deref().unwrap_or("(untitled)");
            let preview = mem.summary.as_deref().unwrap_or(&mem.content);
            let truncated = if preview.len() > 200 {
                format!("{}...", truncate_chars(preview, 200))
            } else {
                preview.to_string()
            };
            md.push_str(&format!("### {title}\n"));
            if let Some(warning) = mem.knowledge_state.warning() {
                md.push_str(&format!("**{warning}**\n"));
            }
            md.push_str(&format!("- **ID:** {}\n", mem.id));
            md.push_str(&format!("- **Kind:** {}\n", mem.kind));
            md.push_str(&format!("- **Updated:** {}\n\n", mem.updated_at));
            md.push_str(&format!("> {}\n\n", truncated.replace('\n', "\n> ")));
        }
    }

    md
}

// Keep user-supplied headings on one line, outside decision metadata.
fn review_label(value: &str) -> String {
    let mut label = String::new();
    for ch in value.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if r"\`*_[]<>#!|~&".contains(ch) {
            label.push('\\');
        }
        if !ch.is_control() {
            label.push(ch);
        }
    }
    label
}

/// Render a review item as Markdown.
fn review_item_md(item: &clio_core::review::ReviewItem) -> String {
    let heading = review_label(item.suggested_title.as_deref().unwrap_or(&item.id));
    let tags_str = if item.suggested_tags.is_empty() {
        "none".to_string()
    } else {
        item.suggested_tags.join(", ")
    };
    let confidence_str = item
        .suggested_confidence
        .map(|c| format!("{c:.2}"))
        .unwrap_or_else(|| "n/a".into());

    let mut md = format!("### [review] {heading}\n");
    md.push_str(&format!("- **ID:** {}\n", item.id));
    md.push_str(&format!(
        "- **Proposal revision** `{}`\n",
        item.proposal_revision
    ));
    md.push_str(&format!("- **Status:** {}\n", item.status));
    md.push_str(&format!("- **Namespace:** {}\n", item.suggested_namespace));
    md.push_str(&format!("- **Kind:** {}\n", item.suggested_kind));
    md.push_str(&format!("- **Tags:** {tags_str}\n"));
    md.push_str(&format!(
        "- **Importance:** {}\n",
        item.suggested_importance
    ));
    md.push_str(&format!("- **Confidence:** {confidence_str}\n"));
    md.push_str(&format!("- **Created:** {}\n", item.created_at));
    md.push('\n');

    let preview = item.suggested_summary.as_deref().unwrap_or(&item.content);
    let truncated = if preview.len() > 200 {
        format!("{}...", truncate_chars(preview, 200))
    } else {
        preview.to_string()
    };
    literal_review_text(&mut md, &truncated);

    md
}

// A block quote still interprets HTML and Markdown. The fence must also
// survive any literal code blocks in the captured text.
fn literal_review_text(md: &mut String, value: &str) {
    let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    let body = value.replace("\r\n", "\n").replace('\r', "\n");
    md.push_str(&format!("\n{fence}\n{body}\n{fence}\n"));
}

fn comparison_md(md: &mut String, label: &str, content: &str, summary: Option<&str>) {
    if let Some(summary) = summary.filter(|text| *text != content) {
        md.push_str(&format!("\n**{label} summary**\n"));
        literal_review_text(md, summary);
        md.push_str(&format!("\n**{label} content**\n"));
    }
    literal_review_text(md, content);
}

/// Render a list of review items as Markdown.
fn review_list_md(items: &[clio_core::review::ReviewItem]) -> String {
    if items.is_empty() {
        return "No pending review items.".to_string();
    }

    let mut md = format!("**{} pending item(s)**\n\n", items.len());
    for item in items {
        md.push_str(&review_item_md(item));
        md.push('\n');
    }
    md
}

// ---------------------------------------------------------------------------
// Tool implementations
// ---------------------------------------------------------------------------

#[tool_router]
impl ClioServer {
    fn new(
        db_path: PathBuf,
        conn: rusqlite::Connection,
        settings: clio_core::settings::Settings,
        backend: Option<Box<dyn clio_core::embeddings::EmbeddingBackend>>,
    ) -> Self {
        Self {
            db_path: Arc::new(db_path),
            conn: Arc::new(Mutex::new(conn)),
            cache: Arc::new(clio_core::cache::ClioCache::with_defaults()),
            settings_cache: Arc::new(Mutex::new(CachedSettings {
                settings,
                loaded_at: std::time::Instant::now(),
            })),
            embedding_backend: Arc::new(backend),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Store an explicit work observation and return its durable receipt. Identical retries replay the receipt; conflicting retries fail. Reports are observations, never acceptance authority. No identity is inferred from cwd."
    )]
    async fn work_report(
        &self,
        Parameters(params): Parameters<WorkReportParams>,
    ) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let receipt = work_reports::report(&conn, &params.report, work_now()?)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&receipt).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Read current work observations, optionally filtered by an exact explicit project identity. Freshness defaults to 300 seconds. Reports are observations, never acceptance authority."
    )]
    async fn work_overview(
        &self,
        Parameters(params): Parameters<WorkOverviewParams>,
    ) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let overview = work_reports::overview_for_project(
                &conn,
                work_now()?,
                params
                    .stale_after_secs
                    .unwrap_or(work_reports::DEFAULT_STALE_AFTER_SECS),
                params.project.as_deref(),
            )
            .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&overview).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Read immutable work receipts for an explicit source and run_id, ordered by sequence, including superseded runs. Reports are observations, never acceptance authority."
    )]
    async fn work_history(
        &self,
        Parameters(params): Parameters<WorkHistoryParams>,
    ) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let history = work_reports::history(&conn, &params.source, &params.run_id)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&history).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Store a memory record.
    #[tool(
        description = "Store one memory you have worded yourself. Pass `response_format: compact` for a short receipt instead of the whole record echoed back. To replace a record in place pass `upsert: true` with BOTH `source` and `source_ref`; without upsert a repeated pair is rejected as a duplicate. To edit a memory by ID, use memory_update."
    )]
    async fn memory_remember(
        &self,
        Parameters(params): Parameters<RememberParams>,
    ) -> Result<String, String> {
        // MCP boundary validation (defence-in-depth on top of core validation).
        validate_memory_payload(&params)?;
        validate_write_format(&params.response_format)?;
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let namespace = resolve_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );
            let upsert = params.upsert;
            let format = params.response_format.clone();
            let input = remember_input(params, namespace, upsert);
            let memory = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                cache
                    .remember(&conn, &input, &settings)
                    .map_err(|e| format_clio_error(&e))?
            };

            // Auto-embed if enabled.
            if settings.auto_embed {
                if let Some(ref be) = *backend {
                    if let Err(e) = embed_memory_if_current(&conn, be.as_ref(), &memory) {
                        tracing::warn!("auto-embed failed: {e}");
                    }
                }
            }

            write_reply(&memory, &format)
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Patch a memory in place by ID.
    #[tool(
        description = "Change fields of an existing memory by ID; only the fields you supply change. Requires `expected_updated_at` (the `updated_at` you last saw) and rejects a stale write. Pass `response_format: compact` for a short receipt."
    )]
    async fn memory_update(
        &self,
        Parameters(params): Parameters<UpdateParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        validate_update_payload(&params)?;
        validate_write_format(&params.response_format)?;
        let memory_id = params.memory_id;
        let format = params.response_format;
        let input = UpdateInput {
            namespace: params.namespace,
            kind: params.kind,
            title: params.title,
            summary: params.summary,
            content: params.content,
            tags: params.tags,
            source: params.source,
            source_ref: params.source_ref,
            confidence: params.confidence,
            importance: params.importance,
            metadata: params.metadata,
            valid_from: params.valid_from,
            valid_until: params.valid_until,
            expected_updated_at: Some(params.expected_updated_at),
        };
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            let memory = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                cache
                    .update(&conn, &memory_id, &input, &settings)
                    .map_err(|e| format_clio_error(&e))?
            };

            if settings.auto_embed {
                if let Some(ref be) = *backend {
                    if let Err(e) = embed_memory_if_current(&conn, be.as_ref(), &memory) {
                        tracing::warn!("auto-embed failed: {e}");
                    }
                }
            }

            write_reply(&memory, &format)
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Full-text search and filter memories.
    #[tool(
        description = "Find memories by exact words: names, identifiers, ticket ids, short phrases. Every word of `query` must match; if nothing does, a multi-word query is retried on any key word and the reply says so. Omit `query` to list recent memories. To search by meaning, use memory_search."
    )]
    async fn memory_recall(
        &self,
        Parameters(params): Parameters<RecallParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let sort_by = parse_sort_by(params.sort_by.as_deref())?;
        validate_importance_filter(params.importance_min, "importance_min")?;
        validate_importance_filter(params.importance_max, "importance_max")?;
        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let settings = self.settings()?;
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let detected_ns = resolve_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );

            let scoring = Some(settings.scoring.clone());
            let query = RecallQuery {
                tier: params.tier.as_deref().map(str::parse).transpose().map_err(|e| format_clio_error(&e))?,
                query: params.query,
                namespace: None,
                kind: params.kind,
                tags: params.tags,
                match_all_tags: params.match_all_tags,
                include_archived: params.include_archived,
                archived_only: params.archived_only,
                include_links: false,
                exclude_expired: !params.include_expired,
                importance_min: params.importance_min,
                importance_max: params.importance_max,
                sort_by,
                limit,
                offset: params.offset,
                scoring,
                skip_access_tracking: false,
                match_any_term: false,
            };

            let searched = query.query.is_some();
            let mut query = query;
            if !params.global && params.namespace.is_some() {
                query.namespace = Some(detected_ns.clone());
            }
            let scope = (!params.global && params.namespace.is_none()).then_some(detected_ns.as_str());
            let (result, widened) = clio_core::repository::recall_ordinary(&conn, &query, scope)
                .map_err(|e| format_clio_error(&e))?;

            Ok(format_recall_response(
                &result,
                &params.response_format,
                recall_note(&result, searched, widened, params.global),
            ))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Get a memory by ID.
    #[tool(description = "Read one whole memory by ID. List replies carry only an excerpt.")]
    async fn memory_get(
        &self,
        Parameters(params): Parameters<GetParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        validate_response_format(&params.response_format)?;
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let memory = cache
                .get(&conn, &params.memory_id)
                .map_err(|e| format_clio_error(&e))?;
            Ok(format_memory_response(&memory, &params.response_format))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// List recent memories.
    #[tool(description = "Deprecated: use memory_recall with no `query` (same parameters).")]
    async fn memory_recent(
        &self,
        Parameters(params): Parameters<RecentParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let sort_by = parse_sort_by(params.sort_by.as_deref())?;
        validate_importance_filter(params.importance_min, "importance_min")?;
        validate_importance_filter(params.importance_max, "importance_max")?;
        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        let settings = self.settings()?;
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let query = RecallQuery {
                exclude_expired: !params.include_expired,
                namespace: params.namespace,
                kind: params.kind,
                tags: params.tags,
                match_all_tags: params.match_all_tags,
                importance_min: params.importance_min,
                importance_max: params.importance_max,
                sort_by,
                include_archived: params.include_archived,
                archived_only: params.archived_only,
                offset: params.offset,
                limit,
                scoring: Some(settings.scoring.clone()),
                ..Default::default()
            };
            let result = cache
                .recall(&conn, &query)
                .map_err(|e| format_clio_error(&e))?;
            Ok(format_recall_response(
                &result,
                &params.response_format,
                None,
            ))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Link two memories.
    #[tool(description = "Link two memories. Idempotent on (from, to, rel).")]
    async fn memory_link(
        &self,
        Parameters(params): Parameters<LinkParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.from_memory_id, "from_memory_id")?;
        validate_memory_id(&params.to_memory_id, "to_memory_id")?;
        if params.from_memory_id == params.to_memory_id {
            return Err("Cannot link a memory to itself.".into());
        }
        if params.relationship.trim().is_empty() {
            return Err("relationship must not be empty.".into());
        }
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let input = LinkInput {
                from_memory_id: params.from_memory_id,
                to_memory_id: params.to_memory_id,
                relationship: params.relationship,
                metadata: params.metadata,
            };
            let link = cache
                .link(&conn, &input)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&link).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Archive a memory.
    #[tool(
        description = "Hide a memory that is wrong or out of date. Reversible (memory_unarchive); prefer it to memory_delete."
    )]
    async fn memory_archive(
        &self,
        Parameters(params): Parameters<ArchiveParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let memory = cache
                .archive(&conn, &params.memory_id)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(description = "After using a numbered Clio brief, rate the suggestions once before finishing. Omit uncertain items. No effect on memory ranking.")]
    async fn memory_rate_suggestions(
        &self,
        Parameters(params): Parameters<SuggestionRatings>,
    ) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            clio_core::quality::rate_excerpts(
                &conn,
                &params.receipt,
                &params.useful,
                &params.unhelpful,
                &params.incomplete,
            )
            .map(|count| serde_json::json!({"recorded":count}).to_string())
            .map_err(|e| format_clio_error(&e))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Record whether a memory helped.
    #[tool(
        description = "Mark a recalled memory useful, wrong or stale. Use missed with session_id for a relevant memory found later that the session brief omitted."
    )]
    async fn memory_feedback(
        &self,
        Parameters(params): Parameters<FeedbackParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            clio_core::events::record_feedback(
                &conn,
                &params.memory_id,
                &params.verdict,
                params.session_id.as_deref(),
                Some("agent"),
            )
            .map_err(|e| format_clio_error(&e))?;
            Ok(format!("Recorded: {}.", params.verdict))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Unarchive a memory.
    #[tool(description = "Unarchive a memory by ID.")]
    async fn memory_unarchive(
        &self,
        Parameters(params): Parameters<UnarchiveParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let memory = cache
                .unarchive(&conn, &params.memory_id)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Permanently delete a memory.
    #[tool(
        description = "Permanently delete a memory by ID, with its links and embeddings. Cannot be undone; prefer memory_archive."
    )]
    async fn memory_delete(
        &self,
        Parameters(params): Parameters<DeleteParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let memory = cache
                .delete(&conn, &params.memory_id)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Move a memory to a different namespace.
    #[tool(description = "Move a memory to a different namespace.")]
    async fn memory_move(
        &self,
        Parameters(params): Parameters<MoveNamespaceParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        if params.namespace.trim().is_empty() {
            return Err("namespace must not be empty.".into());
        }
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let memory = cache
                .move_namespace(&conn, &params.memory_id, &params.namespace)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// List namespaces.
    #[tool(description = "List all namespace names.")]
    async fn memory_namespaces(&self) -> Result<String, String> {
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let namespaces = cache
                .list_namespaces(&conn)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&namespaces).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// List namespaces with memory counts and last activity.
    #[tool(description = "List all namespaces with memory counts and last activity.")]
    async fn memory_namespace_details(&self) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let details = clio_core::repository::namespace_details(&conn)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&details).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Permanently delete a namespace and its memories after taking a backup.
    #[tool(
        description = "Permanently delete a non-global namespace and all its memories. Takes a database backup first."
    )]
    async fn memory_namespace_delete(
        &self,
        Parameters(params): Parameters<NamespaceDeleteParams>,
    ) -> Result<String, String> {
        let namespace = params.namespace.trim();
        if namespace.is_empty() {
            return Err("namespace must not be empty.".into());
        }
        if namespace == "global" {
            return Err("the global namespace cannot be deleted.".into());
        }

        let namespace = namespace.to_string();
        let conn = self.conn.clone();
        let db_path = self.db_path.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let report = clio_core::cleanup::execute_cleanup(
                &conn,
                db_path.as_path(),
                std::slice::from_ref(&namespace),
                10,
            )
            .map_err(|e| format_clio_error(&e))?;
            cache.clear_all();
            serde_json::to_string(&report).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Get links from a memory.
    #[tool(description = "Get links from a memory.")]
    async fn memory_get_links(
        &self,
        Parameters(params): Parameters<GetLinksParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let direction = params
            .direction
            .as_deref()
            .unwrap_or("outgoing")
            .to_string();
        if !matches!(direction.as_str(), "outgoing" | "incoming" | "both") {
            return Err(format!(
                "unknown direction '{direction}'. Expected outgoing, incoming, or both."
            ));
        }
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            if direction == "outgoing" {
                // Compatible shape for existing callers.
                let links = cache
                    .get_links(&conn, &params.memory_id)
                    .map_err(|e| format_clio_error(&e))?;
                return serde_json::to_string(&links)
                    .map_err(|e| format!("Serialisation error: {e}"));
            }
            let mut contexts = clio_core::repository::get_link_contexts(&conn, &params.memory_id)
                .map_err(|e| format_clio_error(&e))?;
            if direction == "incoming" {
                contexts.retain(|c| c.direction == "incoming");
            }
            serde_json::to_string(&contexts).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// LLM-classify text into a memory (or queue for review if below threshold).
    #[tool(
        description = "LLM-classify raw text into a memory; a low-confidence result is queued in the inbox instead. Prefer memory_remember when you can write the title and kind yourself."
    )]
    async fn memory_capture(
        &self,
        Parameters(params): Parameters<CaptureParams>,
    ) -> Result<String, String> {
        if params.text.trim().is_empty() {
            return Err("text must not be empty.".into());
        }
        let conn = self.conn.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            // The explicit namespace and the cwd-detected default stay separate:
            // core resolves them with the same precedence as capture/distill
            // everywhere else (override → model's global promotion → cwd → model).
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let default_ns = if settings.context.auto_detect {
                params.clio_namespace.or_else(|| {
                    cwd_path
                        .and_then(clio_core::context::detect_namespace)
                        .map(|ctx| ctx.namespace)
                })
            } else {
                None
            };

            let classification = clio_core::capture::classify(&params.text, &settings.capture)
                .map_err(|e| format_clio_error(&e))?;
            let result = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                clio_core::capture::capture_with_classification_deferred_embedding(
                    &conn,
                    &params.text,
                    &classification,
                    params.namespace.as_deref(),
                    default_ns.as_deref(),
                    &settings,
                )
                .map_err(|e| format_clio_error(&e))?
            };

            if settings.auto_embed {
                if let (clio_core::capture::CaptureResult::Stored(memory), Some(be)) =
                    (&result, backend.as_ref())
                {
                    if let Err(e) = embed_memory_if_current(&conn, be.as_ref(), memory) {
                        tracing::warn!(memory_id = %memory.id, "capture auto-embed failed: {e}");
                    }
                }
            }
            serde_json::to_string(&result).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Distil a session delta into memories exactly once, keyed by source + session_id + cursor; a retry replays the stored result and an empty extraction is a success. Needs a configured capture model. For session-end hooks; to store one fact use memory_remember."
    )]
    async fn memory_session_checkpoint(
        &self,
        Parameters(params): Parameters<SessionCheckpointParams>,
    ) -> Result<String, String> {
        if params.text.trim().is_empty() {
            return Err("text must not be empty.".into());
        }
        if params.source.is_empty() {
            return Err("source is required.".into());
        }
        if params.session_id.is_empty() {
            return Err("session_id is required.".into());
        }
        if params.cursor < 0 {
            return Err("cursor must be zero or positive.".into());
        }
        let conn = self.conn.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            // Resolve the default namespace from cwd like memory_capture, but
            // keep an explicit namespace as the override that always wins.
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let default_namespace = if settings.context.auto_detect {
                params.clio_namespace.clone().or_else(|| {
                    cwd_path
                        .and_then(clio_core::context::detect_namespace)
                        .map(|ctx| ctx.namespace)
                })
            } else {
                None
            };

            let request = clio_core::checkpoint::CheckpointRequest {
                source: params.source,
                session_id: params.session_id,
                cursor: params.cursor,
                recover_stale: false,
                namespace_override: params.namespace,
                default_namespace,
                // The bridge strips `cwd`, so a cwd seen here came from a
                // client on this machine.
                host: params
                    .cwd
                    .as_ref()
                    .and_then(|_| clio_core::context::local_host()),
                cwd: params.cwd,
                branch: params.branch,
                ticket: params.ticket,
            };

            if let Some(existing) = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                clio_core::checkpoint::find_checkpoint(
                    &conn,
                    &request.source,
                    &request.session_id,
                    request.cursor,
                )
                .map_err(|e| format_clio_error(&e))?
            } {
                return serde_json::to_string(&existing)
                    .map_err(|e| format!("Serialisation error: {e}"));
            }

            let digest = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                clio_core::checkpoint::digest_with_prior_titles(&conn, &request, &params.text)
            };
            let (memories, usage) =
                clio_core::capture::distill_with_usage(&digest, &settings.capture)
                    .map_err(|e| format_clio_error(&e))?;
            let (result, stored_memories) = {
                let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
                let result =
                    clio_core::checkpoint::store_checkpoint(&conn, &request, &memories, &settings)
                        .map_err(|e| format_clio_error(&e))?;
                if !result.replayed {
                    clio_core::usage::record_checkpoint_usage(
                        &conn,
                        &result.checkpoint_id,
                        &settings.capture.model,
                        &usage,
                    );
                }
                let stored_memories = if !result.replayed && settings.auto_embed {
                    clio_core::repository::get_many_pub(&conn, &result.stored_memory_ids)
                        .map_err(|e| format_clio_error(&e))?
                } else {
                    Vec::new()
                };
                (result, stored_memories)
            };

            if let Some(ref be) = *backend {
                for memory in &stored_memories {
                    if let Err(e) = embed_memory_if_current(&conn, be.as_ref(), memory) {
                        tracing::warn!(memory_id = %memory.id, "checkpoint auto-embed failed: {e}");
                    }
                }
            }

            serde_json::to_string(&result).map_err(|e| format!("Serialisation error: {e}"))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Semantic vector search.
    #[tool(
        description = "Find memories by meaning: ask a question or describe the topic in your own words. Any-word keyword matches are merged in. For exact names and identifiers use memory_recall. Without an embedding backend it returns the keyword matches alone and says so."
    )]
    async fn memory_search(
        &self,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<String, String> {
        if params.query.trim().is_empty() {
            return Err("query must not be empty for semantic search.".into());
        }
        validate_response_format(&params.response_format)?;
        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        if settings.scoring.fusion {
            return tokio::task::spawn_blocking(move || {
                search_fused(&conn, &settings, backend, params, limit)
            })
            .await
            .map_err(|e| format!("Internal error: task failed: {e}"))?;
        }
        tokio::task::spawn_blocking(move || {
            let be = backend.as_ref().as_ref().ok_or_else(|| {
                "Embedding backend not available. Ensure embeddings are configured in settings. \
                 Use memory_recall (keyword search) meanwhile."
                    .to_string()
            })?;

            let query_embedding = be
                .embed_one(&params.query)
                .map_err(|e| format_clio_error(&e))?;

            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;

            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let detected_ns = resolve_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );

            let items = if params.global {
                clio_core::embeddings::semantic_recall(
                    &conn,
                    &params.query,
                    &query_embedding,
                    be.model_name(),
                    None,
                    params.include_archived,
                    !params.include_expired,
                    Some(&settings.scoring),
                    limit,
                )
            } else if params.namespace.is_some() {
                clio_core::embeddings::semantic_recall(
                    &conn,
                    &params.query,
                    &query_embedding,
                    be.model_name(),
                    Some(&detected_ns),
                    params.include_archived,
                    !params.include_expired,
                    Some(&settings.scoring),
                    limit,
                )
            } else {
                clio_core::embeddings::semantic_recall_scoped(
                    &conn,
                    &params.query,
                    &query_embedding,
                    be.model_name(),
                    &detected_ns,
                    params.include_archived,
                    !params.include_expired,
                    Some(&settings.scoring),
                    limit,
                )
            }
            .map_err(|e| format_clio_error(&e))?;

            let len = items.len() as u32;
            let result = RecallResult {
                archived_only: false,
                items,
                total: len,
                limit,
                offset: 0,
                count: len,
            };

            let note = (len == 0).then(|| {
                let mut note = String::from(
                    "No memories are similar enough to that query. Try memory_recall with \
                     one or two exact keywords",
                );
                if !params.global {
                    note.push_str(", or `global: true` to search every project");
                }
                note.push('.');
                note
            });
            Ok(format_recall_response(
                &result,
                &params.response_format,
                note,
            ))
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Read a project handover with recent evidence, open commitments, proposed reviews and a next step. Include fact_key for a dated history with supported, insufficient or conflicting evidence. No actions taken."
    )]
    async fn memory_continuity(
        &self,
        Parameters(params): Parameters<ContinuityParams>,
    ) -> Result<String, String> {
        let namespace = resolve_mcp_namespace(
            params.namespace.as_deref(),
            params.clio_namespace.as_deref(),
            params.cwd.as_deref().map(std::path::Path::new),
            self.settings()?.context.auto_detect,
        );
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let report = clio_core::continuity::report(
                &conn,
                &namespace,
                params.since.as_deref(),
                params.session_id.as_deref(),
                params.fact_key.as_deref(),
            )
            .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&report).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        description = "Only after explicit human approval, apply keep, partial or resolve to the exact commitment and evidence revision from memory_continuity. A partial decision requires the remaining action."
    )]
    async fn memory_review_commitment(
        &self,
        Parameters(params): Parameters<ReviewCommitmentParams>,
    ) -> Result<String, String> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let request = clio_core::continuity::Decision {
                namespace: params.namespace,
                memory_id: params.memory_id,
                evidence_id: params.evidence_id,
                revision: params.revision,
                action: params.action,
                remaining: params.remaining,
            };
            clio_core::continuity::decide(&conn, &request)
                .map(|changed| changed.to_string())
                .map_err(|e| format_clio_error(&e))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        description = "Preview a user-written recall check without recording or acknowledging it. Use a short non-sensitive question and an expected phrase. Never sends data to hosted embedding providers."
    )]
    async fn memory_recall_check(
        &self,
        Parameters(params): Parameters<RecallCheckParams>,
    ) -> Result<String, String> {
        let check = clio_core::quality::checks::Check {
            namespace: params.namespace,
            question: params.question,
            expected: params.expected,
        };
        check.validate().map_err(|e| format_clio_error(&e))?;
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let embedding = if matches!(
                settings.embeddings,
                clio_core::embeddings::EmbeddingConfig::Local { .. }
            ) {
                fused_query_embedding(&settings.scoring, Some(&check.question), backend)
            } else {
                None
            };
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let result = clio_core::quality::checks::run(&conn, &check, &settings, embedding)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&result).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        description = "Record a confirmed gap once per private check, outcome and source revision. A miss needs its source memory ID and revision. Never infer a gap from silence or a failed search."
    )]
    async fn memory_report_gap(
        &self,
        Parameters(params): Parameters<RecallGapParams>,
    ) -> Result<String, String> {
        let gap = clio_core::quality::checks::Gap {
            namespace: params.namespace,
            check_id: params.check_id,
            kind: params.kind,
            memory_id: params.memory_id,
            updated_at: params.updated_at,
        };
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            clio_core::quality::checks::report_gap(&conn, &gap)
                .map(|ok| ok.to_string())
                .map_err(|e| format_clio_error(&e))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        description = "Read 30 days of delivery and feedback measures, weekly trends, live quality counts and recent suggestion titles as JSON. Optional namespace filter."
    )]
    async fn memory_quality(
        &self,
        Parameters(params): Parameters<StatsParams>,
    ) -> Result<String, String> {
        let working = self.settings()?.scoring.working_memory;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let report = clio_core::quality::report(&conn, params.namespace.as_deref(), working)
                .map_err(|e| format_clio_error(&e))?;
            serde_json::to_string(&report).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        description = "Apply a requested quality control on the exact displayed revision. Verdict is useful, unhelpful (irrelevant), incomplete (right source, answer omitted), stale, wrong, mute or unmute. Mute affects automatic suggestions only."
    )]
    async fn memory_quality_feedback(
        &self,
        Parameters(params): Parameters<QualityFeedbackParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            clio_core::quality::feedback_for_delivery(
                &conn,
                &params.memory_id,
                &params.updated_at,
                &params.verdict,
                params.delivery_id.as_deref(),
            )
            .map(|ok| ok.to_string())
            .map_err(|e| format_clio_error(&e))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// Memory statistics.
    #[tool(
        description = "Store statistics: counts by namespace, kind and tag, and embedding coverage."
    )]
    async fn memory_stats(
        &self,
        Parameters(params): Parameters<StatsParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let stats = clio_core::stats::memory_stats(&conn, params.namespace.as_deref())
                .map_err(|e| format_clio_error(&e))?;

            if params.response_format != "markdown" {
                serde_json::to_string(&stats).map_err(|e| format!("Serialisation error: {e}"))
            } else {
                Ok(format_stats_md(&stats))
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Recent activity feed.
    #[tool(
        description = "Feed of recent creates, updates and archives. To browse recent memories, use memory_recall without `query`."
    )]
    async fn memory_activity(
        &self,
        Parameters(params): Parameters<ActivityParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let entries =
                clio_core::stats::recent_activity(&conn, params.namespace.as_deref(), limit)
                    .map_err(|e| format_clio_error(&e))?;

            if params.response_format != "markdown" {
                serde_json::to_string(&entries).map_err(|e| format!("Serialisation error: {e}"))
            } else {
                Ok(format_activity_md(&entries))
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Suggest links by similarity.
    #[tool(
        description = "Suggest links for a memory by embedding similarity. Needs an embedding backend."
    )]
    async fn memory_suggest_links(
        &self,
        Parameters(params): Parameters<SuggestLinksParams>,
    ) -> Result<String, String> {
        validate_memory_id(&params.memory_id, "memory_id")?;
        validate_threshold(params.threshold, "threshold")?;
        validate_response_format(&params.response_format)?;
        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let be = backend.as_ref().as_ref().ok_or_else(|| {
                "Embedding backend not available. Ensure embeddings are configured in settings."
                    .to_string()
            })?;

            let suggestions = clio_core::embeddings::suggest_links(
                &conn,
                &params.memory_id,
                be.as_ref(),
                params.threshold,
                limit,
            )
            .map_err(|e| format_clio_error(&e))?;

            if params.response_format != "markdown" {
                let items: Vec<serde_json::Value> = suggestions
                    .iter()
                    .map(|(mem, sim)| {
                        serde_json::json!({
                            "memory": mem,
                            "similarity": sim,
                        })
                    })
                    .collect();
                serde_json::to_string(&items).map_err(|e| format!("Serialisation error: {e}"))
            } else {
                Ok(format_suggestions_md(&suggestions))
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Build a context brief.
    #[tool(
        description = "One themed brief chosen by `preset`: decisions, constraints, recent activity, a person, a ticket handoff or a keyword query. For 'what should I know before this task', use memory_resume."
    )]
    async fn memory_context(
        &self,
        Parameters(params): Parameters<ContextParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let max_items = cap_limit(params.max_items);
        let conn = self.conn.clone();
        let settings = self.settings()?;
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let namespace = resolve_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );

            if params.preset == "long-term" {
                use clio_core::working_memory;
                if !settings.scoring.working_memory {
                    return Err("Working memory is disabled.".into());
                }
                let digest = working_memory::current_digest(&conn, &namespace)
                    .map_err(|e| format_clio_error(&e))?;
                return if params.response_format == "markdown" {
                    Ok(working_memory::render(digest.as_ref()))
                } else {
                    serde_json::to_string(&digest).map_err(|e| e.to_string())
                };
            }
            let preset: clio_core::assembly::ContextPreset = params
                .preset
                .parse()
                .map_err(|e: clio_core::error::ClioError| format_clio_error(&e))?;

            let request = clio_core::assembly::ContextRequest {
                namespace: Some(namespace),
                preset,
                query: params.query,
                max_items,
                char_budget: params.char_budget,
                include_links: params.include_links,
                scoring: Some(settings.scoring.clone()),
            };

            let brief = clio_core::assembly::build_context(&conn, &request)
                .map_err(|e| format_clio_error(&e))?;

            match params.response_format.as_str() {
                "json" => {
                    serde_json::to_string(&brief).map_err(|e| format!("Serialisation error: {e}"))
                }
                "compact" => Ok(compact_brief_json(&brief).to_string()),
                _ => Ok(format_brief_md(&brief)),
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Review and compare captures.
    #[tool(
        description = "Review captures with groups (compare with current memory) or list (raw items). approve, reject and edit require review_id. Prefer reject_checked with review_id and the displayed revision (proposal_revision if none). Prefer edit_checked and approve_checked with review_id and proposal_revision as expected_revision. To keep a matched capture separately, use separate with review_id and revision from groups. Only when no revision is shown, pass proposal_revision instead. For one comparison supply review_id and revision from groups with same (record a sighting) or supersede (store a replacement and retain the old memory as history)."
    )]
    async fn memory_inbox(
        &self,
        Parameters(params): Parameters<InboxParams>,
    ) -> Result<String, String> {
        let action = params.action.to_lowercase();

        // Validate up front (before offloading to the blocking pool).
        match action.as_str() {
            "groups" => {
                validate_response_format(&params.response_format)?;
                if let Some(id) = params.review_id.as_deref() {
                    validate_memory_id(id, "review_id")?;
                    if params.proposal_cursor.is_some() {
                        return Err("choose review_id or proposal_cursor, not both".into());
                    }
                }
            }
            "list" => validate_response_format(&params.response_format)?,
            "approve" | "approve_checked" | "reject" | "reject_checked" | "edit"
            | "edit_checked" | "same" | "supersede" | "separate" => {
                let id = params
                    .review_id
                    .as_deref()
                    .ok_or_else(|| format!("inbox action '{action}' requires review_id"))?;
                validate_memory_id(id, "review_id")?;
                if matches!(action.as_str(), "same" | "supersede" | "separate" | "reject_checked")
                    && params.revision.is_none()
                {
                    return Err(format!(
                        "inbox action '{action}' requires revision from groups"
                    ));
                }
                if matches!(action.as_str(), "edit_checked" | "approve_checked")
                    && params.expected_revision.is_none()
                {
                    return Err(format!(
                        "inbox action '{action}' requires expected_revision"
                    ));
                }
                if matches!(action.as_str(), "edit" | "edit_checked") {
                    if let Some(importance) = params.importance {
                        validate_importance(importance)?;
                    }
                    if let Some(confidence) = params.confidence {
                        validate_threshold(confidence, "confidence")?;
                    }
                }
            }
            other => {
                return Err(format!(
                    "unknown inbox action '{other}'. Expected list, groups, same, supersede, separate, approve, approve_checked, reject, reject_checked, edit, or edit_checked."
                ));
            }
        }

        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let settings = self.settings()?;
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            match action.as_str() {
                "groups" => {
                    let groups = match (&params.review_id, &params.proposal_cursor) {
                        (Some(id), _) => clio_core::review::group_for_review(&conn, id),
                        (None, Some(cursor)) => clio_core::review::list_group_after(
                            &conn, cursor, params.proposal_limit,
                        ),
                        (None, None) => clio_core::review::list_groups(
                            &conn, limit, params.proposal_limit,
                        ),
                    }
                    .map_err(|e| format_clio_error(&e))?;
                    drop(conn);
                    if params.response_format != "markdown" {
                        return serde_json::to_string(&groups)
                            .map_err(|e| format!("Serialisation error: {e}"));
                    }
                    let mut md = format!("**{} review groups**\n", groups.len());
                    for group in groups {
                        md.push_str(&format!("\n### {} capture(s)\n", group.items.len()));
                        if let Some(next) = group.next_cursor {
                            md.push_str(&format!("More captures at proposal_cursor `{next}`\n"));
                        }
                        if let Some(target) = group.current {
                            md.push_str(&format!("Current memory `{}`", target.id));
                            if let Some(title) = target.title {
                                md.push_str(&format!(" · {}", review_label(&title)));
                            }
                            md.push('\n');
                            comparison_md(
                                &mut md,
                                "Current",
                                &target.content,
                                target.summary.as_deref(),
                            );
                        }
                        for proposal in group.items {
                            let item = proposal.item;
                            md.push_str(&format!("\n`{}` · {} · {} · {}\n", item.id,
                                review_label(&item.suggested_namespace), review_label(item.suggested_title.as_deref().unwrap_or(&item.suggested_kind)), item.created_at));
                            let tags = item.suggested_tags.iter()
                                .map(|tag| review_label(tag)).collect::<Vec<_>>().join(", ");
                            md.push_str(&format!("**Suggested kind** {}  \n**Suggested importance** {}  \n**Suggested tags** {}\n",
                                review_label(&item.suggested_kind), item.suggested_importance,
                                if tags.is_empty() { "None" } else { &tags }));
                            md.push_str(&format!("Proposal revision `{}`\n", item.proposal_revision));
                            if proposal.changed_target {
                                md.push_str("The original changed. Use separate with the comparison revision to keep this capture.\n");
                            } else if proposal.missing_target {
                                md.push_str("The original was deleted. Use separate to keep this capture.\n");
                            }
                            if let (Some(reason), Some(revision)) = (proposal.reason, proposal.revision) {
                                md.push_str(&format!("{} · revision `{revision}`\n", reason.replace('_', " ")));
                            }
                            comparison_md(
                                &mut md,
                                "Proposed",
                                &item.content,
                                item.suggested_summary.as_deref(),
                            );
                        }
                    }
                    Ok(md)
                }
                "same" | "supersede" | "separate" => {
                    let memory = clio_core::review::resolve_duplicate(
                        &conn, params.review_id.as_deref().expect("validated present"), &action,
                        params.revision.as_deref().expect("validated present"), &settings,
                    ).map_err(|e| format_clio_error(&e))?;
                    cache.clear_all();
                    serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
                }
                "list" => {
                    let items = clio_core::review::list_pending(&conn, limit)
                        .map_err(|e| format_clio_error(&e))?;
                    if params.response_format != "markdown" {
                        let result = if params.include_status_scope {
                            serde_json::json!({ "items": items, "includes_edited": true })
                        } else {
                            serde_json::json!(items)
                        };
                        serde_json::to_string(&result)
                            .map_err(|e| format!("Serialisation error: {e}"))
                    } else {
                        Ok(review_list_md(&items))
                    }
                }
                "approve" | "approve_checked" => {
                    let id = params.review_id.as_deref().expect("validated present");
                    let memory = if let Some(expected) = params.expected_revision.as_deref() {
                        clio_core::review::approve_review_checked(&conn, id, &settings, expected)
                    } else {
                        clio_core::review::approve_review(&conn, id, &settings)
                    }.map_err(|e| format_clio_error(&e))?;
                    cache.clear_all();
                    serde_json::to_string(&memory).map_err(|e| format!("Serialisation error: {e}"))
                }
                "reject" | "reject_checked" => {
                    let id = params.review_id.as_deref().expect("validated present");
                    let item = if let Some(revision) = params.revision.as_deref() {
                        clio_core::review::reject_review_checked(
                            &conn, id, revision,
                        )
                    } else {
                        clio_core::review::reject_review(&conn, id)
                    }
                        .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                "edit" | "edit_checked" => {
                    let id = params.review_id.clone().expect("validated present");
                    let edits = clio_core::review::ReviewEdits {
                        namespace: params.namespace,
                        kind: params.kind,
                        title: params.title.map(Some),
                        summary: params.summary.map(Some),
                        tags: params.tags,
                        importance: params.importance,
                        confidence: params.confidence.map(Some),
                    };
                    let item = clio_core::review::edit_review_at(
                        &conn, &id, &edits, params.expected_revision.as_deref(),
                    )
                        .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                _ => unreachable!("action validated above"),
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Start here when beginning or resuming work: one brief of open follow-ups, blockers, constraints, recent decisions and, with `query` (the task in a sentence), relevant knowledge, each with why it is shown. Not counted as use for ranking; with `session_id` it records what it showed, so repeats are suppressed in that session."
    )]
    async fn memory_resume(
        &self,
        Parameters(params): Parameters<ResumeParams>,
    ) -> Result<String, String> {
        validate_response_format(&params.response_format)?;
        let conn = self.conn.clone();
        let settings = self.settings()?;
        let backend = self.embedding_backend.clone();
        tokio::task::spawn_blocking(move || {
            // Embedded before the lock: other tool calls need not wait on it.
            let query_embedding =
                fused_query_embedding(&settings.scoring, params.query.as_deref(), backend);
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let namespace = optional_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );

            let request = clio_core::assembly::ResumeRequest {
                namespace,
                query: params.query,
                session_id: params.session_id,
                max_items: cap_limit(params.max_items),
                char_budget: params.char_budget,
                scoring: Some(settings.scoring.clone()),
                query_embedding,
                dormant_days: settings.attention.dormant_days,
                max_age_days: settings.attention.max_age_days,
                now: None,
            };

            let brief = if params.no_record {
                if params.response_format != "json" {
                    return Err("A deferred resume requires response_format=json".into());
                }
                clio_core::assembly::build_resume_brief_unrecorded(&conn, &request)
            } else {
                clio_core::assembly::build_resume_brief(&conn, &request)
            }
            .map_err(|e| format_clio_error(&e))?;
            if params.response_format != "markdown" {
                serde_json::to_string(&brief).map_err(|e| format!("Serialisation error: {e}"))
            } else {
                Ok(resume_brief_md(&brief))
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    #[tool(
        description = "Follow-ups (open loops) on memories. Actions: add (new `content` or an existing `memory_id`), list, eligible (what needs attention now, and why), overview (eligible and open items plus review depth), complete (optional `evidence` memory), snooze (`until`), cancel, attach_external (a verified Things/Linear reference), history. Completing never rewrites the source memory."
    )]
    async fn memory_action(
        &self,
        Parameters(params): Parameters<ActionParams>,
    ) -> Result<String, String> {
        use clio_core::attention;

        let action = params.action.to_lowercase();
        match action.as_str() {
            "add" => {
                if params.content.is_none() && params.memory_id.is_none() {
                    return Err("action 'add' requires content or memory_id".into());
                }
            }
            "complete" | "snooze" | "cancel" | "attach_external" | "history" => {
                params
                    .action_id
                    .as_deref()
                    .ok_or_else(|| format!("action '{action}' requires an id"))?;
                if action == "snooze" && params.until.is_none() {
                    return Err("action 'snooze' requires until".into());
                }
                if action == "attach_external"
                    && (params.external_system.is_none() || params.external_ref.is_none())
                {
                    return Err(
                        "action 'attach_external' requires external_system and external_ref".into(),
                    );
                }
            }
            "list" => {
                if let Some(status) = params.status.as_deref() {
                    if !matches!(status, "open" | "snoozed" | "resolved" | "cancelled") {
                        return Err(format!(
                            "Invalid status '{status}'. Must be one of: open, snoozed, \
                             resolved, cancelled."
                        ));
                    }
                }
            }
            "eligible" | "overview" => {}
            other => {
                return Err(format!(
                    "unknown action '{other}'. Expected add, list, eligible, overview, complete, \
                     snooze, cancel, attach_external, or history."
                ));
            }
        }

        let limit = cap_limit(params.limit);
        let conn = self.conn.clone();
        let settings = self.settings()?;
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| format!("lock error: {e}"))?;
            let cwd_path = params.cwd.as_deref().map(std::path::Path::new);
            let detected_namespace = optional_mcp_namespace(
                params.namespace.as_deref(),
                params.clio_namespace.as_deref(),
                cwd_path,
                settings.context.auto_detect,
            );

            match action.as_str() {
                "add" => {
                    conn.execute_batch("BEGIN IMMEDIATE")
                        .map_err(|e| format!("lock error: {e}"))?;
                    let result = (|| -> Result<attention::AttentionItem, String> {
                        let memory_id = match (&params.memory_id, &params.content) {
                            (Some(id), _) => id.clone(),
                            (None, Some(text)) => {
                                clio_core::repository::remember(
                                    &conn,
                                    &clio_core::models::RememberInput {
                                        namespace: detected_namespace
                                            .clone()
                                            .unwrap_or_else(|| "global".into()),
                                        kind: "task".into(),
                                        title: None,
                                        summary: None,
                                        content: text.clone(),
                                        tags: vec!["follow-up".into()],
                                        source: None,
                                        source_ref: None,
                                        confidence: None,
                                        importance: 3,
                                        metadata: serde_json::json!({}),
                                        valid_from: None,
                                        valid_until: None,
                                        upsert: false,
                                    },
                                    &settings,
                                )
                                .map_err(|e| format_clio_error(&e))?
                                .id
                            }
                            (None, None) => unreachable!("validated above"),
                        };
                        attention::create_attention(
                            &conn,
                            &attention::AttentionInput {
                                memory_id,
                                owner: params.owner.clone(),
                                due_at: params.due_at.clone(),
                                remind_at: params.remind_at.clone(),
                                trigger: params.trigger.clone(),
                                waiting_on: params.waiting_on.clone(),
                                completion_condition: params.completion_condition.clone(),
                                actor: Some("agent".into()),
                            },
                        )
                        .map_err(|e| format_clio_error(&e))
                    })();
                    match result {
                        Ok(item) => {
                            conn.execute_batch("COMMIT")
                                .map_err(|e| format!("commit error: {e}"))?;
                            serde_json::to_string(&item)
                                .map_err(|e| format!("Serialisation error: {e}"))
                        }
                        Err(e) => {
                            let _ = conn.execute_batch("ROLLBACK");
                            Err(e)
                        }
                    }
                }
                "list" => {
                    let items = attention::list_attention(
                        &conn,
                        detected_namespace.as_deref(),
                        params.status.as_deref(),
                        limit,
                    )
                    .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&items).map_err(|e| format!("Serialisation error: {e}"))
                }
                "overview" => {
                    let overview = attention::overview(
                        &conn,
                        detected_namespace.as_deref(),
                        params.scope.as_deref(),
                        settings.attention.dormant_days,
                        settings.attention.max_age_days,
                    )
                    .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&overview)
                        .map_err(|e| format!("Serialisation error: {e}"))
                }
                "eligible" => {
                    let context = attention::EligibilityContext {
                        namespace: detected_namespace,
                        scope: params.scope.clone(),
                        now: clio_core::models::now_utc(),
                        dormant_days: settings.attention.dormant_days,
                        max_age_days: settings.attention.max_age_days,
                    };
                    let items =
                        attention::eligible(&conn, &context).map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&items).map_err(|e| format!("Serialisation error: {e}"))
                }
                "complete" => {
                    let id = params.action_id.as_deref().expect("validated present");
                    let item = attention::complete(
                        &conn,
                        id,
                        params.evidence.as_deref(),
                        params.reason.as_deref(),
                        Some("agent"),
                    )
                    .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                "snooze" => {
                    let id = params.action_id.as_deref().expect("validated present");
                    let until = params.until.as_deref().expect("validated present");
                    let item = attention::snooze(&conn, id, until, Some("agent"))
                        .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                "cancel" => {
                    let id = params.action_id.as_deref().expect("validated present");
                    let item =
                        attention::cancel(&conn, id, params.reason.as_deref(), Some("agent"))
                            .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                "attach_external" => {
                    let id = params.action_id.as_deref().expect("validated present");
                    let item = attention::attach_external(
                        &conn,
                        id,
                        params.external_system.as_deref().expect("validated"),
                        params.external_ref.as_deref().expect("validated"),
                        Some("agent"),
                    )
                    .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&item).map_err(|e| format!("Serialisation error: {e}"))
                }
                "history" => {
                    let id = params.action_id.as_deref().expect("validated present");
                    let item = attention::resolve_attention(&conn, id)
                        .map_err(|e| format_clio_error(&e))?;
                    let events = clio_core::events::list_events(&conn, &item.memory_id, limit)
                        .map_err(|e| format_clio_error(&e))?;
                    serde_json::to_string(&events).map_err(|e| format!("Serialisation error: {e}"))
                }
                _ => unreachable!("action validated above"),
            }
        })
        .await
        .map_err(|e| format!("Internal error: task failed: {e}"))?
    }

    /// Clear all in-memory caches. Individual record reads are always fresh.
    #[tool(
        description = "Maintenance: clear this process's small in-memory caches and return the counts cleared."
    )]
    async fn memory_cache_clear(
        &self,
        Parameters(_params): Parameters<CacheClearParams>,
    ) -> Result<String, String> {
        let cache = self.cache.clone();
        let result = cache.clear_all();
        serde_json::to_string(&result).map_err(|e| format!("Serialisation error: {e}"))
    }
}

// ---------------------------------------------------------------------------
// ServerHandler implementation (resources + server info)
// ---------------------------------------------------------------------------

#[tool_handler]
impl ServerHandler for ClioServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            protocol_version: Default::default(),
            capabilities: ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
            server_info: Implementation {
                name: "clio_mcp".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                ..Default::default()
            },
            instructions: Some(self.instructions()),
        }
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult {
            meta: None,
            next_cursor: None,
            resources: vec![Resource {
                raw: RawResource {
                    uri: "memory://schema".into(),
                    name: "Database Schema".into(),
                    title: None,
                    description: Some(
                        "Summary of the Clio database schema, table counts, and memory statistics."
                            .into(),
                    ),
                    mime_type: Some("text/markdown".into()),
                    size: None,
                    icons: None,
                    meta: None,
                },
                annotations: None,
            }],
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult {
            meta: None,
            next_cursor: None,
            resource_templates: vec![
                ResourceTemplate {
                    raw: RawResourceTemplate {
                        uri_template: "memory://item/{id}".into(),
                        name: "Memory Detail".into(),
                        title: None,
                        description: Some("Fetch a single memory by its ID.".into()),
                        mime_type: Some("text/markdown".into()),
                        icons: None,
                    },
                    annotations: None,
                },
                ResourceTemplate {
                    raw: RawResourceTemplate {
                        uri_template: "memory://recent/{namespace}".into(),
                        name: "Recent Memories".into(),
                        title: None,
                        description: Some("Recent memories for a given namespace.".into()),
                        mime_type: Some("text/markdown".into()),
                        icons: None,
                    },
                    annotations: None,
                },
            ],
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ReadResourceResult, ErrorData> {
        let uri = request.uri.clone();
        let conn = self.conn.clone();
        let cache = self.cache.clone();
        let scoring = if uri.starts_with("memory://recent/") {
            Some(self.settings().map_err(|e| ErrorData::internal_error(e, None))?.scoring)
        } else {
            None
        };

        let content = tokio::task::spawn_blocking(move || -> Result<String, ClioError> {
            let conn = conn
                .lock()
                .map_err(|e| ClioError::Storage(format!("lock error: {e}")))?;

            if uri == "memory://schema" {
                return clio_core::repository::schema_info(&conn);
            }

            if let Some(id) = uri.strip_prefix("memory://item/") {
                if id.is_empty() || id.len() > 256 {
                    return Err(ClioError::Validation(
                        "invalid memory ID in resource URI.".into(),
                    ));
                }
                let memory = cache.get(&conn, id)?;
                return Ok(memory_detail_md(&memory));
            }

            if let Some(namespace) = uri.strip_prefix("memory://recent/") {
                let result = cache.recall(
                    &conn,
                    &RecallQuery {
                        namespace: Some(namespace.to_string()),
                        scoring,
                        sort_by: Some(SortOrder::UpdatedDesc),
                        exclude_expired: true,
                        limit: 10,
                        ..Default::default()
                    },
                )?;
                return Ok(recall_result_md(&result));
            }

            Err(ClioError::NotFound(format!("Unknown resource URI: {uri}")))
        })
        .await
        .map_err(|e| ErrorData::internal_error(format!("Task failed: {e}"), None))?
        .map_err(|e| match e {
            ClioError::NotFound(msg) => ErrorData::resource_not_found(msg, None),
            other => ErrorData::internal_error(format_clio_error(&other), None),
        })?;

        Ok(ReadResourceResult {
            contents: vec![ResourceContents::TextResourceContents {
                uri: request.uri,
                mime_type: Some("text/markdown".into()),
                text: content,
                meta: None,
            }],
        })
    }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn acquire_database_lease(db_path: &std::path::Path) -> std::io::Result<File> {
    let mut lock_path = db_path.as_os_str().to_os_string();
    lock_path.push(".maintenance.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    // SAFETY: flock only reads the valid file descriptor and the File keeps it
    // open for the lifetime of the server.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Logging to stderr only -- stdout is the MCP transport.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let core_only =
        core_tools_requested(std::env::var(TOOLS_ENV).ok().as_deref()).map_err(|e| {
            tracing::error!("{e}");
            e
        })?;

    // Resolve the database path (supports CLIO_DB_PATH env var and platform defaults).
    let db_path = clio_core::config::resolve_db_path(None).map_err(|e| {
        tracing::error!("Failed to resolve database path: {e}");
        e
    })?;

    #[cfg(unix)]
    let _database_lease = acquire_database_lease(&db_path).map_err(|e| {
        tracing::error!("Failed to acquire database maintenance lease: {e}");
        e
    })?;

    tracing::info!(path = %db_path.display(), "Clio MCP server starting");

    // Open one shared connection (runs migrations on first use).
    let (conn, settings, backend) = {
        let path = db_path.clone();
        tokio::task::spawn_blocking(move || {
            let conn =
                clio_core::db::open(&path).map_err(|e| format!("failed to open database: {e}"))?;
            let settings = match clio_core::settings::load(&path) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("failed to load settings, using defaults: {e}");
                    clio_core::settings::Settings::default()
                }
            };
            let backend = clio_core::embeddings::create_backend(&settings.embeddings)
                .map_err(|e| {
                    tracing::warn!("embedding backend unavailable at startup: {e}");
                    e
                })
                .ok();
            Ok::<_, String>((conn, settings, backend))
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?
    };

    tracing::info!("Database ready");

    let mut server = ClioServer::new(db_path, conn, settings, backend);
    if core_only {
        server = server.core_tools_only();
        tracing::info!(
            "{TOOLS_ENV}=core: offering the {} core tools",
            CORE_TOOLS.len()
        );
    }
    let transport = rmcp::transport::io::stdio();
    let service = server.serve(transport).await.inspect_err(|e| {
        tracing::error!("Server failed to start: {e}");
    })?;

    tracing::info!("Clio MCP server running");
    service.waiting().await?;

    tracing::info!("Clio MCP server shut down");
    Ok(())
}

#[cfg(all(test, unix))]
mod maintenance_lock_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn database_lease_blocks_exclusive_maintenance() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path =
            std::env::temp_dir().join(format!("clio-mcp-lock-{}-{unique}.db", std::process::id()));
        let lease = acquire_database_lease(&db_path).unwrap();
        let mut lock_path = db_path.as_os_str().to_os_string();
        lock_path.push(".maintenance.lock");
        let maintenance = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();

        // SAFETY: maintenance is open for the duration of each flock call.
        assert_eq!(
            unsafe { libc::flock(maintenance.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB,) },
            -1
        );
        drop(lease);
        // SAFETY: maintenance remains open and now owns the exclusive lock.
        assert_eq!(
            unsafe { libc::flock(maintenance.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB,) },
            0
        );
        drop(maintenance);
        std::fs::remove_file(lock_path).unwrap();
    }
}

#[cfg(test)]
mod work_report_tests {
    use super::*;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn work_handlers_replay_conflict_history_and_exact_filter() {
        let server = ClioServer::new(
            PathBuf::from("unused-work-proof.db"),
            clio_core::db::open_in_memory().unwrap(),
            clio_core::settings::Settings::default(),
            None,
        );
        for name in ["work_report", "work_overview", "work_history"] {
            assert!(server.tool_router.has_route(name));
        }
        let mut input = json!({"report": {
            "project":"exact/project", "task":"task-1", "task_title":"Adapter proof",
            "source":"adapter-test", "session_id":"session-1", "run_id":"run-1",
            "sequence":0, "observed_at":1, "worktree":"/isolated/tree", "revision":"abc123",
            "state":"running", "summary":"Test observation", "next_step":"Check receipt",
            "next_actor":"agent", "evidence":[], "evidence_status":"current", "supersedes":null
        }});
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let first = server
            .work_report(Parameters(serde_json::from_value(input.clone()).unwrap()))
            .await
            .unwrap();
        let receipt: Value = serde_json::from_str(&first).unwrap();
        assert!(receipt["received_at"].as_u64().unwrap() >= before);
        assert_eq!(
            first,
            server
                .work_report(Parameters(serde_json::from_value(input.clone()).unwrap()))
                .await
                .unwrap()
        );
        input["report"]["summary"] = json!("Changed payload");
        assert!(
            server
                .work_report(Parameters(serde_json::from_value(input.clone()).unwrap()))
                .await
                .unwrap_err()
                .contains("different payload")
        );
        input["report"]["authority"] = json!("accepted");
        assert!(serde_json::from_value::<WorkReportParams>(input).is_err());
        let overview = server
            .work_overview(Parameters(WorkOverviewParams {
                project: Some("exact/project".into()),
                stale_after_secs: None,
            }))
            .await
            .unwrap();
        let overview: Value = serde_json::from_str(&overview).unwrap();
        assert_eq!(overview["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(overview["tasks"][0]["state"], "reporting_missing");
        let empty = server
            .work_overview(Parameters(WorkOverviewParams {
                project: Some("exact".into()),
                stale_after_secs: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&empty).unwrap()["tasks"],
            json!([])
        );
        assert!(
            server
                .work_overview(Parameters(WorkOverviewParams {
                    project: Some(" ".into()),
                    stale_after_secs: None
                }))
                .await
                .is_err()
        );
        assert!(
            server
                .work_overview(Parameters(WorkOverviewParams {
                    project: None,
                    stale_after_secs: Some(-1)
                }))
                .await
                .is_err()
        );
        let history = server
            .work_history(Parameters(WorkHistoryParams {
                source: "adapter-test".into(),
                run_id: "run-1".into(),
            }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&history).unwrap(),
            json!([receipt])
        );
    }

    #[test]
    fn work_report_schema_exposes_required_identity_and_closed_vocabulary() {
        let schema = serde_json::to_value(schemars::schema_for!(WorkReportParams)).unwrap();
        let report = &schema["properties"]["report"];
        for field in [
            "project",
            "task",
            "session_id",
            "run_id",
            "worktree",
            "revision",
        ] {
            assert!(
                report["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(field))
            );
        }
        assert_eq!(
            report["properties"]["state"]["enum"],
            json!(["running", "waiting", "stopped", "implemented"])
        );
        assert_eq!(report["additionalProperties"], false);
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver, SyncSender};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct BlockingBackend {
        started: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    struct SignallingBackend {
        started: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }

    impl clio_core::embeddings::EmbeddingBackend for SignallingBackend {
        fn model_name(&self) -> &str {
            "signalling-test"
        }

        fn dimensions(&self) -> usize {
            1
        }

        fn embed_one(&self, _text: &str) -> clio_core::error::Result<Vec<f32>> {
            self.started.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(vec![1.0])
        }

        fn embed_batch(&self, texts: &[String]) -> clio_core::error::Result<Vec<Vec<f32>>> {
            Ok(vec![vec![1.0]; texts.len()])
        }
    }

    impl clio_core::embeddings::EmbeddingBackend for BlockingBackend {
        fn model_name(&self) -> &str {
            "blocking-test"
        }

        fn dimensions(&self) -> usize {
            1
        }

        fn embed_one(&self, _text: &str) -> clio_core::error::Result<Vec<f32>> {
            self.started.wait();
            self.release.wait();
            Ok(vec![1.0])
        }

        fn embed_batch(&self, texts: &[String]) -> clio_core::error::Result<Vec<Vec<f32>>> {
            Ok(vec![vec![1.0]; texts.len()])
        }
    }

    #[tokio::test]
    async fn reloading_local_settings_never_sends_a_private_check_to_a_hosted_backend() {
        use clio_core::{
            embeddings::EmbeddingConfig,
            settings::{self, Settings},
        };
        let dir = std::env::temp_dir().join(format!("clio-check-{}", clio_core::models::new_id()));
        let path = dir.join("local.db");
        let mut next = Settings::default();
        next.scoring.fusion = true;
        next.scoring.fusion_budget_ms = 0;
        settings::save(&path, &next).unwrap();

        let mut startup = next.clone();
        startup.scoring.fusion = false;
        startup.embeddings = EmbeddingConfig::OpenAi {
            model: "fixture".into(),
            api_key: None,
            base_url: None,
        };
        let (started, calls) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        release.send(()).unwrap();
        let server = ClioServer::new(
            path.clone(),
            clio_core::db::open_in_memory().unwrap(),
            startup,
            Some(Box::new(SignallingBackend {
                started,
                release: Mutex::new(gate),
            })),
        );
        server.settings_cache.lock().unwrap().loaded_at -= Duration::from_secs(31);
        server
            .memory_recall_check(Parameters(RecallCheckParams {
                namespace: "project:orchard".into(),
                question: "When are pears ripe?".into(),
                expected: "August".into(),
            }))
            .await
            .unwrap();
        let refreshed = server.settings().unwrap();
        std::fs::remove_file(settings::settings_path(&path)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(refreshed.scoring.fusion, "settings must have reloaded");
        assert!(matches!(
            refreshed.embeddings,
            EmbeddingConfig::OpenAi { .. }
        ));
        assert!(calls.try_recv().is_err());
    }

    fn capture_endpoint(
        started: Arc<Barrier>,
        release: Arc<Barrier>,
        assistant_content: serde_json::Value,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                if read == 0 || request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    break;
                }
            }
            let header_end = request
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
                .unwrap()
                + 4;
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while request.len() < header_end + content_length {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }

            started.wait();
            release.wait();

            let body = serde_json::json!({
                "choices": [{"message": {"content": assistant_content.to_string()}}],
                "usage": {
                    "prompt_tokens": 1,
                    "completion_tokens": 1,
                    "completion_tokens_details": {"reasoning_tokens": 0},
                    "prompt_tokens_details": {"cached_tokens": 0}
                }
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            stream.flush().unwrap();
        });

        (format!("http://{address}"), handle)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn semantic_embedding_does_not_block_unrelated_database_reads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "clio-mcp-concurrency-{}-{unique}.db",
            std::process::id()
        ));
        let conn = clio_core::db::open(&db_path).unwrap();
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let server = ClioServer::new(
            db_path.clone(),
            conn,
            clio_core::settings::Settings::default(),
            Some(Box::new(BlockingBackend {
                started: started.clone(),
                release: release.clone(),
            })),
        );

        let search_server = server.clone();
        let search = tokio::spawn(async move {
            search_server
                .memory_search(Parameters(SearchParams {
                    include_expired: false,
                    query: "concurrency".into(),
                    namespace: None,
                    global: true,
                    cwd: None,
                    clio_namespace: None,
                    include_archived: false,
                    limit: 10,
                    response_format: "json".into(),
                }))
                .await
        });

        started.wait();
        let namespace_result =
            tokio::time::timeout(Duration::from_millis(500), server.memory_namespaces()).await;
        release.wait();
        search.await.unwrap().unwrap();

        assert!(
            namespace_result.is_ok(),
            "provider work held the SQLite mutex and blocked an unrelated read"
        );

        drop(server);
        std::fs::remove_file(db_path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn automatic_embedding_does_not_block_unrelated_database_reads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "clio-mcp-auto-embed-{}-{unique}.db",
            std::process::id()
        ));
        let conn = clio_core::db::open(&db_path).unwrap();
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let server = ClioServer::new(
            db_path.clone(),
            conn,
            clio_core::settings::Settings::default(),
            Some(Box::new(BlockingBackend {
                started: started.clone(),
                release: release.clone(),
            })),
        );

        let remember_server = server.clone();
        let remember = tokio::spawn(async move {
            remember_server
                .memory_remember(Parameters(RememberParams {
                    namespace: Some("global".into()),
                    cwd: None,
                    clio_namespace: None,
                    kind: "fact".into(),
                    title: Some("Concurrency".into()),
                    summary: None,
                    content: "Provider work should not block SQLite reads.".into(),
                    tags: Vec::new(),
                    source: None,
                    source_ref: None,
                    confidence: None,
                    importance: 3,
                    metadata: serde_json::json!({}),
                    valid_from: None,
                    valid_until: None,
                    upsert: false,
                    response_format: "json".into(),
                }))
                .await
        });

        started.wait();
        let namespace_result =
            tokio::time::timeout(Duration::from_millis(500), server.memory_namespaces()).await;
        release.wait();
        remember.await.unwrap().unwrap();

        assert!(
            namespace_result.is_ok(),
            "automatic embedding held the SQLite mutex and blocked an unrelated read"
        );

        drop(server);
        std::fs::remove_file(db_path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn capture_provider_does_not_block_unrelated_database_reads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "clio-mcp-capture-{}-{unique}.db",
            std::process::id()
        ));
        let conn = clio_core::db::open(&db_path).unwrap();
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (base_url, endpoint) = capture_endpoint(
            started.clone(),
            release.clone(),
            serde_json::json!({
                "kind": "fact",
                "title": "Concurrency",
                "summary": "Provider calls do not hold the database lock.",
                "tags": ["mcp"],
                "namespace": "global",
                "importance": 3,
                "confidence": 1.0
            }),
        );
        let mut settings = clio_core::settings::Settings::default();
        settings.auto_embed = false;
        settings.capture = clio_core::settings::CaptureConfig {
            enabled: true,
            api_key: Some("test-key".into()),
            base_url,
            model: "gpt-4.1".into(),
            review_threshold: None,
        };
        let server = ClioServer::new(db_path.clone(), conn, settings, None);

        let capture_server = server.clone();
        let capture = tokio::spawn(async move {
            capture_server
                .memory_capture(Parameters(CaptureParams {
                    text: "Remember the concurrency contract.".into(),
                    namespace: Some("global".into()),
                    cwd: None,
                    clio_namespace: None,
                }))
                .await
        });

        started.wait();
        let namespace_result =
            tokio::time::timeout(Duration::from_millis(500), server.memory_namespaces()).await;
        release.wait();
        capture.await.unwrap().unwrap();
        endpoint.join().unwrap();

        assert!(
            namespace_result.is_ok(),
            "capture provider work held the SQLite mutex and blocked an unrelated read"
        );

        drop(server);
        std::fs::remove_file(db_path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn capture_auto_embedding_uses_cached_backend_without_blocking_database_reads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "clio-mcp-capture-embedding-{}-{unique}.db",
            std::process::id()
        ));
        let conn = clio_core::db::open(&db_path).unwrap();
        let classification_started = Arc::new(Barrier::new(2));
        let classification_release = Arc::new(Barrier::new(2));
        let (base_url, endpoint) = capture_endpoint(
            classification_started.clone(),
            classification_release.clone(),
            serde_json::json!({
                "kind": "fact",
                "title": "Capture embedding",
                "summary": "Capture reuses the MCP embedding backend.",
                "tags": ["mcp"],
                "namespace": "global",
                "importance": 3,
                "confidence": 1.0
            }),
        );
        let mut settings = clio_core::settings::Settings::default();
        settings.auto_embed = true;
        settings.capture = clio_core::settings::CaptureConfig {
            enabled: true,
            api_key: Some("test-key".into()),
            base_url,
            model: "gpt-4.1".into(),
            review_threshold: None,
        };
        let (embedding_started_tx, embedding_started_rx) = mpsc::sync_channel(1);
        let (embedding_release_tx, embedding_release_rx) = mpsc::sync_channel(1);
        let server = ClioServer::new(
            db_path.clone(),
            conn,
            settings,
            Some(Box::new(SignallingBackend {
                started: embedding_started_tx,
                release: Mutex::new(embedding_release_rx),
            })),
        );

        let capture_server = server.clone();
        let capture = tokio::spawn(async move {
            capture_server
                .memory_capture(Parameters(CaptureParams {
                    text: "Remember that capture embedding is non-blocking.".into(),
                    namespace: Some("global".into()),
                    cwd: None,
                    clio_namespace: None,
                }))
                .await
        });

        classification_started.wait();
        classification_release.wait();
        let embedding_started = tokio::task::spawn_blocking(move || {
            embedding_started_rx.recv_timeout(Duration::from_secs(1))
        })
        .await
        .unwrap();
        if embedding_started.is_ok() {
            let namespace_result =
                tokio::time::timeout(Duration::from_millis(500), server.memory_namespaces()).await;
            embedding_release_tx.send(()).unwrap();
            assert!(
                namespace_result.is_ok(),
                "capture auto-embedding held the SQLite mutex and blocked an unrelated read"
            );
        }

        capture.await.unwrap().unwrap();
        endpoint.join().unwrap();
        assert!(
            embedding_started.is_ok(),
            "capture did not reuse the MCP server's cached embedding backend"
        );

        drop(server);
        std::fs::remove_file(db_path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn checkpoint_provider_does_not_block_unrelated_database_reads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "clio-mcp-checkpoint-{}-{unique}.db",
            std::process::id()
        ));
        let conn = clio_core::db::open(&db_path).unwrap();
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (base_url, endpoint) = capture_endpoint(
            started.clone(),
            release.clone(),
            serde_json::json!({"memories": []}),
        );
        let mut settings = clio_core::settings::Settings::default();
        settings.auto_embed = false;
        settings.capture = clio_core::settings::CaptureConfig {
            enabled: true,
            api_key: Some("test-key".into()),
            base_url,
            model: "gpt-4.1".into(),
            review_threshold: None,
        };
        let server = ClioServer::new(db_path.clone(), conn, settings, None);

        let checkpoint_server = server.clone();
        let checkpoint = tokio::spawn(async move {
            checkpoint_server
                .memory_session_checkpoint(Parameters(SessionCheckpointParams {
                    text: "No durable changes in this session.".into(),
                    source: "test-session".into(),
                    session_id: "session-1".into(),
                    cursor: 1,
                    namespace: Some("global".into()),
                    cwd: None,
                    branch: None,
                    ticket: None,
                    clio_namespace: None,
                }))
                .await
        });

        started.wait();
        let namespace_result =
            tokio::time::timeout(Duration::from_millis(500), server.memory_namespaces()).await;
        release.wait();
        checkpoint.await.unwrap().unwrap();
        endpoint.join().unwrap();

        assert!(
            namespace_result.is_ok(),
            "checkpoint provider work held the SQLite mutex and blocked an unrelated read"
        );

        drop(server);
        std::fs::remove_file(db_path).unwrap();
    }
}

#[cfg(test)]
mod surface_tests {
    use super::*;

    #[test]
    fn comparison_shows_literal_html_and_nested_fences() {
        let mut md = String::new();
        comparison_md(
            &mut md,
            "Proposed",
            "one\r```\r\n<!-- hidden -->",
            Some("a\rb"),
        );
        assert!(md.contains("```\na\nb\n```"));
        assert!(md.contains("````\none\n```\n<!-- hidden -->\n````"));
        assert!(!md.contains('\r'));
    }
    use serde_json::json;

    fn server_with(memories: &[(&str, &str, &str)]) -> ClioServer {
        let conn = clio_core::db::open_in_memory().unwrap();
        let settings = clio_core::settings::Settings::default();
        for (namespace, title, content) in memories {
            clio_core::repository::remember(
                &conn,
                &RememberInput {
                    namespace: (*namespace).into(),
                    kind: "note".into(),
                    title: Some((*title).into()),
                    summary: None,
                    content: (*content).into(),
                    tags: Vec::new(),
                    source: None,
                    source_ref: None,
                    confidence: None,
                    importance: 3,
                    metadata: json!({}),
                    valid_from: None,
                    valid_until: None,
                    upsert: false,
                },
                &settings,
            )
            .unwrap();
        }
        ClioServer::new(PathBuf::from("unused-surface.db"), conn, settings, None)
    }

    async fn recall(server: &ClioServer, args: serde_json::Value) -> Result<String, String> {
        server
            .memory_recall(Parameters(serde_json::from_value(args).unwrap()))
            .await
    }

    #[tokio::test]
    async fn inbox_shows_distinct_summaries_and_accepts_one_focused_comparison() {
        let server = server_with(&[("project:demo", "Example", "Before")]);
        let id = {
            let conn = server.conn.lock().unwrap();
            let target: String = conn
                .query_row("SELECT id FROM memories", [], |r| r.get(0))
                .unwrap();
            conn.execute("UPDATE memories SET summary='Older summary', title=?1", ["Example\r\n### Fake heading"])
                .unwrap();
            let input = serde_json::from_value(json!({
                "content": "After", "suggested_summary": "Edited summary",
                "suggested_title": "Proposal\n**Fake** `revision`",
                "suggested_namespace": "project:demo", "suggested_kind": "note",
                "metadata": { "possible_duplicate_of": target }
            }))
            .unwrap();
            clio_core::review::queue_for_review(&conn, &input)
                .unwrap()
                .id
        };
        let params = |args| Parameters(serde_json::from_value(args).unwrap());
        let md = server
            .memory_inbox(params(json!({
                "action":"groups", "review_id": id
            })))
            .await
            .unwrap();
        for expected in [
            r"Example \#\#\# Fake heading",
            r"Proposal \*\*Fake\*\* \`revision\`",
            "Older summary",
            "Edited summary",
            "Before",
            "After",
        ] {
            assert!(md.contains(expected), "{md}");
        }
        let groups = server
            .memory_inbox(params(json!({
                "action":"groups", "review_id":id, "response_format":"json"
            })))
            .await
            .unwrap();
        let groups: serde_json::Value = serde_json::from_str(&groups).unwrap();
        let revision = groups[0]["items"][0]["proposal_revision"].as_str().unwrap();
        assert!(md.contains(revision));
        let edit = |title: &str| {
            params(json!({
                "action":"edit", "review_id":id, "title":title, "expected_revision":revision
            }))
        };
        server.memory_inbox(edit("Another reviewer")).await.unwrap();
        assert!(server.memory_inbox(edit("Stale edit")).await.is_err());
        assert!(
            server
                .memory_inbox(params(json!({
                    "action":"groups", "review_id":id, "proposal_cursor":"another"
                })))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn sentence_recall_widens_to_any_word_and_says_so() {
        let server = server_with(&[
            (
                "project:demo",
                "Release procedure",
                "Deploy a release by running the ship script on Atlas.",
            ),
            ("project:demo", "Lunch", "The canteen closes at two."),
        ]);

        // Every word present: an ordinary strict result, no note.
        let strict = recall(
            &server,
            json!({"query": "deploy Atlas", "namespace": "project:demo"}),
        )
        .await
        .unwrap();
        assert!(strict.starts_with("**1 of 1 memories**"), "{strict}");

        // A sentence no single memory contains in full: widened, and said so first.
        let sentence = json!({
            "query": "how do we deploy a new release to Atlas",
            "namespace": "project:demo"
        });
        let widened = recall(&server, sentence.clone()).await.unwrap();
        assert!(
            widened.starts_with("No memory contains every word"),
            "{widened}"
        );
        assert!(widened.contains("Release procedure"));
        assert!(!widened.contains("Lunch"));

        let mut as_compact = sentence.clone();
        as_compact["response_format"] = json!("compact");
        let widened: serde_json::Value =
            serde_json::from_str(&recall(&server, as_compact).await.unwrap()).unwrap();
        assert_eq!(widened["count"], 1);
        assert!(widened["note"].as_str().unwrap().contains("wider search"));

        // `json` stays the plain core envelope: same widened items, no note.
        let mut as_json = sentence;
        as_json["response_format"] = json!("json");
        let widened: serde_json::Value =
            serde_json::from_str(&recall(&server, as_json).await.unwrap()).unwrap();
        assert_eq!(widened["count"], 1);
        assert!(widened.get("note").is_none());

        // Nothing at all: no bare "0 of 0", and a pointer to the semantic tool.
        let nothing = recall(
            &server,
            json!({"query": "quantum chromodynamics lattice", "namespace": "project:demo"}),
        )
        .await
        .unwrap();
        assert!(
            nothing.starts_with("No memories match that query, even"),
            "{nothing}"
        );
        assert!(nothing.contains("memory_search"));

        // A single word is never widened, but still gets the pointer.
        let single = recall(
            &server,
            json!({"query": "zeppelin", "namespace": "project:demo"}),
        )
        .await
        .unwrap();
        assert!(
            single.starts_with("No memories match that query. Try"),
            "{single}"
        );
    }

    #[tokio::test]
    async fn compact_lists_carry_card_fields_on_one_line() {
        let long = "Deploy notes. ".repeat(100);
        let server = server_with(&[("project:demo", "Release procedure", &long)]);
        let args = json!({
            "query": "deploy",
            "namespace": "project:demo",
            "response_format": "compact"
        });

        let compact = recall(&server, args).await.unwrap();
        assert!(!compact.contains('\n'), "compact JSON is one line");
        let value: serde_json::Value = serde_json::from_str(&compact).unwrap();
        assert_eq!(value["total"], 1);
        assert_eq!(value["archived_only"], false);
        let item = value["items"][0].as_object().unwrap();
        let mut keys: Vec<&str> = item.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "created",
                "excerpt",
                "id",
                "kind",
                "namespace",
                "score",
                "title"
            ]
        );
        assert_eq!(item["excerpt"].as_str().unwrap().chars().count(), 203);
        assert_eq!(item["created"].as_str().unwrap().len(), 10);
        // One-memory corpus: BM25 is about zero. Never negative, though.
        assert!(item["score"].as_f64().unwrap() >= 0.0);

        let brief = server
            .memory_context(params(json!({
                "namespace": "project:demo",
                "response_format": "compact"
            })))
            .await
            .unwrap();
        assert!(brief.contains("\"excerpt\""), "{brief}");
        assert!(!brief.contains("\"content\""), "{brief}");

        let unknown = recall(&server, json!({"response_format": "yaml"}))
            .await
            .unwrap_err();
        assert!(
            unknown.contains("'markdown', 'compact' or 'json'"),
            "{unknown}"
        );
    }

    /// The desktop app's remote mode (`clio-tauri/src/remote.rs`) decodes
    /// `response_format: "json"` replies, and every write reply, straight into
    /// these core types. Requests here are the ones that client sends, so a
    /// change of shape fails this test rather than an installed app.
    #[tokio::test]
    async fn json_replies_decode_into_the_core_types_programs_use() {
        let server = ClioServer::new(
            PathBuf::from("unused-surface.db"),
            clio_core::db::open_in_memory().unwrap(),
            clio_core::settings::Settings::default(),
            Some(Box::new(ConstantBackend)),
        );
        let content = "Run the ship script on Atlas.";

        // memory_remember, as cmd_remember sends it: no response_format at all.
        let stored: Memory = serde_json::from_str(
            &server
                .memory_remember(params(json!({
                    "namespace": "project:demo",
                    "kind": "note",
                    "title": "Release procedure",
                    "summary": null,
                    "content": content,
                    "tags": ["deploy"],
                    "source": null,
                    "source_ref": null,
                    "confidence": null,
                    "importance": 3,
                    "metadata": {},
                    "valid_from": null,
                    "valid_until": null,
                    "upsert": false
                })))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(stored.content, content);
        assert_eq!(stored.tags, ["deploy"]);

        // memory_update, as cmd_update sends it: the patch plus memory_id.
        let mut patch = serde_json::to_value(UpdateInput {
            title: Some(Some("Release steps".into())),
            expected_updated_at: Some(stored.updated_at.clone()),
            ..UpdateInput::default()
        })
        .unwrap();
        patch["memory_id"] = json!(stored.id);
        let updated: Memory =
            serde_json::from_str(&server.memory_update(params(patch)).await.unwrap()).unwrap();
        assert_eq!(updated.title.as_deref(), Some("Release steps"));
        assert_eq!(updated.content, content);

        // memory_recall, as cmd_recall and cmd_recent send it.
        let listed: RecallResult = serde_json::from_str(
            &recall(
                &server,
                json!({
                    "query": "ship",
                    "namespace": "project:demo",
                    "global": false,
                    "kind": null,
                    "tags": [],
                    "match_all_tags": true,
                    "importance_min": null,
                    "importance_max": null,
                    "sort_by": "importance_desc",
                    "include_archived": false,
                    "archived_only": false,
                    "limit": 10,
                    "offset": 0,
                    "response_format": "json"
                }),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(listed.count, 1);
        assert_eq!(listed.items[0].memory.content, content);
        assert!(listed.items[0].rank.is_some());

        // memory_search, as cmd_search sends it.
        let found: RecallResult = serde_json::from_str(
            &server
                .memory_search(params(json!({
                    "query": "shipping",
                    "namespace": "project:demo",
                    "global": false,
                    "include_archived": false,
                    "limit": 10,
                    "response_format": "json"
                })))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(found.count, 1);
        assert_eq!(found.items[0].memory.id, stored.id);

        // memory_recent (deprecated, still served).
        let recent: RecallResult = serde_json::from_str(
            &server
                .memory_recent(params(json!({
                    "namespace": "project:demo",
                    "limit": 10,
                    "response_format": "json"
                })))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(recent.count, 1);
        assert_eq!(recent.items[0].memory.content, content);

        // memory_get, as cmd_get sends it.
        let fetched: Memory = serde_json::from_str(
            &server
                .memory_get(params(json!({
                    "memory_id": stored.id,
                    "response_format": "json"
                })))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(fetched.id, stored.id);
    }

    #[test]
    fn instructions_do_not_overstate_json_or_resume() {
        let server = server_with(&[]);
        let instructions = server.get_info().instructions.unwrap();
        assert!(!instructions.contains("cheaper"));
        assert!(!instructions.contains("untracked"));
        assert!(instructions.contains("records what it showed"));
        assert!(instructions.contains("`compact` for structured processing"));
        assert!(instructions.contains("`json` only when a program needs whole records"));
    }

    /// Embeds everything to the same vector, so any stored memory is a match.
    struct ConstantBackend;

    impl clio_core::embeddings::EmbeddingBackend for ConstantBackend {
        fn model_name(&self) -> &str {
            "constant-test"
        }

        fn dimensions(&self) -> usize {
            1
        }

        fn embed_one(&self, _text: &str) -> clio_core::error::Result<Vec<f32>> {
            Ok(vec![1.0])
        }

        fn embed_batch(&self, texts: &[String]) -> clio_core::error::Result<Vec<Vec<f32>>> {
            Ok(vec![vec![1.0]; texts.len()])
        }
    }

    fn params<T: serde::de::DeserializeOwned>(args: serde_json::Value) -> Parameters<T> {
        Parameters(serde_json::from_value(args).unwrap())
    }

    #[tokio::test]
    async fn compact_writes_return_a_receipt_instead_of_the_record() {
        let server = server_with(&[]);
        let stored = json!({
            "namespace": "project:demo",
            "title": "Lunch",
            "content": "The canteen closes at two on Fridays.",
            "response_format": "compact"
        });

        let receipt: serde_json::Value =
            serde_json::from_str(&server.memory_remember(params(stored)).await.unwrap()).unwrap();
        let mut keys: Vec<&str> = receipt
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["id", "namespace", "title", "updated_at"]);
        assert_eq!(receipt["namespace"], "project:demo");
        assert_eq!(receipt["title"], "Lunch");

        // The receipt carries what the next update needs.
        let patch = json!({
            "memory_id": receipt["id"],
            "expected_updated_at": receipt["updated_at"],
            "title": "Lunch hours",
            "response_format": "compact"
        });
        let updated: serde_json::Value =
            serde_json::from_str(&server.memory_update(params(patch)).await.unwrap()).unwrap();
        assert_eq!(updated["title"], "Lunch hours");
        assert!(updated.get("content").is_none());

        // An unusable format is refused before anything is written.
        let refused = server
            .memory_remember(params(json!({
                "namespace": "project:demo",
                "content": "Never stored.",
                "response_format": "yaml"
            })))
            .await
            .unwrap_err();
        assert!(refused.contains("Invalid response_format 'yaml'"), "{refused}");
        let listed = recall(&server, json!({"namespace": "project:demo"}))
            .await
            .unwrap();
        assert!(listed.starts_with("**1 of 1 memories**"), "{listed}");

        // `markdown`, which the instructions tell a model to leave as the
        // default elsewhere, stores and answers with the short receipt.
        let stored: serde_json::Value = serde_json::from_str(
            &server
                .memory_remember(params(json!({
                    "namespace": "project:demo",
                    "content": "Stored on a markdown request.",
                    "response_format": "markdown"
                })))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(stored.get("id").is_some() && stored.get("content").is_none());
    }

    #[tokio::test]
    async fn arguments_that_could_only_fail_silently_are_rejected() {
        let server = server_with(&[("project:demo", "Lunch", "The canteen closes at two.")]);

        let sort = recall(&server, json!({"sort_by": "newest"}))
            .await
            .unwrap_err();
        assert!(sort.contains("Invalid sort_by 'newest'"), "{sort}");
        assert!(sort.contains("created_desc"), "{sort}");
        let recent = server
            .memory_recent(params(json!({"sort_by": "newest"})))
            .await
            .unwrap_err();
        assert!(recent.contains("created_desc"), "{recent}");

        let importance = recall(&server, json!({"importance_min": 9}))
            .await
            .unwrap_err();
        assert_eq!(importance, "importance_min must be between 1 and 5.");

        let status = server
            .memory_action(params(json!({"action": "list", "status": "done"})))
            .await
            .unwrap_err();
        assert!(
            status.contains("open, snoozed, resolved, cancelled"),
            "{status}"
        );

        // A valid sort still works.
        assert!(
            recall(
                &server,
                json!({"sort_by": "created_desc", "namespace": "project:demo"})
            )
            .await
            .unwrap()
            .contains("Lunch")
        );
    }

    #[tokio::test]
    async fn list_replies_show_when_each_memory_was_created() {
        let server = server_with(&[(
            "project:demo",
            "Staging revision confirmed",
            "Revision abc123 is on staging.",
        )]);
        let today = &clio_core::models::now_utc()[..10];

        let card = recall(&server, json!({"namespace": "project:demo"}))
            .await
            .unwrap();
        assert!(
            card.contains(&format!("project:demo/note · {today}")),
            "{card}"
        );

        let brief = server
            .memory_resume(params(json!({
                "namespace": "project:demo",
                "query": "staging revision"
            })))
            .await
            .unwrap();
        assert!(brief.contains(&format!(", {today})")), "{brief}");
    }

    #[tokio::test]
    async fn a_bare_project_name_reaches_the_same_namespace_in_every_tool() {
        let conn = clio_core::db::open_in_memory().unwrap();
        let server = ClioServer::new(
            PathBuf::from("unused-surface.db"),
            conn,
            clio_core::settings::Settings::default(),
            Some(Box::new(ConstantBackend)),
        );
        server
            .memory_remember(params(json!({
                "namespace": "project:demo",
                "title": "Release procedure",
                "content": "Run the ship script."
            })))
            .await
            .unwrap();
        server
            .memory_action(params(json!({
                "action": "add",
                "namespace": "project:demo",
                "content": "Rotate the deploy key."
            })))
            .await
            .unwrap();

        for namespace in ["demo", "project:demo"] {
            let found = server
                .memory_search(params(json!({"query": "shipping", "namespace": namespace})))
                .await
                .unwrap();
            assert!(found.contains("Release procedure"), "{namespace}: {found}");

            let follow_ups: serde_json::Value = serde_json::from_str(
                &server
                    .memory_action(params(json!({"action": "list", "namespace": namespace})))
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(follow_ups.as_array().unwrap().len(), 1, "{namespace}");
        }

        // An empty semantic result points at the keyword tool.
        let nothing = server
            .memory_search(params(
                json!({"query": "shipping", "namespace": "elsewhere"}),
            ))
            .await
            .unwrap();
        assert!(nothing.contains("memory_recall"), "{nothing}");
    }

    /// Answers each fixture query with the vector the fixture gives it.
    struct FixtureBackend(Vec<(String, Vec<f32>)>);

    impl clio_core::embeddings::EmbeddingBackend for FixtureBackend {
        fn model_name(&self) -> &str {
            "fixture"
        }

        fn dimensions(&self) -> usize {
            2
        }

        fn embed_one(&self, text: &str) -> clio_core::error::Result<Vec<f32>> {
            self.0
                .iter()
                .find(|(query, _)| query == text)
                .map(|(_, vector)| vector.clone())
                .ok_or_else(|| clio_core::error::ClioError::Config("no fixture vector".into()))
        }

        fn embed_batch(&self, texts: &[String]) -> clio_core::error::Result<Vec<Vec<f32>>> {
            texts.iter().map(|text| self.embed_one(text)).collect()
        }
    }

    #[tokio::test]
    async fn fused_search_matrix_matches_the_other_adapters() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../scripts/fixtures/fused-search.json"))
                .unwrap();
        let namespace = fixture["namespace"].as_str().unwrap();
        let vector = |value: &serde_json::Value| -> Vec<f32> {
            serde_json::from_value(value.clone()).unwrap()
        };
        for case in fixture["cases"].as_array().unwrap() {
            let query = case["query"].as_str().unwrap();
            let conn = clio_core::db::open_in_memory().unwrap();
            for memory in fixture["memories"].as_array().unwrap() {
                let input = serde_json::from_value(json!({
                    "namespace": namespace, "title": memory["title"], "content": memory["content"]
                }))
                .unwrap();
                let stored =
                    clio_core::repository::remember(&conn, &input, &Default::default()).unwrap();
                let stored_vector = vector(&memory["vector"]);
                clio_core::embeddings::store_embedding(
                    &conn,
                    &stored.id,
                    fixture["model"].as_str().unwrap(),
                    stored_vector.len(),
                    &stored_vector,
                )
                .unwrap();
            }
            // No vector in the fixture means no backend is loaded.
            let backend: Option<Box<dyn clio_core::embeddings::EmbeddingBackend>> =
                (!case["vector"].is_null()).then(|| {
                    Box::new(FixtureBackend(vec![(
                        query.to_string(),
                        vector(&case["vector"]),
                    )])) as Box<dyn clio_core::embeddings::EmbeddingBackend>
                });
            let server = ClioServer::new(
                PathBuf::from("unused-surface.db"),
                conn,
                clio_core::settings::Settings::default(),
                backend,
            );
            let reply = server
                .memory_search(params(json!({
                    "query": query, "namespace": namespace, "response_format": "json"
                })))
                .await
                .unwrap();
            let result: RecallResult = serde_json::from_str(&reply).unwrap();
            let mut titles: Vec<_> = result
                .items
                .iter()
                .map(|i| i.memory.title.as_deref().unwrap())
                .collect();
            titles.sort();
            assert_eq!(json!(titles), case["titles"], "{}", case["name"]);
        }
    }

    #[tokio::test]
    async fn search_and_resume_answer_with_keywords_when_no_backend_is_loaded() {
        let server = server_with(&[(
            "project:demo",
            "Release procedure",
            "Run the ship script before a release.",
        )]);
        let found = server
            .memory_search(params(
                json!({"query": "how do I cut a release", "namespace": "demo"}),
            ))
            .await
            .unwrap();
        assert!(found.contains("Release procedure"), "{found}");
        assert!(found.contains("keyword matches only"), "{found}");

        let brief = server
            .memory_resume(params(
                json!({"namespace": "demo", "query": "how do I cut a release"}),
            ))
            .await
            .unwrap();
        assert!(brief.contains("Release procedure"), "{brief}");
    }

    #[test]
    fn core_profile_offers_only_the_everyday_tools() {
        assert_eq!(core_tools_requested(None), Ok(false));
        assert_eq!(core_tools_requested(Some("")), Ok(false));
        assert_eq!(core_tools_requested(Some("full")), Ok(false));
        assert_eq!(core_tools_requested(Some(" core ")), Ok(true));
        let error = core_tools_requested(Some("minimal")).unwrap_err();
        assert!(error.contains("'core' or 'full'"), "{error}");

        // The default is unchanged: every tool, every instruction line.
        let full = server_with(&[]);
        assert_eq!(full.tool_router.list_all().len(), 36);
        assert!(full.tool_router.has_route("memory_recall_check"));
        assert!(full.tool_router.has_route("memory_report_gap"));
        assert!(full.tool_router.has_route("memory_rate_suggestions"));
        assert!(full.tool_router.has_route("memory_quality"));
        assert!(full.tool_router.has_route("memory_quality_feedback"));
        assert!(full.instructions().contains("- memory_inbox:"));

        let core = server_with(&[]).core_tools_only();
        let mut offered: Vec<String> = core
            .tool_router
            .list_all()
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        offered.sort_unstable();
        let mut expected = CORE_TOOLS.map(String::from);
        expected.sort_unstable();
        assert_eq!(offered, expected);

        // Instructions never point at a tool the profile does not offer.
        let instructions = core.instructions();
        for line in instructions.lines().filter(|line| line.starts_with("- ")) {
            let tool = line[2..].split(':').next().unwrap();
            assert!(CORE_TOOLS.contains(&tool), "{line}");
        }
        assert!(instructions.contains("- memory_recall:"));
        assert!(!instructions.contains("memory_capture"));
        assert!(!instructions.contains("memory_inbox"));
    }
}
