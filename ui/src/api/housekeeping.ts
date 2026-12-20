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

export type Rating = "useful" | "wrong" | "stale";
export type Feedback = Rating | "mute" | "unmute";

export interface QualityItem {
  id: string;
  namespace: string;
  title: string;
  reason: string;
  source: string | null;
  shown_at: string | null;
  updated_at: string;
  muted: boolean;
  verdict: Rating | null;
}

export interface QualityReport {
  namespace: string | null;
  generated_at: string;
  days: number;
  working_memory: boolean;
  cap: number;
  sessions: number;
  shown: number;
  repeats: number;
  measured: number;
  estimated_tokens: number;
  useful: number;
  wrong: number;
  stale: number;
  overdue: number;
  conflicts: number;
  duplicates: number;
  recent: QualityItem[];
}

export function memoryQuality(namespace: string | null): Promise<QualityReport> {
  return invoke("cmd_memory_quality", { namespace });
}

export function qualityFeedback(item: QualityItem, verdict: Feedback): Promise<boolean> {
  return invoke("cmd_quality_feedback", { memoryId: item.id, updatedAt: item.updated_at, verdict });
}
