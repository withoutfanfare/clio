//! Vector embedding support for semantic search.
//!
//! Provides a pluggable `EmbeddingBackend` trait with two implementations:
//! - **Local** (fastembed / ONNX): fully offline, no API keys, bundled model
//! - **OpenAI**: uses the OpenAI embeddings API for higher quality at the cost
//!   of network access and an API key
//!
//! The active backend is controlled by `EmbeddingConfig`. Embeddings are stored
//! as BLOBs in the `memory_embeddings` table and compared using cosine
//! similarity for semantic recall.

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{ClioError, Result};
use crate::models::{Memory, RecallItem};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Which embedding backend to use.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum EmbeddingConfig {
    /// Fully local ONNX-based embeddings (default).
    Local {
        /// Model to use. Default: "all-MiniLM-L6-v2".
        #[serde(default = "default_local_model")]
        model: String,
    },
    /// OpenAI API embeddings.
    #[serde(rename = "openai")]
    OpenAi {
        /// API key. If absent, reads OPENAI_API_KEY_CLIO, then the shared
        /// OPENAI_API_KEY (with a warning).
        #[serde(default)]
        api_key: Option<String>,
        /// Model to use. Default: "text-embedding-3-small".
        #[serde(default = "default_openai_model")]
        model: String,
        /// Optional base URL override (for proxies or compatible APIs).
        #[serde(default)]
        base_url: Option<String>,
    },
    /// Embeddings disabled.
    Disabled,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        EmbeddingConfig::Local {
            model: default_local_model(),
        }
    }
}

fn default_local_model() -> String {
    "all-MiniLM-L6-v2".into()
}

fn default_openai_model() -> String {
    "text-embedding-3-small".into()
}

// ---------------------------------------------------------------------------
// Backend trait
// ---------------------------------------------------------------------------

/// Trait for embedding providers. Implemented by local and OpenAI backends.
pub trait EmbeddingBackend: Send + Sync {
    /// The model identifier stored alongside each embedding.
    fn model_name(&self) -> &str;

    /// The dimensionality of the output vectors.
    fn dimensions(&self) -> usize;

    /// Generate an embedding for a single text passage.
    fn embed_one(&self, text: &str) -> Result<Vec<f32>>;

    /// Generate embeddings for multiple texts.
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

// ---------------------------------------------------------------------------
// Local backend (fastembed)
// ---------------------------------------------------------------------------

#[cfg(feature = "local-embeddings-base")]
pub struct LocalBackend {
    model: std::sync::Mutex<fastembed::TextEmbedding>,
    model_name: String,
    dimensions: usize,
}

#[cfg(feature = "local-embeddings-base")]
impl LocalBackend {
    pub fn new(model_name: &str) -> Result<Self> {
        let fastembed_model = match model_name {
            "all-MiniLM-L6-v2" => fastembed::EmbeddingModel::AllMiniLML6V2,
            "all-MiniLM-L12-v2" => fastembed::EmbeddingModel::AllMiniLML12V2,
            "bge-small-en-v1.5" => fastembed::EmbeddingModel::BGESmallENV15,
            other => {
                return Err(ClioError::Config(format!(
                    "unsupported local embedding model: {other}. \
                     Supported: all-MiniLM-L6-v2, all-MiniLM-L12-v2, bge-small-en-v1.5"
                )));
            }
        };

        // Resolve cache directory: use the Clio data dir so models are found
        // regardless of the process working directory (important for .app bundles).
        let cache_dir = crate::config::resolve_db_path(None)
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("models")))
            .unwrap_or_else(|| std::path::PathBuf::from(".fastembed_cache"));

        let init_opts = fastembed::InitOptions::new(fastembed_model).with_cache_dir(cache_dir);

        let model = fastembed::TextEmbedding::try_new(init_opts)
            .map_err(|e| ClioError::Config(format!("failed to load embedding model: {e}")))?;

        // All supported models produce 384-dimension vectors.
        let dimensions = 384;

        Ok(Self {
            model: std::sync::Mutex::new(model),
            model_name: model_name.to_string(),
            dimensions,
        })
    }
}

#[cfg(feature = "local-embeddings-base")]
impl EmbeddingBackend for LocalBackend {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>> {
        let mut model = self
            .model
            .lock()
            .map_err(|e| ClioError::Storage(format!("embedding model lock poisoned: {e}")))?;
        let results = model
            .embed(vec![text], None)
            .map_err(|e| ClioError::Storage(format!("embedding generation failed: {e}")))?;

        results
            .into_iter()
            .next()
            .ok_or_else(|| ClioError::Storage("embedding returned empty result".into()))
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut model = self
            .model
            .lock()
            .map_err(|e| ClioError::Storage(format!("embedding model lock poisoned: {e}")))?;
        model
            .embed(texts, None)
            .map_err(|e| ClioError::Storage(format!("batch embedding failed: {e}")))
    }
}

// ---------------------------------------------------------------------------
// OpenAI backend
// ---------------------------------------------------------------------------

#[cfg(feature = "openai-embeddings")]
pub struct OpenAiBackend {
    api_key: String,
    model_name: String,
    base_url: String,
    client: reqwest::Client,
    dimensions: usize,
}

#[cfg(feature = "openai-embeddings")]
impl OpenAiBackend {
    pub fn new(api_key: Option<&str>, model: &str, base_url: Option<&str>) -> Result<Self> {
        let api_key = crate::settings::configured_api_key(api_key)
            .or_else(|| crate::settings::api_key_from_env("openai embeddings"))
            .ok_or_else(|| {
                ClioError::Config(format!(
                    "OpenAI API key required: set {} or configure api_key in settings",
                    crate::settings::CLIO_API_KEY_ENV
                ))
            })?;

        let base_url = base_url
            .unwrap_or("https://api.openai.com/v1")
            .trim_end_matches('/')
            .to_string();

        // text-embedding-3-small produces 1536 dims by default.
        // text-embedding-3-large produces 3072 dims.
        // text-embedding-ada-002 produces 1536 dims.
        let dimensions = match model {
            "text-embedding-3-small" => 1536,
            "text-embedding-3-large" => 3072,
            "text-embedding-ada-002" => 1536,
            _ => 1536, // Reasonable default
        };

        // reqwest has no timeout by default; a stalled connection would
        // otherwise hold an embedding call (and whatever awaits it) forever.
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| ClioError::Storage(format!("HTTP client setup failed: {e}")))?;

