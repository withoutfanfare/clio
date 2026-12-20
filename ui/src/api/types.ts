export interface Memory {
  id: string;
  namespace: string;
  kind: string;
  title: string | null;
  summary: string | null;
  content: string;
  tags: string[];
  source: string | null;
  source_ref: string | null;
  confidence: number | null;
  importance: number;
  metadata: Record<string, unknown>;
  valid_from: string | null;
  valid_until: string | null;
  archived_at: string | null;
  knowledge_state?: "current" | "needs_verification" | "disputed" | "superseded" | "archived";
  superseded_by?: string;
  created_at: string;
  updated_at: string;
}

export interface RecallItem {
  id: string;
  namespace: string;
  kind: string;
  title: string | null;
  summary: string | null;
  content: string;
  tags: string[];
  source: string | null;
  source_ref: string | null;
  confidence: number | null;
  importance: number;
  metadata: Record<string, unknown>;
  valid_from: string | null;
  valid_until: string | null;
  archived_at: string | null;
  knowledge_state?: "current" | "needs_verification" | "disputed" | "superseded" | "archived";
  superseded_by?: string;
  created_at: string;
  updated_at: string;
  rank: number | null;
  linked_from: string | null;
}

export interface RecallResult {
  archived_only?: boolean;
  total: number;
  count: number;
  offset: number;
  limit: number;
  items: RecallItem[];
}

export interface MemoryLink {
  from_memory_id: string;
  to_memory_id: string;
  relationship: string;
  metadata: Record<string, unknown>;
  created_at: string;
}

export interface MemoryStats {
  namespace?: string | null;
  total_memories: number;
  active_memories: number;
  archived_memories: number;
  total_embeddings: number;
  embedding_coverage: number;
  by_namespace: [string, number][];
  by_kind: [string, number][];
  by_week: [string, number][];
  top_tags: [string, number][];
  total_links: number;
  link_density: number;
}

export interface RecentEntry {
  memory_id: string;
  title: string | null;
  namespace: string;
  kind: string;
  action: "created" | "updated" | "archived";
  timestamp: string;
}

export interface RememberInput {
  namespace?: string;
  kind?: string;
  title?: string;
  summary?: string;
  content: string;
  tags?: string[];
  source?: string;
  source_ref?: string;
  confidence?: number;
  importance?: number;
  metadata?: Record<string, unknown>;
  valid_from?: string;
  valid_until?: string;
  upsert?: boolean;
}

export interface MemoryPatch {
  namespace?: string;
  kind?: string;
  title?: string | null;
  summary?: string | null;
  content?: string;
  tags?: string[];
  source?: string | null;
  source_ref?: string | null;
  confidence?: number | null;
  importance?: number;
  metadata?: Record<string, unknown>;
  valid_from?: string | null;
  valid_until?: string | null;
}

export interface UpdateInput extends MemoryPatch {
  expected_updated_at: string;
}

export interface ReviewItem {
  id: string;
  proposal_revision: string;
  content: string;
  suggested_namespace: string;
  suggested_kind: string;
  suggested_title: string | null;
  suggested_summary: string | null;
  suggested_tags: string[];
  suggested_importance: number;
  suggested_confidence: number | null;
  source_route: string | null;
  source_ref: string | null;
  metadata: Record<string, unknown>;
  status: string;
  created_at: string;
  reviewed_at: string | null;
}

export interface ReviewGroup {
  current: Pick<Memory, "id" | "title" | "summary" | "content" | "updated_at"> | null;
  group_id?: string;
  next_cursor?: string;
  items: (ReviewItem & {
    missing_target?: boolean;
    changed_target?: boolean;
    revision?: string | null;
    reason?: "possible_update" | "possible_conflict" | null;
  })[];
}

export type CaptureResult =
  | ({ outcome: "Stored" } & Memory)
  | ({ outcome: "Queued" } & ReviewItem);

