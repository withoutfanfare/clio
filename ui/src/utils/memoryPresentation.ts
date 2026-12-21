import { computed, ref, watchSyncEffect } from "vue";

export function memoryDate(iso: string, now = new Date()): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "Unknown date";
  return date.toLocaleDateString("en-GB", {
    day: "numeric", month: "short",
    ...(date.getFullYear() !== now.getFullYear() ? { year: "numeric" as const } : {}),
  });
}

export function memoryTimestamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString("en-GB", { dateStyle: "full", timeStyle: "long" });
}

export function memoryExcerpt(content: string, query: string, length = 180): string {
  const text = content.replace(/\s+/g, " ").trim();
  const terms = query.toLocaleLowerCase().split(/\s+/).filter(Boolean);
  const lower = text.toLocaleLowerCase();
  const matches = terms.map(term => lower.indexOf(term)).filter(index => index >= 0);
  const match = matches.length ? Math.min(...matches) : 0;
  const start = Math.max(0, match - 45);
  const excerpt = text.slice(start, start + length);
  return `${start > 0 ? "…" : ""}${excerpt}${start + length < text.length ? "…" : ""}`;
}

export function useKnowledgeWarning(memory: () => { knowledge_state?: string; valid_from?: string | null } | null | undefined) {
  const now = ref(Date.now());
  watchSyncEffect(onCleanup => {
    const start = Date.parse(memory()?.valid_from ?? "");
    let timer: ReturnType<typeof setTimeout>;
    function update() {
      const time = Date.now();
      now.value = time;
      if (start > time) timer = setTimeout(update, Math.min(start - time, 2_147_483_647));
    }
    update();
    onCleanup(() => clearTimeout(timer));
  });
  return computed(() => knowledgeWarning(memory()?.knowledge_state, memory()?.valid_from, now.value));
}

export function knowledgeWarning(state?: string, validFrom?: string | null, now = Date.now()) {
  const effective = validFrom && Date.parse(validFrom) > now
    ? `Effective from ${memoryTimestamp(validFrom)}.` : "";
  switch (state) {
    case "disputed": return `Disputed. Check the conflicting evidence before relying on this. ${effective}`.trimEnd();
    case "needs_verification": return `Needs verification. ${effective || "Check the original source."}`;
    case "superseded": return "Superseded. For historical reference only.";
    default: return effective;
  }
}
