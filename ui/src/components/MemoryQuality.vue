<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from "vue";
import { SButton, SHeading, SSelect } from "@stuntrocket/ui";
import {
  memoryQuality, qualityFeedback,
  type Feedback, type QualityItem, type QualityReport,
} from "@/api/housekeeping";
import { useMemoryStore } from "@/stores/memories";
import { memoryDate, memoryTimestamp } from "@/utils/memoryPresentation";

const store = useMemoryStore();
const workspace = ref(store.selectedNamespace ?? "");
const report = shallowRef<QualityReport | null>(null);
const loading = ref(false);
const saving = ref(false);
const message = ref("");
const error = ref("");
let request = 0;

const fmt = (n: number) => n.toLocaleString("en-GB");
const ratings = { useful: "Useful", wrong: "Wrong", stale: "Stale" } as const;
const reasons: Record<string, string> = {
  "Relevant knowledge": "Matched the task by wording or meaning",
  "Recent decisions": "A recent decision in this workspace",
  "Active constraints": "A standing constraint for the session",
  reminder_due: "A reminder was due",
  overdue: "The follow-up was overdue",
  waiting: "Waiting for a response",
  dormant: "The follow-up had been inactive",
  project_session: "A reminder was requested for the next project session",
};
const ratingCount = computed(() => {
  const data = report.value;
  return data ? data.useful + data.wrong + data.stale : 0;
});

async function refresh() {
  const current = ++request;
  const scope = workspace.value || null;
  loading.value = true;
  if (report.value?.namespace !== scope) report.value = null;
  error.value = "";
  try {
    const data = await memoryQuality(scope);
    if (current !== request) return;
    if (data.namespace !== scope || data.recent.some(item => scope && item.namespace !== scope)) {
      throw new Error("Unexpected workspace");
    }
    report.value = data;
  } catch {
    if (current === request) {
      report.value = null;
      error.value = "Could not load memory quality. Check the connection and try again.";
    }
  } finally {
    if (current === request) loading.value = false;
  }
}

function viewMemory(item: QualityItem) {
  const current = request;
  return store.openDrawer(item.id, {
    eligibleOnly: true,
    namespace: item.namespace,
    isCurrent: () => current === request,
  });
}

async function respond(item: QualityItem, verdict: Feedback) {
  if (saving.value || loading.value || !report.value?.recent.includes(item)) return;
  const current = request;
  saving.value = true;
  message.value = "";
  error.value = "";
  try {
    const saved = await qualityFeedback(item, verdict);
    if (current !== request) return;
    if (!saved) throw new Error("Feedback unconfirmed");
    message.value = verdict === "mute" ? "Automatic suggestions muted."
      : verdict === "unmute" ? "Automatic suggestions allowed." : "Rating saved.";
    await refresh();
  } catch {
    if (current === request) {
      report.value = null;
      error.value = "Could not confirm this change. Refresh to check the latest version before trying again.";
    }
  } finally {
    saving.value = false;
  }
}

onMounted(refresh);
watch(workspace, () => { message.value = ""; void refresh(); });
onUnmounted(() => { request++; });
</script>

