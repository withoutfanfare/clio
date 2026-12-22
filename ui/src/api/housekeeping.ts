import { invoke } from "@tauri-apps/api/core";

export interface Finding {
  category: "duplicate" | "repository" | "workflow" | "contradiction" | "supersession" | "follow_up" | "revalidation";
  namespace: string;
  reason: string;
  proposal: string;
  advice?: string;
  records: {
    id: string;
    title: string;
    excerpt: string;
    source: string;
    kind: string;
    updated_at: string;
    open: boolean;
    importance: number;
  }[];
}

export interface HealthReport {
  generated_at: string;
  cadence: string;
  scanned: number;
  namespaces: number;
  warnings: string[];
  findings: Finding[];
}

export function memoryHealth(): Promise<HealthReport | null> {
  return invoke("cmd_memory_health");
}

export type Rating = "useful" | "unhelpful" | "wrong" | "stale" | "incomplete";
export type Feedback = Rating | "mute" | "unmute";

export interface QualityItem {
  id: string;
  namespace: string;
  title: string;
  reason: string;
  source: string | null;
  shown_at: string | null;
  delivery_id?: string | null;
  updated_at: string;
  muted: boolean;
  verdict: Rating | null;
}

interface QualityCounts {
  sessions: number;
  shown: number;
  repeats: number;
  measured: number;
  estimated_tokens: number;
  useful: number;
  wrong: number;
  stale: number;
  incomplete?: number;
  missed?: number | null;
  uncaptured?: number | null;
}

export interface QualityWeek extends QualityCounts {
  start: string;
  partial: boolean;
  unhelpful: number;
  agent_rated?: number | null;
  agent_useful?: number | null;
  background_shown?: number | null;
  background_repeats?: number | null;
}

export interface QualityReport extends QualityCounts {
  namespace: string | null;
  generated_at: string;
  days: number;
  working_memory: boolean;
  cap: number;
  unhelpful?: number;
  rated_deliveries?: Record<Rating, number> | null;
  weeks?: QualityWeek[];
  overdue: number;
  conflicts: number;
  duplicates: number;
  recent: QualityItem[];
  learnt: {
    id: string;
    namespace: string;
    title: string;
    kind: string;
    importance: number;
    source: string;
    created_at: string;
    reason: string;
  }[];
}

export function memoryQuality(namespace: string | null): Promise<QualityReport> {
  return invoke("cmd_memory_quality", { namespace });
}

export function qualityFeedback(item: QualityItem, verdict: Feedback): Promise<boolean> {
  const rating = verdict !== "mute" && verdict !== "unmute";
  return invoke("cmd_quality_feedback", {
    memoryId: item.id, updatedAt: item.updated_at, verdict,
    ...(rating && item.delivery_id ? { deliveryId: item.delivery_id } : {}),
  });
}
