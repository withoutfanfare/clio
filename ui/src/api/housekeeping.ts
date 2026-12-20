import { invoke } from "@tauri-apps/api/core";

export interface Finding {
  category: "duplicate" | "repository" | "workflow" | "contradiction" | "supersession" | "follow_up";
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