<template>
  <section class="quality" :aria-busy="loading || saving" aria-label="Memory quality">
    <header>
      <SHeading :level="2">Memory quality</SHeading>
      <SSelect v-model="workspace" size="sm" aria-label="Quality by workspace" :disabled="saving">
        <option value="">All workspaces</option>
        <option v-for="name in store.allNamespaces" :key="name" :value="name">{{ name }}</option>
      </SSelect>
      <SButton variant="secondary" size="sm" :disabled="loading || saving" @click="message = ''; refresh()">
        {{ loading ? "Loading…" : error ? "Retry" : "Refresh quality" }}
      </SButton>
    </header>
    <p v-if="message" role="status">{{ message }}</p>
    <p v-if="error" role="alert">{{ error }}</p>
    <template v-if="report">
      <p class="note">Last {{ report.days }} days · Updated
        <time :datetime="report.generated_at" :title="memoryTimestamp(report.generated_at)">
          {{ new Date(report.generated_at).toLocaleString("en-GB", { dateStyle: "medium", timeStyle: "short" }) }}
        </time>
      </p>
      <dl class="metrics">
        <div><dt>Suggestions shown</dt><dd>{{ fmt(report.shown) }}</dd></div>
        <div><dt>Sessions with suggestions</dt><dd>{{ fmt(report.sessions) }}</dd></div>
        <div><dt>Unchanged repeats</dt><dd>{{ fmt(report.repeats) }}</dd></div>
        <div>
          <dt>Estimated tokens</dt>
          <dd>{{ report.measured ? fmt(report.estimated_tokens) : "Unknown" }}</dd>
          <span v-if="report.measured < report.shown" class="note">{{ fmt(report.measured) }} of {{ fmt(report.shown) }} measured</span>
        </div>
      </dl>
      <div class="ratings">
        <strong>Explicit ratings</strong>
        <template v-if="ratingCount">
          <span v-for="(label, key) in ratings" :key="key">{{ label }} <b>{{ fmt(report[key]) }}</b></span>
        </template>
        <span v-else>No ratings yet. Usefulness is unknown.</span>
      </div>
      <p class="note">Ratings count feedback from people and agents, including revised ratings. Repeats count further showings of the same version.</p>
      <div class="snapshot">
        <strong>Current checks</strong>
        <span>Overdue follow-ups <b>{{ fmt(report.overdue) }}</b></span>
        <span>Conflicts <b>{{ fmt(report.conflicts) }}</b></span>
        <span>Exact duplicate copies <b>{{ fmt(report.duplicates) }}</b></span>
      </div>
      <p class="note">{{ report.working_memory
        ? `Each project keeps up to ${report.cap} ordinary memories in routine recall, plus protected items. Search still reaches long-term storage.`
        : "The project working memory cap is off." }}</p>
      <details v-if="report.recent.length">
        <summary>Review recent and muted suggestions ({{ report.recent.length }})</summary>
        <p class="note">Open a memory to check its source. Ratings apply to this version. Wrong or stale ratings keep it out of automatic task matches. Muting lasts across edits until you undo it. Search and explicit reminders stay available.</p>
        <article v-for="item in report.recent" :key="item.id">
          <button type="button" class="title" @click="viewMemory(item)">{{ item.title || "Untitled memory" }}</button>
          <span v-if="item.muted" class="note"> · Muted</span>
          <p class="note">
            {{ item.namespace }} · {{ item.source || "Unknown source" }} ·
            <template v-if="item.shown_at">
              Shown <time :datetime="item.shown_at" :title="memoryTimestamp(item.shown_at)">{{ memoryDate(item.shown_at) }}</time>
            </template>
            <template v-else>No recent delivery</template>
            · Updated <time :datetime="item.updated_at" :title="memoryTimestamp(item.updated_at)">{{ memoryDate(item.updated_at) }}</time>
          </p>
          <p v-if="item.reason">{{ reasons[item.reason] ?? item.reason }}</p>
          <div class="actions" role="group" :aria-label="`Feedback for ${item.title || item.id}`">
            <button v-for="(label, key) in ratings" :key="key" type="button"
              :aria-pressed="item.verdict === key" :disabled="loading || saving || item.verdict === key"
              @click="respond(item, key)">{{ label }}</button>
            <SButton variant="secondary" size="sm" :disabled="loading || saving" @click="respond(item, item.muted ? 'unmute' : 'mute')">
              {{ item.muted ? "Unmute suggestions" : "Don’t suggest automatically" }}
            </SButton>
          </div>
        </article>
      </details>
      <p v-else class="note">No recent or muted suggestions to review.</p>
    </template>
  </section>
</template>

<style scoped>
.quality { margin-block: var(--space-5); }
header, .ratings, .snapshot, .actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2) var(--space-4);
}
header > :first-child { margin-right: auto; }
header > :nth-child(2) { max-width: min(100%, 280px); min-width: 0; }
.note, dt { color: var(--color-text-secondary); font-size: 13px; }
.note, [role="alert"], [role="status"] { margin-top: var(--space-2); }
[role="alert"] { color: var(--color-warning); }
.metrics {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 170px), 1fr));
  gap: var(--space-3);
  margin-block: var(--space-4);
  padding-block: var(--space-3);
  border-block: 1px solid var(--glass-border);
}
dd, b { font-variant-numeric: tabular-nums; font-weight: 600; }
dd { font-size: 22px; }
.snapshot, details { margin-top: var(--space-4); }
summary, button { cursor: pointer; }
summary, .title { font-weight: 600; }
article { border-top: 1px solid var(--glass-border); margin-top: var(--space-3); padding-block: var(--space-3); }
.title { background: transparent; text-align: left; color: var(--color-text-primary); }
.title:hover, summary:hover { text-decoration: underline; }
.actions { gap: var(--space-2); margin-top: var(--space-2); }
.actions [aria-pressed] { background: transparent; color: var(--color-text-secondary); font-size: 13px; padding: 6px 9px; border-radius: var(--radius-md); }
.actions [aria-pressed="true"] { background: var(--color-accent-subtle); color: var(--color-text-primary); font-weight: 600; }
.actions [aria-pressed="false"]:hover { background: var(--colour-surface-overlay); }
button:disabled { cursor: default; }
:is(button, summary):focus-visible { outline: 2px solid var(--color-accent); outline-offset: 2px; }
</style>