        Ok(Self {
            api_key,
            model_name: model.to_string(),
            base_url,
            client,
            dimensions,
        })
    }

    fn get_or_create_runtime() -> &'static tokio::runtime::Runtime {
        static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to create OpenAI embedding runtime")
        })
    }

    fn call_api_sync(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>> {
        Self::get_or_create_runtime().block_on(self.call_api(input))
    }

    async fn call_api(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>> {
        let url = format!("{}/embeddings", self.base_url);

        let body = serde_json::json!({
            "model": self.model_name,
            "input": input,
        });

        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| ClioError::Storage(format!("OpenAI API request failed: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "unknown error".into());
            tracing::debug!("OpenAI embedding API error body: {body}");
            return Err(ClioError::Storage(format!(
                "OpenAI embedding API returned {status}"
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| ClioError::Storage(format!("OpenAI API response parse error: {e}")))?;

        let data = json["data"]
            .as_array()
            .ok_or_else(|| ClioError::Storage("OpenAI API: missing 'data' array".into()))?;

        let mut embeddings = Vec::with_capacity(data.len());
        for item in data {
            let embedding = item["embedding"]
                .as_array()
                .ok_or_else(|| ClioError::Storage("OpenAI API: missing 'embedding' array".into()))?
                .iter()
                .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                .collect();
            embeddings.push(embedding);
        }

        Ok(embeddings)
    }
}

#[cfg(feature = "openai-embeddings")]
impl EmbeddingBackend for OpenAiBackend {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>> {
        let results = self.call_api_sync(vec![text.to_string()])?;
        results
            .into_iter()
            .next()
            .ok_or_else(|| ClioError::Storage("OpenAI returned empty result".into()))
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.call_api_sync(texts.to_vec())
    }
}

// ---------------------------------------------------------------------------
// Backend factory
// ---------------------------------------------------------------------------

/// Create an embedding backend from configuration.
pub fn create_backend(config: &EmbeddingConfig) -> Result<Box<dyn EmbeddingBackend>> {
    match config {
        EmbeddingConfig::Disabled => Err(ClioError::Config("embeddings are disabled".into())),

        #[cfg(feature = "local-embeddings-base")]
        EmbeddingConfig::Local { model } => {
            let backend = LocalBackend::new(model)?;
            Ok(Box::new(backend))
        }
        #[cfg(not(feature = "local-embeddings-base"))]
        EmbeddingConfig::Local { .. } => Err(ClioError::Config(
            "local embeddings not available: compile with the 'local-embeddings' or 'local-embeddings-dynamic' feature".into(),
        )),

        #[cfg(feature = "openai-embeddings")]
        EmbeddingConfig::OpenAi {
            api_key,
            model,
            base_url,
        } => {
            let backend = OpenAiBackend::new(api_key.as_deref(), model, base_url.as_deref())?;
            Ok(Box::new(backend))
        }
        #[cfg(not(feature = "openai-embeddings"))]
        EmbeddingConfig::OpenAi { .. } => Err(ClioError::Config(
            "OpenAI embeddings not available: compile with the 'openai-embeddings' feature".into(),
        )),
    }
}

/// Embed one text with a backend created for the call: the vector and the
/// model that produced it. For one-shot callers with no backend loaded.
pub fn embed_with_config(config: &EmbeddingConfig, text: &str) -> Result<(Vec<f32>, String)> {
    let backend = create_backend(config)?;
    Ok((backend.embed_one(text)?, backend.model_name().to_string()))
}

// ---------------------------------------------------------------------------
// Passage construction
// ---------------------------------------------------------------------------

/// Build the text passage to embed from a memory's fields.
pub fn build_passage(memory: &Memory) -> String {
    let mut parts = Vec::new();

    if let Some(ref title) = memory.title {
        parts.push(title.clone());
    }

    if let Some(ref summary) = memory.summary {
        parts.push(summary.clone());
    }

    if !memory.tags.is_empty() {
        parts.push(memory.tags.join(", "));
    }

    parts.push(memory.content.clone());

    parts.join(" — ")
}

// ---------------------------------------------------------------------------
// Storage (BLOB encoding of f32 vectors)
// ---------------------------------------------------------------------------

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(embedding.len() * 4);
    for &val in embedding {
        bytes.extend_from_slice(&val.to_le_bytes());
    }
    bytes
}

fn decode_embedding(blob: &[u8]) -> Result<Vec<f32>> {
    if blob.len() % 4 != 0 {
        return Err(ClioError::Storage(format!(
            "embedding blob has invalid size {} (must be a multiple of 4)",
            blob.len()
        )));
    }
    Ok(blob
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

/// Store (or replace) the embedding for a memory.
pub fn store_embedding(
    conn: &Connection,
    memory_id: &str,
    model_name: &str,
    dimensions: usize,
    embedding: &[f32],
) -> Result<()> {
    if dimensions == 0 || embedding.len() != dimensions {
        return Err(ClioError::Validation(format!(
            "embedding dimensions declared as {dimensions}, but vector contains {} values",
            embedding.len()
        )));
    }
    let blob = encode_embedding(embedding);
    let now = crate::models::now_utc();

    conn.execute(
        "INSERT OR REPLACE INTO memory_embeddings (memory_id, model, dimensions, embedding, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![memory_id, model_name, dimensions as i32, blob, now],
    )?;

    Ok(())
}

/// Delete the embedding for a memory.
pub fn delete_embedding(conn: &Connection, memory_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM memory_embeddings WHERE memory_id = ?1",
        params![memory_id],
    )?;
    Ok(())
}

/// Check whether a memory has a stored embedding.
pub fn has_embedding(conn: &Connection, memory_id: &str) -> Result<bool> {
    let exists: Option<i32> = conn
        .query_row(
            "SELECT 1 FROM memory_embeddings WHERE memory_id = ?1",
            params![memory_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

// ---------------------------------------------------------------------------
// Semantic search
// ---------------------------------------------------------------------------

/// Result of a semantic similarity comparison.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SemanticResult {
    pub memory_id: String,
    pub similarity: f64,
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> Result<f64> {
    if a.len() != b.len() {
        return Err(ClioError::Validation(format!(
            "cannot compare embeddings with different dimensions ({} and {})",
            a.len(),
            b.len()
        )));
    }

    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;

    for (ai, bi) in a.iter().zip(b.iter()) {
        let ai = *ai as f64;
        let bi = *bi as f64;
        dot += ai * bi;
        norm_a += ai * ai;
        norm_b += bi * bi;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    Ok(if denom == 0.0 { 0.0 } else { dot / denom })
}

/// Wrapper for BinaryHeap that orders by similarity ascending (min-heap).
/// The smallest similarity sits at the top so it can be ejected when a
/// better candidate arrives.
#[derive(Debug, PartialEq)]
struct ScoredEntry {
    memory_id: String,
    similarity: f64,
}

impl Eq for ScoredEntry {}

impl PartialOrd for ScoredEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScoredEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse ordering: smaller similarity = Greater, so BinaryHeap
        // keeps the minimum at the top (min-heap behaviour).
        other
            .similarity
            .partial_cmp(&self.similarity)
            .unwrap_or(std::cmp::Ordering::Equal)
    }
}

enum NamespaceFilter<'a> {
    All,
    Exact(&'a str),
}

/// Search for semantically similar memories using the query embedding.
pub fn semantic_search(
    conn: &Connection,
    query_embedding: &[f32],
    model_name: &str,
    namespace: Option<&str>,
    include_archived: bool,
    exclude_expired: bool,
    limit: u32,
) -> Result<Vec<SemanticResult>> {
    semantic_search_until(
        conn,
        query_embedding,
        model_name,
        namespace,
        include_archived,
        exclude_expired,
        &[],
        limit,
        None,
    )
}

/// [`semantic_search`] that leaves out `exclude_kinds` before the nearest
/// `limit` are chosen, and stops with an error once `deadline` passes so a
/// caller with a time budget can fall back to another result.
#[allow(clippy::too_many_arguments)]
pub(crate) fn semantic_search_until(
    conn: &Connection,
    query_embedding: &[f32],
    model_name: &str,
    namespace: Option<&str>,
    include_archived: bool,
    exclude_expired: bool,
    exclude_kinds: &[String],
    limit: u32,
    deadline: Option<std::time::Instant>,
) -> Result<Vec<SemanticResult>> {
    let filter = namespace.map_or(NamespaceFilter::All, NamespaceFilter::Exact);
    semantic_search_filtered(
        conn,
        query_embedding,
        model_name,
        filter,
        include_archived,
        exclude_expired,
        exclude_kinds,
        limit,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
fn semantic_search_filtered(
    conn: &Connection,
    query_embedding: &[f32],
    model_name: &str,
    namespace: NamespaceFilter<'_>,
    include_archived: bool,
    exclude_expired: bool,
    exclude_kinds: &[String],
    limit: u32,
    deadline: Option<std::time::Instant>,
) -> Result<Vec<SemanticResult>> {
    let mut sql = String::from(
        "SELECT e.memory_id, e.embedding
         FROM memory_embeddings e
         JOIN memories m ON m.id = e.memory_id
         WHERE e.model = ?1 AND e.dimensions = ?2",
    );

    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = vec![
        Box::new(model_name.to_string()),
        Box::new(query_embedding.len() as i64),
    ];

    if !include_archived {
        sql.push_str(" AND m.archived_at IS NULL");
        sql.push_str(crate::knowledge::CURRENT_SQL);
    }

    if exclude_expired {
        sql.push_str(" AND (m.valid_until IS NULL OR datetime(m.valid_until) > datetime('now'))");
    }

    match namespace {
        NamespaceFilter::All => {}
        NamespaceFilter::Exact(ns) => {
            let idx = param_values.len() + 1;
            sql.push_str(&format!(" AND m.namespace = ?{idx}"));
            param_values.push(Box::new(ns.to_string()));
        }
    }
    crate::repository::append_kind_exclusion(&mut sql, &mut param_values, exclude_kinds);

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let memory_id: String = row.get(0)?;
        let blob: Vec<u8> = row.get(1)?;
        Ok((memory_id, blob))
    })?;

    let capacity = limit as usize;
    let mut heap: std::collections::BinaryHeap<ScoredEntry> =
        std::collections::BinaryHeap::with_capacity(capacity + 1);

    for row_result in rows {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(ClioError::Storage(
                "semantic search overran its time budget".into(),
            ));
        }
        let (memory_id, blob) = row_result?;
        let embedding = decode_embedding(&blob)?;
        let similarity = cosine_similarity(query_embedding, &embedding)?;

        heap.push(ScoredEntry {
            memory_id,
            similarity,
        });
        if heap.len() > capacity {
            heap.pop(); // Eject the lowest-scoring entry.
        }
    }

    // Drain heap into a vec sorted by similarity descending.
    // The heap already contains at most `capacity` items, so no truncation needed.
    let results: Vec<SemanticResult> = heap
        .into_sorted_vec()
        .into_iter()
        .map(|e| SemanticResult {
            memory_id: e.memory_id,
            similarity: e.similarity,
        })
        .collect();

    Ok(results)
}

/// Perform semantic search and return full Memory objects with similarity scores.
///
/// Uses batch fetching to avoid N+1 queries. Applies a hybrid keyword boost:
/// memories that also match the query via FTS get a score uplift so that
/// direct keyword hits are not buried by purely semantic neighbours.
#[allow(clippy::too_many_arguments)]
pub fn semantic_recall(
    conn: &Connection,
    query_text: &str,
    query_embedding: &[f32],
    model_name: &str,
    namespace: Option<&str>,
    include_archived: bool,
    exclude_expired: bool,
    scoring: Option<&crate::settings::ScoringConfig>,
    limit: u32,
) -> Result<Vec<RecallItem>> {
    let canonical = namespace.map(crate::context::canonical_namespace);
    let namespace = canonical.as_deref();
    // Over-fetch semantically so the keyword boost can re-rank within a wider pool.
    let fetch_limit = limit.saturating_mul(2).max(20);
    let mut results = semantic_search(
        conn,
        query_embedding,
        model_name,
        namespace,
        include_archived,
        exclude_expired,
        fetch_limit,
    )?;

    // Similarity floor: an unrelated query should return nothing, not its
    // nearest neighbours. Applied to the raw cosine before any boost.
    if let Some(floor) = scoring.map(|s| s.min_similarity).filter(|f| *f > 0.0) {
        results.retain(|r| r.similarity >= floor);
    }

    semantic_recall_from_results(conn, query_text, results, scoring, limit)
}

fn semantic_recall_from_results(
    conn: &Connection,
    query_text: &str,
    results: Vec<SemanticResult>,
    scoring: Option<&crate::settings::ScoringConfig>,
    limit: u32,
) -> Result<Vec<RecallItem>> {
    if results.is_empty() {
        return Ok(Vec::new());
    }

    // Build a similarity map from the search results.
    let mut similarity_map: std::collections::HashMap<String, f64> =
        std::collections::HashMap::new();
    let ids: Vec<String> = results
        .iter()
        .map(|r| {
            similarity_map.insert(r.memory_id.clone(), r.similarity);
            r.memory_id.clone()
        })
        .collect();

    // Map memories that also match via FTS to a normalised match strength.
    let fts_strengths = fts_match_strengths(conn, query_text);

    // Batch-fetch all memories in one query.
    let memories = crate::repository::get_many_pub(conn, &ids)?;

    // Keyword boost: a memory that matches FTS gets a boost proportional to its
    // BM25 match strength — a strong keyword hit earns the full boost, a weak
    // one earns proportionally less, so the signal is not flattened. The cap is
    // large enough to lift a direct keyword match above unrelated semantic
    // neighbours, small enough that a strong semantic hit still outranks a weak
    // keyword match.
    const KEYWORD_BOOST: f64 = 0.3;

    // When scoring is enabled, fold the same composite multiplier the FTS recall
    // path applies (time decay x access boost x importance) onto the hybrid
    // semantic+keyword base, so both retrieval paths rank consistently. Neutral
    // when decay_lambda = 0.0 (preserves the backwards-compatibility invariant).
    let now = time::OffsetDateTime::now_utc();

    let mut items: Vec<RecallItem> = memories
        .into_iter()
        .map(|memory| {
            let semantic = similarity_map.get(&memory.id).copied().unwrap_or(0.0);
            let boost = KEYWORD_BOOST * fts_strengths.get(&memory.id).copied().unwrap_or(0.0);
            let base = semantic + boost;
            let rank = match scoring {
                Some(s) => base * crate::scoring::composite_multiplier(&memory, s, now),
                None => base,
            };
            RecallItem {
                memory,
                rank: Some(rank),
                linked_from: None,
                link_context: Vec::new(),
            }
        })
        .collect();

    // Re-sort by hybrid score descending.
    items.sort_by(|a, b| {
        b.rank
            .partial_cmp(&a.rank)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items.truncate(limit as usize);

    // Fire-and-forget access tracking.
    let id_refs: Vec<&str> = items.iter().map(|i| i.memory.id.as_str()).collect();
    if let Err(e) = crate::repository::touch_accessed(conn, &id_refs) {
        tracing::warn!("access tracking failed in semantic_recall: {e}");
    }

    Ok(items)
}

/// Semantic recall within the detected namespace, then fill remaining slots
/// from `global`. Explicit all-namespace search should call `semantic_recall`
/// with `namespace = None` instead. A detected `global` namespace stays
/// global-only, matching keyword recall.
#[allow(clippy::too_many_arguments)]
pub fn semantic_recall_scoped(
    conn: &Connection,
    query_text: &str,
    query_embedding: &[f32],
    model_name: &str,
    detected_namespace: &str,
    include_archived: bool,
    exclude_expired: bool,
    scoring: Option<&crate::settings::ScoringConfig>,
    limit: u32,
) -> Result<Vec<RecallItem>> {
    let canonical = crate::context::canonical_namespace(detected_namespace);
    let detected_namespace = canonical.as_str();
    if detected_namespace == "global" {
        return semantic_recall(
            conn,
            query_text,
            query_embedding,
            model_name,
            Some("global"),
            include_archived,
            exclude_expired,
            scoring,
            limit,
        );
    }

    let mut items = semantic_recall(
        conn,
        query_text,
        query_embedding,
        model_name,
        Some(detected_namespace),
        include_archived,
        exclude_expired,
        scoring,
        limit,
    )?;

    let remaining = limit.saturating_sub(items.len() as u32);
    if remaining > 0 {
        items.extend(semantic_recall(
            conn,
            query_text,
            query_embedding,
            model_name,
            Some("global"),
            include_archived,
            exclude_expired,
            scoring,
            remaining,
        )?);
    }

    Ok(items)
}

/// Return FTS-matching memory IDs mapped to a normalised match strength in
/// `(0.0, 1.0]`, where the strongest BM25 hit is `1.0`. Used to make the hybrid
/// keyword boost proportional to match quality rather than flat.
///
/// SQLite FTS5 `bm25()` returns a score where *smaller* (more negative) is a
/// better match. We min-max normalise so the best hit scores 1.0; when there is
/// a single hit (or all scores tie) every hit scores 1.0.
///
/// Silently returns an empty map on any FTS error (e.g. empty query).
fn fts_match_strengths(conn: &Connection, query: &str) -> std::collections::HashMap<String, f64> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return std::collections::HashMap::new();
    }
    // Wrap in quotes for literal matching, escaping any internal quotes.
    let safe = format!("\"{}\"", trimmed.replace('"', " "));
    let result: std::result::Result<Vec<(String, f64)>, _> = (|| {
        let mut stmt = conn.prepare(
            "SELECT m.id, bm25(memory_fts) AS score FROM memory_fts
             JOIN memories m ON m.rowid = memory_fts.rowid
             WHERE memory_fts MATCH ?1",
        )?;
        let rows = stmt.query_map([&safe], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?;
        rows.collect()
    })();

    let hits = result.unwrap_or_default();
    if hits.is_empty() {
        return std::collections::HashMap::new();
    }

    // Best = smallest bm25, worst = largest bm25.
    let best = hits.iter().map(|(_, s)| *s).fold(f64::INFINITY, f64::min);
    let worst = hits
        .iter()
        .map(|(_, s)| *s)
        .fold(f64::NEG_INFINITY, f64::max);
    let span = worst - best;

    hits.into_iter()
        .map(|(id, score)| {
            // span == 0 → single hit or all tied → full strength.
            let strength = if span > 0.0 {
                (worst - score) / span
            } else {
                1.0
            };
            // Keep any genuine keyword hit meaningful: floor at 0.2 so the
            // weakest match still earns a fifth of the boost, not zero.
            (id, 0.2 + 0.8 * strength)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Near-copies among chosen items
// ---------------------------------------------------------------------------

/// Remembers the items chosen so far and recognises a near-copy of one: a
/// stored embedding at least `threshold` similar, or, where the two have no
/// vectors to compare, the same title. Uses the vectors already stored, so
/// nothing is embedded. Vectors are compared only within one model and size:
/// two models' spaces are unrelated even when their sizes agree, as all three
/// local models' do. A shared title alone does not make a copy when the
/// vectors say otherwise: on the live store 84 of 96 same-title pairs were
/// below the threshold, different facts under one heading.
pub(crate) struct NearCopies {
    threshold: f64,
    kept: Vec<Kept>,
}

/// A kept item's title, and its vector with the model that produced it.
type Kept = (Option<String>, Option<(String, Vec<f32>)>);

impl NearCopies {
    pub(crate) fn new(threshold: f64) -> Self {
        Self {
            threshold,
            kept: Vec::new(),
        }
    }

    /// True when `memory` repeats an item already admitted. Otherwise it is
    /// admitted and later candidates are compared with it.
    pub(crate) fn repeats(&mut self, conn: &Connection, memory: &Memory) -> Result<bool> {
        if self.threshold <= 0.0 {
            return Ok(false);
        }
        let title = memory
            .title
            .as_deref()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty());
        let stored: Option<(String, Vec<u8>)> = conn
            .query_row(
                "SELECT model, embedding FROM memory_embeddings WHERE memory_id = ?1",
                params![memory.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // One unreadable vector must not fail the whole brief.
        let stored = stored.and_then(|(model, blob)| match decode_embedding(&blob) {
            Ok(vector) => Some((model, vector)),
            Err(e) => {
                tracing::warn!("ignoring the embedding of {}: {e}", memory.id);
                None
            }
        });
        let repeats =
            self.kept
                .iter()
                .any(|(kept_title, kept_vector)| match (kept_vector, &stored) {
                    (Some((kept_model, kept)), Some((model, vector)))
                        if kept_model == model && kept.len() == vector.len() =>
                    {
                        cosine_similarity(kept, vector)
                            .is_ok_and(|similarity| similarity >= self.threshold)
                    }
                    _ => title.is_some() && *kept_title == title,
                });
        if repeats {
            return Ok(true);
        }
        self.kept.push((title, stored));
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Similarity-based link suggestions
// ---------------------------------------------------------------------------

/// Suggest potential links for a memory based on embedding similarity.
///
/// Finds memories with cosine similarity above `threshold`, excluding
/// memories that are already linked to the given memory (in either
/// direction). Results are sorted by similarity descending.
pub fn suggest_links(
    conn: &Connection,
    memory_id: &str,
    backend: &dyn EmbeddingBackend,
    threshold: f64,
    limit: u32,
) -> Result<Vec<(Memory, f64)>> {
    suggest_links_excluding_kinds(conn, memory_id, backend, threshold, limit, &[], None)
}

/// As [`suggest_links`], but skips candidates whose `kind` appears in
/// `exclude_kinds`, and — when `max_target_degree` is set — candidates already
/// holding that many inferred links in total.
///
/// Auto-linking uses both filters: excluded kinds keep boilerplate out of the
/// graph, and the degree filter stops at-cap candidates consuming `limit` slots —
/// otherwise a newcomer to a saturated cluster has its whole suggestion budget
/// eaten by memories it is not allowed to link to, and connects to nothing. An
/// explicit `suggest-links` request passes neither: a person asking for
/// suggestions should not have results silently withheld.
pub fn suggest_links_excluding_kinds(
    conn: &Connection,
    memory_id: &str,
    backend: &dyn EmbeddingBackend,
    threshold: f64,
    limit: u32,
    exclude_kinds: &[String],
    max_target_degree: Option<u32>,
) -> Result<Vec<(Memory, f64)>> {
    // Get the embedding for the target memory (generate if needed).
    let target_embedding =
        match get_stored_embedding(conn, memory_id, backend.model_name(), backend.dimensions())? {
            Some(emb) => emb,
            None => {
                // Generate it on-the-fly.
                let memory = crate::repository::get(conn, memory_id)?;
                let passage = build_passage(&memory);
                let emb = backend.embed_one(&passage)?;
                store_embedding(
                    conn,
                    memory_id,
                    backend.model_name(),
                    backend.dimensions(),
                    &emb,
                )?;
                emb
            }
        };

    // Candidate scope: the source memory's own namespace only — cross-project
    // links are review-only and never suggested by default. Archived and
    // expired memories are never candidates.
    let source_namespace = crate::repository::get_raw(conn, memory_id)?.namespace;

    // Find similar memories, excluding the source memory and any already linked
    // (in either direction). Filtering at the SQL level avoids pulling linked
    // rows into memory and decoding their embeddings.
    // Excluded kinds are filtered in SQL rather than after scoring, so they cannot
    // consume slots from `limit` — which is applied further down, once candidates are
    // ranked by similarity.
    let kind_filter = if exclude_kinds.is_empty() {
        String::new()
    } else {
        let placeholders: Vec<String> = (0..exclude_kinds.len())
            .map(|i| format!("?{}", i + 5))
            .collect();
        format!(" AND m.kind NOT IN ({})", placeholders.join(", "))
    };

    // Numbered after the kind placeholders, matching the binding order below.
    let degree_cap = max_target_degree.map(i64::from);
    let degree_filter = if degree_cap.is_some() {
        format!(
            " AND (SELECT COUNT(*) FROM memory_links l
               WHERE l.relationship = '{AUTO_LINK_RELATIONSHIP}'
                 AND (l.from_memory_id = e.memory_id OR l.to_memory_id = e.memory_id)
             ) < ?{}",
            5 + exclude_kinds.len()
        )
    } else {
        String::new()
    };

    let current = crate::knowledge::CURRENT_SQL;
    let sql = format!(
        "SELECT e.memory_id, e.embedding
         FROM memory_embeddings e
         JOIN memories m ON m.id = e.memory_id
         WHERE m.archived_at IS NULL {current}
           AND (m.valid_until IS NULL OR datetime(m.valid_until) > datetime('now'))
           AND m.namespace = ?4
           AND e.memory_id != ?1
           AND e.model = ?2
           AND e.dimensions = ?3
           AND e.memory_id NOT IN (
               SELECT to_memory_id FROM memory_links WHERE from_memory_id = ?1
               UNION
               SELECT from_memory_id FROM memory_links WHERE to_memory_id = ?1
           ){kind_filter}{degree_filter}"
    );
    // prepare_cached: this runs once per memory in the auto-link loop, and the SQL
    // varies only with the number of excluded kinds, so the cache hits every time.
    let mut stmt = conn.prepare_cached(&sql)?;

    let dimensions = backend.dimensions() as i64;
    let model_name = backend.model_name();
    let mut bindings: Vec<&dyn rusqlite::ToSql> =
        vec![&memory_id, &model_name, &dimensions, &source_namespace];
    for kind in exclude_kinds {
        bindings.push(kind);
    }
    if let Some(ref cap) = degree_cap {
        bindings.push(cap);
    }

    let rows = stmt.query_map(bindings.as_slice(), |row| {
        let mid: String = row.get(0)?;
        let blob: Vec<u8> = row.get(1)?;
        Ok((mid, blob))
    })?;

    let mut candidates: Vec<(String, f64)> = Vec::new();
    for row_result in rows {
        let (mid, blob) = row_result?;
        let embedding = decode_embedding(&blob)?;
        let similarity = cosine_similarity(&target_embedding, &embedding)?;
        if similarity >= threshold {
            candidates.push((mid, similarity));
        }
    }

    candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    candidates.truncate(limit as usize);

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // Batch-fetch all candidate memories in one query.
    let sim_map: std::collections::HashMap<String, f64> = candidates.iter().cloned().collect();
    let ids: Vec<String> = candidates.into_iter().map(|(id, _)| id).collect();
    let memories = crate::repository::get_many_pub(conn, &ids)?;

    let mut results: Vec<(Memory, f64)> = memories
        .into_iter()
        .filter_map(|m| sim_map.get(&m.id).map(|&sim| (m, sim)))
        .collect();

    // Maintain similarity ordering.
    results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    Ok(results)
}

// ---------------------------------------------------------------------------
// Auto-link inference
// ---------------------------------------------------------------------------

/// Report from an auto-link inference pass.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AutoLinkReport {
    pub memories_processed: u32,
    pub links_created: u32,
    /// Memories passed over because no embedding could be produced for them.
    /// Kept distinct from `memories_processed` so a driver can fail loudly on a
    /// broken embedding backend instead of mistaking it for a finished corpus.
    #[serde(default)]
    pub memories_skipped: u32,
    pub last_watermark: Option<String>,
    /// ID paired with `last_watermark` to resume safely when multiple memories
    /// share the same update timestamp.
    #[serde(default)]
    pub last_watermark_id: Option<String>,
}

/// Relationship recorded for links inferred from embedding similarity. The prefix
/// keeps them distinguishable from links a human created, so they can be audited or
/// removed without touching deliberate ones.
pub const AUTO_LINK_RELATIONSHIP: &str = "auto:relates_to";

/// Hold the cross-process lock shared by every automatic-linking entry point.
/// The operating system releases it when this value is dropped.
#[cfg(unix)]
pub struct AutoLinkLock {
    _file: std::fs::File,
}

#[cfg(not(unix))]
pub struct AutoLinkLock;

/// Acquire the advisory lock for this database's auto-link pass.
#[cfg(unix)]
pub fn acquire_auto_link_lock(db_path: &std::path::Path) -> Result<AutoLinkLock> {
    use std::os::unix::io::AsRawFd;

    let mut lock_path = db_path.as_os_str().to_owned();
    lock_path.push(".auto-link.lock");
    let lock_path = std::path::PathBuf::from(lock_path);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| {
            ClioError::Storage(format!(
                "could not open auto-link lock {}: {e}",
                lock_path.display()
            ))
        })?;

    // SAFETY: flock operates on a file descriptor owned by `file`; the lock is
    // released when that descriptor closes.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(ClioError::Conflict(format!(
            "another auto-link run already holds {}; not starting a second",
            lock_path.display()
        )));
    }

    Ok(AutoLinkLock { _file: file })
}

#[cfg(not(unix))]
pub fn acquire_auto_link_lock(_db_path: &std::path::Path) -> Result<AutoLinkLock> {
    Ok(AutoLinkLock)
}

/// Count the inferred links touching a memory in either direction, so
/// `max_links_per_memory` bounds total degree — what actually governs how much
/// context a recall pulls in, since recall walks edges both ways. Counting only
/// outgoing links let a memory that many others point at grow without bound
/// (observed at total degree 23 against a configured cap of 5).
fn count_auto_links(conn: &Connection, memory_id: &str) -> Result<u32> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_links
         WHERE (from_memory_id = ?1 OR to_memory_id = ?1) AND relationship = ?2",
        rusqlite::params![memory_id, AUTO_LINK_RELATIONSHIP],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as u32)
}

/// Run a batch of automatic link inference.
///
/// Processes memories updated since `since` (or all if None), generates
/// embeddings if missing, finds similar memories above the threshold, and
/// creates links with the [`AUTO_LINK_RELATIONSHIP`] relationship, up to
/// `max_links_per_memory` in total per memory across all runs.
///
/// Unembedded memories are batch-fetched and batch-embedded in a single pass
/// to avoid N sequential round-trips to the embedding backend.
pub fn auto_link_batch(
    conn: &Connection,
    backend: &dyn EmbeddingBackend,
    since: Option<&str>,
    since_id: Option<&str>,
    config: &crate::settings::AutoLinkConfig,
) -> Result<AutoLinkReport> {
    // Query memories updated since the watermark. `id` breaks timestamp ties so
    // the processing order — and therefore the resulting link graph — is
    // reproducible from the same data and settings.
    let mut sql =
        String::from("SELECT id, updated_at, kind FROM memories m WHERE archived_at IS NULL");
    sql.push_str(crate::knowledge::CURRENT_SQL);
    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    if let Some(watermark) = since {
        let idx = param_values.len() + 1;
        if let Some(watermark_id) = since_id {
            let id_idx = idx + 1;
            sql.push_str(&format!(
                " AND (updated_at > ?{idx} OR (updated_at = ?{idx} AND id > ?{id_idx}))"
            ));
            param_values.push(Box::new(watermark.to_string()));
            param_values.push(Box::new(watermark_id.to_string()));
        } else {
            // An explicit CLI --since timestamp keeps its historical exclusive
            // semantics. Cursors returned by a batch always include `since_id`.
            sql.push_str(&format!(" AND updated_at > ?{idx}"));
            param_values.push(Box::new(watermark.to_string()));
        }
    }

    sql.push_str(" ORDER BY updated_at ASC, id ASC");
    let idx = param_values.len() + 1;
    sql.push_str(&format!(" LIMIT ?{idx}"));
    param_values.push(Box::new(config.batch_size));

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let id: String = row.get(0)?;
        let updated_at: String = row.get(1)?;
        let kind: String = row.get(2)?;
        Ok((id, updated_at, kind))
    })?;

    let candidates: Vec<(String, String, String)> =
        rows.collect::<std::result::Result<Vec<_>, _>>()?;

    // --- Batch embed unembedded candidates ---
    // Collect IDs that lack embeddings.
    let unembedded_ids: Vec<String> = candidates
        .iter()
        .filter_map(|(id, _, _)| {
            match has_embedding_for_space(conn, id, backend.model_name(), backend.dimensions()) {
                Ok(false) => Some(id.clone()),
                _ => None,
            }
        })
        .collect();

    if !unembedded_ids.is_empty() {
        // Batch-fetch all unembedded memories in one query.
        let memories = crate::repository::get_many_pub(conn, &unembedded_ids)?;

        // Build passages in the same order as the fetched memories.
        let passages: Vec<String> = memories.iter().map(build_passage).collect();

        // Batch-embed all passages at once.
        match backend.embed_batch(&passages) {
            Ok(embeddings) => {
                // Store each embedding. If one store fails, log and continue.
                for (memory, embedding) in memories.iter().zip(embeddings.iter()) {
                    if let Err(e) = store_embedding(
                        conn,
                        &memory.id,
                        backend.model_name(),
                        backend.dimensions(),
                        embedding,
                    ) {
                        tracing::warn!(
                            memory_id = memory.id,
                            "auto-link: failed to store embedding: {e}"
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    "auto-link: batch embedding failed, falling back to per-memory: {e}"
                );
                // Fall back to per-memory embedding so we still make progress.
                for memory in &memories {
                    if let Err(e) = embed_and_store(conn, backend, memory) {
                        tracing::warn!(
                            memory_id = memory.id,
                            "auto-link: fallback embed failed: {e}"
                        );
                    }
                }
            }
        }
    }

    // --- Link inference ---
    let mut memories_processed: u32 = 0;
    let mut links_created: u32 = 0;
    let mut memories_skipped: u32 = 0;
    let mut last_watermark: Option<String> = None;
    let mut last_watermark_id: Option<String> = None;

    for (memory_id, updated_at, kind) in &candidates {
        last_watermark = Some(updated_at.clone());
        last_watermark_id = Some(memory_id.clone());

        // Excluded kinds are skipped as sources as well as targets, so a boilerplate
        // memory neither gathers links nor is gathered. Advance the watermark so the
        // pass still makes progress past it.
        if config.exclude_kinds.contains(kind) {
            memories_processed += 1;
            continue;
        }

        // Skip if embedding is still missing (e.g. both batch and fallback failed).
        // Counted as skipped, not processed: a whole batch of these means the
        // embedding backend is broken, and a driver must be able to tell that
        // apart from an exhausted corpus.
        if !has_embedding_for_space(conn, memory_id, backend.model_name(), backend.dimensions())
            .unwrap_or(false)
        {
            tracing::warn!(memory_id, "auto-link: skipping — no embedding available");
            memories_skipped += 1;
            continue;
        }

        // `max_links_per_memory` is a total-degree bound, not a per-run allowance.
        // This loop runs on a timer, so requesting the full quota every pass let
        // auto-links accumulate without bound — memories were observed holding 17
        // against a configured 3. Budget against what already exists (in both
        // directions), and skip a memory that is already at its cap.
        let existing_auto_links = count_auto_links(conn, memory_id)?;
        let remaining = config
            .max_links_per_memory
            .saturating_sub(existing_auto_links);
        if remaining == 0 {
            memories_processed += 1;
            continue;
        }

        // Find similar memories above threshold. At-cap candidates are filtered
        // in SQL so they cannot consume suggestion slots from `remaining`.
        match suggest_links_excluding_kinds(
            conn,
            memory_id,
            backend,
            config.threshold,
            remaining,
            &config.exclude_kinds,
            Some(config.max_links_per_memory),
        ) {
            Ok(suggestions) => {
                for (target_memory, _similarity) in suggestions {
                    // A link raises the target's degree too. The suggestion query
                    // already filters at-cap targets; re-check here because links
                    // created earlier in this same pass can move a target to its
                    // cap after the query ran.
                    let target_degree = count_auto_links(conn, &target_memory.id)?;
                    if target_degree >= config.max_links_per_memory {
                        continue;
                    }
                    let link_input = crate::models::LinkInput {
                        from_memory_id: memory_id.clone(),
                        to_memory_id: target_memory.id.clone(),
                        relationship: AUTO_LINK_RELATIONSHIP.to_string(),
                        metadata: serde_json::json!({}),
                    };
                    match crate::repository::link(conn, &link_input) {
                        Ok(_) => links_created += 1,
                        Err(e) => {
                            // warn, not debug: a run of these (SQLITE_BUSY from a
                            // concurrent pass) is the only symptom of contention,
                            // and the CLI's default filter hides debug output.
                            tracing::warn!(
                                from = memory_id,
                                to = target_memory.id,
                                "auto-link: link not created ({})",
                                e
                            );
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(memory_id, "auto-link: suggest_links failed: {e}");
            }
        }

        memories_processed += 1;
    }

    tracing::info!(
        memories_processed,
        links_created,
        memories_skipped,
        "auto-link batch complete"
    );

    Ok(AutoLinkReport {
        memories_processed,
        links_created,
        memories_skipped,
        last_watermark,
        last_watermark_id,
    })
}

/// Retrieve the stored embedding for a memory, if it exists.
fn get_stored_embedding(
    conn: &Connection,
    memory_id: &str,
    model_name: &str,
    dimensions: usize,
) -> Result<Option<Vec<f32>>> {
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT embedding FROM memory_embeddings
             WHERE memory_id = ?1 AND model = ?2 AND dimensions = ?3",
            params![memory_id, model_name, dimensions as i64],
            |row| row.get(0),
        )
        .optional()?;

    match blob {
        Some(b) => Ok(Some(decode_embedding(&b)?)),
        None => Ok(None),
    }
}

fn has_embedding_for_space(
    conn: &Connection,
    memory_id: &str,
    model_name: &str,
    dimensions: usize,
) -> Result<bool> {
    let exists: Option<i32> = conn
        .query_row(
            "SELECT 1 FROM memory_embeddings
             WHERE memory_id = ?1 AND model = ?2 AND dimensions = ?3",
            params![memory_id, model_name, dimensions as i64],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

// ---------------------------------------------------------------------------
// Convenience: embed and store for a memory
// ---------------------------------------------------------------------------

/// Generate and store an embedding for a memory using the given backend.
pub fn embed_and_store(
    conn: &Connection,
    backend: &dyn EmbeddingBackend,
    memory: &Memory,
) -> Result<()> {
    let passage = build_passage(memory);
    let embedding = backend.embed_one(&passage)?;
    store_embedding(
        conn,
        &memory.id,
        backend.model_name(),
        backend.dimensions(),
        &embedding,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Bulk embedding management
// ---------------------------------------------------------------------------

/// Count how many memories are missing embeddings.
pub fn count_unembedded(conn: &Connection) -> Result<u32> {
    let count: u32 = conn.query_row(
        "SELECT COUNT(*) FROM memories m
         WHERE NOT EXISTS (SELECT 1 FROM memory_embeddings e WHERE e.memory_id = m.id)",
        [],
        |row| row.get(0),
    )?;
    Ok(count)
}

/// Return IDs of memories that don't have embeddings yet.
pub fn list_unembedded(conn: &Connection, limit: u32) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT m.id FROM memories m
         WHERE NOT EXISTS (SELECT 1 FROM memory_embeddings e WHERE e.memory_id = m.id)
         ORDER BY m.updated_at DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit], |row| row.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Return IDs whose embedding is missing or belongs to a different model
/// space. Backfill uses this after a provider/model change to replace stale
/// vectors rather than treating any stored vector as current.
pub fn list_embeddings_needing_refresh(
    conn: &Connection,
    model_name: &str,
    dimensions: usize,
    limit: u32,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT m.id FROM memories m
         WHERE NOT EXISTS (
             SELECT 1 FROM memory_embeddings e
             WHERE e.memory_id = m.id AND e.model = ?1 AND e.dimensions = ?2
         )
         ORDER BY m.updated_at DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![model_name, dimensions as i64, limit], |row| {
        row.get(0)
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_memory(conn: &Connection, content: &str) -> crate::models::Memory {
        let input = crate::models::RememberInput {
            namespace: "project:test".into(),
            kind: "note".into(),
            title: Some("t".into()),
            summary: None,
            content: content.into(),
            tags: vec![],
            source: None,
            source_ref: None,
            confidence: None,
            importance: 3,
            metadata: serde_json::json!({}),
            valid_from: None,
            valid_until: None,
            upsert: false,
        };
        crate::repository::remember(conn, &input, &crate::settings::Settings::default()).unwrap()
    }

    fn add_link(conn: &Connection, from: &str, to: &str, relationship: &str) {
        crate::repository::link(
            conn,
            &crate::models::LinkInput {
                from_memory_id: from.to_string(),
                to_memory_id: to.to_string(),
                relationship: relationship.to_string(),
                metadata: serde_json::json!({}),
            },
        )
        .unwrap();
    }

    #[test]
    fn auto_link_count_ignores_human_links_and_counts_both_directions() {
        // The per-memory cap is a total-degree budget across timed runs, so it is
        // counted against inferred links in BOTH directions — recall walks edges
        // both ways, so an inbound link costs recall exactly what an outbound one
        // does. Human links must never count, or deliberate curation would exhaust
        // a memory's inference quota.
        let conn = crate::db::open_in_memory().unwrap();
        let a = insert_memory(&conn, "source memory");
        let b = insert_memory(&conn, "target one");
        let c = insert_memory(&conn, "target two");
        let d = insert_memory(&conn, "unrelated source");

        add_link(&conn, &a.id, &b.id, AUTO_LINK_RELATIONSHIP);
        add_link(&conn, &a.id, &c.id, AUTO_LINK_RELATIONSHIP);
        add_link(&conn, &a.id, &d.id, "relates_to"); // human link, must not count
        add_link(&conn, &d.id, &b.id, AUTO_LINK_RELATIONSHIP); // inbound for b

        assert_eq!(
            count_auto_links(&conn, &a.id).unwrap(),
            2,
            "inferred links count toward the cap; the human link must not",
        );
        assert_eq!(count_auto_links(&conn, &d.id).unwrap(), 1);
        assert_eq!(
            count_auto_links(&conn, &b.id).unwrap(),
            2,
            "inbound inferred links count toward total degree",
        );
    }

    #[test]
    fn excluded_kinds_default_to_receipts_only() {
        // The default must exclude receipts, since that is the measured problem
        // (mean degree 4.86 against 2.03 for `fact`), and must not quietly exclude
        // anything else — dropping a substantive kind would lose real connections.
        let config = crate::settings::AutoLinkConfig::default();
        assert_eq!(config.exclude_kinds, vec!["receipt".to_string()]);
    }

    #[test]
    fn exclude_kinds_survives_a_settings_file_written_before_the_field_existed() {
        // Existing installs have no exclude_kinds key. Deserialising must fall back to
        // the default rather than an empty list, or upgrading would silently keep
        // linking receipts.
        let json = r#"{"enabled": true, "threshold": 0.6}"#;
        let config: crate::settings::AutoLinkConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.exclude_kinds, vec!["receipt".to_string()]);
        assert_eq!(config.max_links_per_memory, 3, "other defaults still apply");
    }

    #[cfg(unix)]
    #[test]
    fn auto_link_lock_rejects_an_overlapping_holder() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("memory.db");

        let _first = acquire_auto_link_lock(&db_path).unwrap();
        let second = acquire_auto_link_lock(&db_path);

        assert!(
            second.is_err(),
            "CLI and daemon passes must not hold the same auto-link lock concurrently"
        );
    }

    // The cap itself (budgeting, saturation on over-cap data, target-side
    // enforcement) is tested through `auto_link_batch` in tests/integration.rs —
    // a unit test here could only re-assert the standard library.

    #[test]
    fn encode_decode_round_trip() {
        let original = vec![1.0f32, -0.5, 0.0, 3.14160];
        let encoded = encode_embedding(&original);
        let decoded = decode_embedding(&encoded).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn decode_rejects_invalid_blob_size() {
        let blob = vec![0u8, 1, 2]; // 3 bytes, not a multiple of 4
        assert!(decode_embedding(&blob).is_err());
    }

    #[test]
    fn cosine_similarity_identical_vectors() {
        let a = vec![1.0, 0.0, 0.0];
        let similarity = cosine_similarity(&a, &a).unwrap();
        assert!((similarity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_orthogonal_vectors() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let similarity = cosine_similarity(&a, &b).unwrap();
        assert!(similarity.abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_opposite_vectors() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![-1.0, 0.0, 0.0];
        let similarity = cosine_similarity(&a, &b).unwrap();
        assert!((similarity + 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_rejects_dimension_mismatch() {
        let error = cosine_similarity(&[1.0, 0.0], &[1.0]).unwrap_err();
        assert!(error.to_string().contains("different dimensions"));
    }

    #[test]
    fn default_config_is_local() {
        let config = EmbeddingConfig::default();
        assert!(matches!(config, EmbeddingConfig::Local { .. }));
    }

    #[test]
    fn config_deserialises_from_json() {
        let json = r#"{"provider": "openai", "model": "text-embedding-3-small"}"#;
        let config: EmbeddingConfig = serde_json::from_str(json).unwrap();
        assert!(matches!(config, EmbeddingConfig::OpenAi { .. }));
    }

    #[test]
    fn config_disabled_deserialises() {
        let json = r#"{"provider": "disabled"}"#;
        let config: EmbeddingConfig = serde_json::from_str(json).unwrap();
        assert!(matches!(config, EmbeddingConfig::Disabled));
    }

    #[test]
    fn build_passage_concatenates_fields() {
        let memory = Memory {
            id: "test".into(),
            namespace: "global".into(),
            kind: "note".into(),
            title: Some("My Title".into()),
            summary: Some("A summary.".into()),
            content: "Full content here.".into(),
            tags: vec!["rust".into(), "memory".into()],
            source: None,
            source_ref: None,
            confidence: None,
            importance: 3,
            metadata: serde_json::json!({}),
            valid_from: None,
            valid_until: None,
            archived_at: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            last_accessed_at: None,
            access_count: 0,
            knowledge_state: Default::default(),
            superseded_by: None,
            useful: false,
        };

        let passage = build_passage(&memory);
        assert!(passage.contains("My Title"));
        assert!(passage.contains("A summary."));
        assert!(passage.contains("rust, memory"));
        assert!(passage.contains("Full content here."));
    }

    #[test]
    fn a_shared_title_is_not_a_copy_when_the_vectors_disagree() {
        let conn = crate::db::open_in_memory().unwrap();
        // `insert_memory` gives every memory the same title.
        let ios = insert_memory(&conn, "iOS release checklist: bump the build number");
        let android = insert_memory(&conn, "Android release checklist: sign the bundle");
        let untitled_twin = insert_memory(&conn, "A third note filed under the same heading");
        store_embedding(&conn, &ios.id, "test", 2, &[1.0, 0.0]).unwrap();
        store_embedding(&conn, &android.id, "test", 2, &[0.0, 1.0]).unwrap();

        let mut copies = NearCopies::new(0.85);
        assert!(!copies.repeats(&conn, &ios).unwrap());
        assert!(
            !copies.repeats(&conn, &android).unwrap(),
            "same title, unrelated content"
        );
        assert!(
            copies.repeats(&conn, &untitled_twin).unwrap(),
            "with no vector to compare, the title decides"
        );
    }

    #[test]
    fn different_vector_sizes_fall_back_to_title_comparison() {
        let conn = crate::db::open_in_memory().unwrap();
        let first = insert_memory(&conn, "first");
        let second = insert_memory(&conn, "second");
        store_embedding(&conn, &first.id, "test", 2, &[1.0, 0.0]).unwrap();
        store_embedding(&conn, &second.id, "test", 1, &[1.0]).unwrap();

        let mut copies = NearCopies::new(0.85);
        assert!(!copies.repeats(&conn, &first).unwrap());
        assert!(copies.repeats(&conn, &second).unwrap());

        let mut different_title = second.clone();
        different_title.title = Some("Another heading".into());
        assert!(!copies.repeats(&conn, &different_title).unwrap());
    }

    #[test]
    fn an_unreadable_embedding_is_compared_by_title_instead_of_failing() {
        let conn = crate::db::open_in_memory().unwrap();
        let first = insert_memory(&conn, "first");
        let broken = insert_memory(&conn, "second");
        store_embedding(&conn, &first.id, "test", 2, &[1.0, 0.0]).unwrap();
        store_embedding(&conn, &broken.id, "test", 2, &[0.0, 1.0]).unwrap();
        conn.execute(
            "UPDATE memory_embeddings SET embedding = x'010203' WHERE memory_id = ?1",
            params![broken.id],
        )
        .unwrap();

        let mut copies = NearCopies::new(0.85);
        assert!(!copies.repeats(&conn, &first).unwrap());
        assert!(copies.repeats(&conn, &broken).unwrap());
    }
}