export interface SuggestionResult {
  memory: Memory;
  similarity: number;
}

export interface DetectedContext {
  namespace: string;
  source: "clio_namespace_file" | "git_directory" | "project_manifest";
  marker_path: string;
}

export interface ConnectionStatus {
  backend: "local" | "remote";
  label: string;
  connected: boolean;
  detail: string | null;
}

export interface CapturePreferences {
  enabled: boolean;
  model: string;
  review_threshold: number | null;
}

// Bulk operations
export interface BulkResult {
  affected: number;
}

// Namespace management
export interface NamespaceInfo {
  name: string;
  memory_count: number;
  last_activity: string | null;
}

// Namespace cleanup
export type CleanupReason = "stale_by_age" | "all_archived" | "folder_gone";

export interface CleanupCandidate {
  namespace: string;
  live_count: number;
  archived_count: number;
  last_activity: string | null;
  reasons: CleanupReason[];
}

export interface CleanupReport {
  backup_path: string | null;
  namespaces_deleted: string[];
  memories_purged: number;
}

// Consolidation
export interface ConsolidationResult {
  memory: Memory;
  source_count: number;
}

// Integrity checks
export interface IntegrityIssue {
  kind: string;
  description: string;
  suggested_fix: string;
  auto_fixable: boolean;
  affected_ids: string[];
}

export interface IntegrityReport {
  issues: IntegrityIssue[];
  total_checked: number;
  issues_found: number;
  fixed: number;
}

// Backup and restore
export interface BackupResult {
  path: string;
  size_bytes: number;
  timestamp: string;
}

export interface BackupListEntry {
  path: string;
  filename: string;
  size_bytes: number;
  created: string;
}

export interface RestoreResult {
  restored_from: string;
  integrity_ok: boolean;
}

// Import
export interface ImportResult {
  imported: number;
  skipped: number;
  errors: string[];
}

// Deduplication
export interface DuplicateCluster {
  memories: Memory[];
  similarity: number;
  match_type: "exact" | "similar";
}

export interface DuplicateScanResult {
  clusters: DuplicateCluster[];
  total_scanned: number;
  duplicates_found: number;
}

export interface MergePreview {
  keep_id: string;
  content: string;
  title: string | null;
  tags: string[];
  confidence: number | null;
  importance: number;
  namespace: string;
  kind: string;
  links_transferred: number;
  memories_archived: number;
}

export interface AttentionItem {
  id: string;
  memory_id: string;
  namespace: string;
  status: "open" | "snoozed" | "resolved" | "cancelled";
  owner: string | null;
  due_at: string | null;
  remind_at: string | null;
  trigger: string | null;
  waiting_on: string | null;
  completion_condition: string | null;
  external_system: string | null;
  external_ref: string | null;
  created_at: string;
  updated_at: string;
  resolved_at: string | null;
}

export type EligibilityReason =
  | "overdue"
  | "reminder_due"
  | "project_session"
  | "dormant";

export interface EligibleAttention extends AttentionItem {
  reason: EligibilityReason;
}

export interface AttentionOverview {
  memory_titles?: Record<string, string>;
  eligible: EligibleAttention[];
  open: AttentionItem[];
  review_pending: number;
  consolidation_stale: boolean | null;
  generated_at: string;
}

export interface LinkContext {
  from_memory_id: string;
  to_memory_id: string;
  direction: "outgoing" | "incoming";
  relationship: string;
  metadata: Record<string, unknown>;
  created_at: string;
}

export interface CaptureQueueHealth {
  pending: number | null;
  processing: number | null;
  dead: number | null;
  oldest_pending_age_secs: number | null;
  scope: "local";
  checked_at: string;
  unavailable_buckets: string[];
}

export interface ReviewEditsInput {
  namespace?: string;
  kind?: string;
  title?: string;
  summary?: string;
  tags?: string[];
  importance?: number;
}
