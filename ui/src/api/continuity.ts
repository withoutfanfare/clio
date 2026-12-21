import { invoke } from "@tauri-apps/api/core";
import type { RememberInput } from "./types";

interface ProjectItem {
  id: string;
  title: string;
  detail: string;
  at: string;
  kind: string;
}

export interface CommitmentReview {
  memory_id: string;
  title: string;
  evidence_id: string;
  evidence: string;
  remaining: string | null;
  revision: string;
}

export interface ContinuityReport {
  namespace: string;
  generated_at: string;
  since: string | null;
  next_step?: string | null;
  changes: ProjectItem[];
  reviews: CommitmentReview[];
  open: ProjectItem[];
  fact_keys: string[];
  facts: {
    key: string;
    status: "supported" | "conflicting" | "insufficient";
    current: string | null;
    observations: (ProjectItem & { value?: string | null; source?: string | null; undated?: boolean })[];
  } | null;
}

export interface LocalReliability {
  backup: string | null;
  capture: string | null;
}

export type ReviewAction = "resolve" | "partial" | "keep";

export function continuity(namespace: string, factKey?: string): Promise<ContinuityReport> {
  return invoke("cmd_continuity", { namespace, ...(factKey ? { factKey } : {}) });
}

export interface ReadingPreview extends RememberInput {
  namespace: string;
  kind: "fact";
  source_ref: string;
  metadata: { fact_key: string; value: string; observed_at: string; evidence: "observation" };
  upsert: false;
}

export function prepareReading(namespace: string, factKey: string, value: string, source: string, observedAt: string | null): Promise<ReadingPreview> {
  return invoke("cmd_prepare_reading", { namespace, factKey, value, source, observedAt });
}

export function reviewCommitment(namespace: string, review: CommitmentReview, action: ReviewAction, remaining: string | null): Promise<boolean> {
  return invoke("cmd_review_commitment", {
    namespace, memoryId: review.memory_id, evidenceId: review.evidence_id,
    revision: review.revision, action, remaining,
  });
}

export function localReliability(): Promise<LocalReliability> {
  return invoke("cmd_local_reliability");
}
