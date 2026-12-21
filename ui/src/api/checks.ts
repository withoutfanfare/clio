import { invoke } from "@tauri-apps/api/core";

export interface RecallCheck {
  namespace: string;
  question: string;
  expected: string;
}

export interface SavedCheck {
  id: string;
  check: RecallCheck;
}

interface Source {
  memory_id: string;
  title: string;
  updated_at: string;
}

export type CheckResult =
  | { outcome: "present" | "incomplete"; position: number; source: Source }
  | { outcome: "missed"; position: null; source: Source }
  | { outcome: "not_found"; position: null; source: null };

export function listChecks(namespace: string): Promise<SavedCheck[]> {
  return invoke("cmd_recall_checks", { namespace });
}

export function saveCheck(check: RecallCheck): Promise<SavedCheck> {
  return invoke("cmd_save_recall_check", { check });
}

export function removeCheck(namespace: string, id: string): Promise<void> {
  return invoke("cmd_remove_recall_check", { namespace, id });
}

export function runCheck(check: RecallCheck): Promise<CheckResult> {
  return invoke("cmd_run_recall_check", { check });
}

export function reportGap(row: SavedCheck, result: CheckResult): Promise<boolean> {
  if (result.outcome !== "not_found" && result.outcome !== "missed") return Promise.resolve(false);
  const common = { check_id: row.id, namespace: row.check.namespace };
  const gap = result.outcome === "missed"
    ? { ...common, kind: "missed", memory_id: result.source.memory_id, updated_at: result.source.updated_at }
    : { ...common, kind: "uncaptured" };
  return invoke("cmd_report_gap", { gap });
}
