<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from "vue";
import { SButton, SHeading, SSelect } from "@stuntrocket/ui";
import {
  memoryQuality, qualityFeedback,
  type Feedback, type QualityItem, type QualityReport,
} from "@/api/housekeeping";
import RecallChecks from "./RecallChecks.vue";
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
let pendingGap = false;

const fmt = (n: number) => n.toLocaleString("en-GB");
const supportsUnhelpful = computed(() => !!report.value?.weeks?.length);
const ratings = computed(() => ([
  ["useful", "Useful"], ["unhelpful", "Not helpful"], ["incomplete", "Incomplete"],
  ["wrong", "Wrong"], ["stale", "Stale"],
] as const).filter(([key]) => (key !== "unhelpful" || supportsUnhelpful.value)
  && (key !== "incomplete" || report.value?.incomplete != null)));
function ratingsFor(item: QualityItem) {
  return ratings.value.filter(([key]) => !["unhelpful", "incomplete"].includes(key) || item.delivery_id);
}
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
  return data ? data.useful + (data.unhelpful ?? 0) + (data.incomplete ?? 0) + data.wrong + data.stale : 0;
});
const deliveryCount = computed(() => {
  const counts = report.value?.rated_deliveries;
  return counts ? counts.useful + counts.unhelpful + (counts.incomplete ?? 0) + counts.wrong + counts.stale : null;
});
const percentage = new Intl.NumberFormat("en-GB", { style: "percent", maximumFractionDigits: 1 });
function rate(count: number, total: number) {
  return total ? `${percentage.format(count / total)} (${fmt(count)} / ${fmt(total)})` : null;
}
const expanded = ref(false);
const weekStart = new Intl.DateTimeFormat("en-GB", { dateStyle: "medium", timeZone: "UTC" });
const weeks = computed(() => {
  let complete = 0;
  return (report.value?.weeks ?? []).slice(-9).reverse().map(week => {
    const rated = week.useful + week.unhelpful + week.stale + week.wrong + (week.incomplete ?? 0);
    // A delivery can have an agent rating even when a desktop correction wins.
    const agents = week.agent_rated != null && week.agent_useful != null ? {
      coverage: `${fmt(week.agent_rated)} / ${fmt(week.shown)}`,
      useful: week.agent_rated ? `${fmt(week.agent_useful)} / ${fmt(week.agent_rated)}` : "Unknown",
    } : null;
    const split = week.background_shown != null && week.background_repeats != null ? {
      routine: rate(week.background_repeats, week.background_shown),
      other: rate(week.repeats - week.background_repeats, week.shown - week.background_shown),
    } : null;
    if (!week.partial) complete++;
    return {
      ...week,
      rated,
      agents,
      repeatRate: rate(week.repeats, week.shown),
      split,
      date: weekStart.format(new Date(week.start)),
      label: week.partial ? "In progress" : complete === 1 ? "Last full week" : complete === 2 ? "Week before" : "",
      usefulRatio: rated ? `${fmt(week.useful)} / ${fmt(rated)}` : "Unknown",
      coverage: `${fmt(rated)} / ${fmt(week.shown)}`,
      unhelpfulCount: rated ? fmt(week.unhelpful) : "—",
      incompleteCount: week.incomplete == null ? "Unknown" : rated ? fmt(week.incomplete) : "—",
      uncapturedCount: week.uncaptured == null ? "Unknown" : fmt(week.uncaptured),
      staleCount: rated ? fmt(week.stale) : "—",
      wrongCount: rated ? fmt(week.wrong) : "—",
      missedCount: week.missed == null ? "Unknown" : fmt(week.missed),
      perSession: week.sessions ? (week.shown / week.sessions).toLocaleString("en-GB", { maximumFractionDigits: 1 }) : "Unknown",
      tokens: week.measured ? fmt(week.estimated_tokens) : "Unknown",
    };
  });
});
const visibleWeeks = computed(() => expanded.value ? weeks.value : weeks.value.slice(0, 3));
const hasWeeklyData = computed(() => weeks.value.some(w => w.shown || w.missed != null || w.uncaptured != null));
const comparison = computed(() => {
  const full = weeks.value.filter(w => !w.partial);
  if (full.length < 8) return [];
  return [0, 4].map(offset => {
    const period = full.slice(offset, offset + 4);
    const sum = (field: "shown" | "rated" | "useful" | "repeats" | "measured" | "estimated_tokens") =>
      period.reduce((total, week) => total + week[field], 0);
    const shown = sum("shown");
    const rated = sum("rated");
    const measured = sum("measured");
    return {
      label: offset ? "Previous four weeks" : "Last four full weeks",
      start: period[3].date,
      coverage: rate(rated, shown),
      useful: rate(sum("useful"), rated) ?? "No ratings",
      repeats: rate(sum("repeats"), shown),
      tokens: measured ? (sum("estimated_tokens") / measured).toLocaleString("en-GB", { maximumFractionDigits: 1 }) : "Not measured",
      measured,
    };
  });
});
const review = ref<HTMLDetailsElement | null>(null);
const hasUnrated = computed(() => report.value?.recent.some(item => item.shown_at && !item.verdict));

function openReview() {
  if (!review.value) return;
  review.value.open = true;
  const summary = review.value.querySelector("summary");
  summary?.focus({ preventScroll: true });
  summary?.scrollIntoView({ block: "start" });
}

function gapReported() {
  if (saving.value) {
    pendingGap = true;
    return;
  }
  return refresh();
}

async function refresh(warning = "") {
  const current = ++request;
  const scope = workspace.value || null;
  loading.value = true;
  if (report.value?.namespace !== scope) report.value = null;
  error.value = warning;
  try {
    const data = await memoryQuality(scope);
    if (current !== request) return;
    if (data.namespace !== scope || [...data.recent, ...(data.learnt ?? [])].some(item => scope && item.namespace !== scope)) {
      throw new Error("Unexpected workspace");
    }
    report.value = { ...data, learnt: data.learnt ?? [] };
  } catch {
    if (current === request) {
      report.value = null;
      error.value = [warning, "Could not load memory quality. Check the connection and try again."].filter(Boolean).join(" ");
    }
  } finally {
    if (current === request) loading.value = false;
  }
}

async function viewMemory(item: Pick<QualityItem, "id" | "namespace">) {
  const current = request;
  let unavailable = false;
  const opened = await store.openDrawer(item.id, {
    eligibleOnly: true,
    namespace: item.namespace,
    isCurrent: () => current === request,
    onUnavailable: () => { unavailable = true; },
  });
  if (!opened && unavailable && current === request && !saving.value) {
    message.value = "Could not open this memory. It may no longer be available here.";
    await refresh();
  }
}

async function respond(item: QualityItem, verdict: Feedback) {
  if (saving.value || loading.value || !report.value?.recent.includes(item)) return;
  if (verdict !== "mute" && verdict !== "unmute" && !ratingsFor(item).some(([key]) => key === verdict)) return;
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
    // This read includes any gaps confirmed while saving the rating.
    pendingGap = false;
    await refresh();
  } catch {
    if (current === request) {
      if (!pendingGap) report.value = null;
      error.value = pendingGap
        ? "Could not confirm this change. Check the latest rating before trying again."
        : "Could not confirm this change. Refresh to check the latest version before trying again.";
    }
  } finally {
    saving.value = false;
    if (pendingGap) {
      pendingGap = false;
      await refresh(error.value);
    }
  }
}

onMounted(refresh);
watch(workspace, () => { pendingGap = false; message.value = ""; expanded.value = false; void refresh(); });
watch(() => store.drawerOpen, (open, wasOpen) => {
  if (wasOpen && !open && !saving.value) void refresh();
});
onUnmounted(() => { pendingGap = false; request++; });
</script>

<template>
  <section class="quality" :aria-busy="loading || saving" aria-label="Memory quality">
    <header>
      <SHeading :level="2">Recall insights</SHeading>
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
      <div v-if="report.rated_deliveries && deliveryCount !== null" class="ratings">
        <strong>Rated suggestions · {{ fmt(deliveryCount) }} of {{ fmt(report.shown) }}</strong>
        <template v-if="deliveryCount">
          <span v-for="[key, label] in ratings" :key="key">{{ label }} <b>{{ fmt(report.rated_deliveries[key] ?? 0) }}</b></span>
        </template>
        <span v-else>Usefulness is unknown.</span>
      </div>
      <div class="ratings">
        <strong>All feedback submissions · {{ fmt(ratingCount) }}</strong>
        <template v-if="ratingCount">
          <span v-for="[key, label] in ratings" :key="key">{{ label }} <b>{{ fmt(report[key] ?? 0) }}</b></span>
        </template>
        <span v-else>No ratings yet. Usefulness is unknown.</span>
      </div>
      <p class="note"><template v-if="report.rated_deliveries">Each rated suggestion counts once. </template>Submissions include corrections and feedback unrelated to a suggestion.</p>
      <template v-if="report.uncaptured != null">
        <div class="ratings">
          <strong>Confirmed gaps</strong>
          <span>Missed in recall <b>{{ fmt(report.missed ?? 0) }}</b></span>
          <span>Never captured <b>{{ fmt(report.uncaptured) }}</b></span>
        </div>
      </template>
    </template>
    <RecallChecks v-if="workspace" :key="workspace" :namespace="workspace" @reported="gapReported" />
    <p v-else-if="report?.uncaptured != null" class="note">Choose a workspace above to save and run private recall checks.</p>
    <template v-if="report">
      <section class="weekly" aria-label="Weekly recall">
        <header>
          <h3>Weekly recall</h3>
          <SButton v-if="hasUnrated" size="sm" variant="secondary" aria-controls="quality-review" @click="openReview">
            Rate suggestions
          </SButton>
          <SButton v-if="weeks.length > 3 && hasWeeklyData" size="sm" variant="ghost"
            :aria-expanded="expanded" aria-controls="quality-weeks" @click="expanded = !expanded">
            {{ expanded ? "Show latest 3 weeks" : `Show all ${weeks.length} weeks` }}
          </SButton>
        </header>
        <p v-if="!weeks.length" class="note">Weekly history is unavailable on this backend.</p>
        <p v-else-if="!hasWeeklyData" class="note">
          No suggestions have been acknowledged since {{ weeks[weeks.length - 1].date }}. Usefulness is unknown.
        </p>
        <template v-else>
          <div v-if="comparison.length" class="week-table" tabindex="0" role="region" aria-label="Four-week comparison">
            <table aria-label="Completed weeks compared">
              <thead><tr>
                <th scope="col">Period (UTC)</th>
                <th scope="col">Rated / shown</th>
                <th scope="col">Useful / rated</th>
                <th scope="col">Repeats / shown</th>
                <th scope="col">Est. tokens per measured suggestion</th>
              </tr></thead>
              <tbody>
                <tr v-for="period in comparison" :key="period.start">
                  <th scope="row">{{ period.label }}<span>From {{ period.start }}</span></th>
                  <td v-if="!period.coverage" colspan="4">No suggestions acknowledged</td>
                  <template v-else>
                    <td>{{ period.coverage }}</td>
                    <td>{{ period.useful }}</td>
                    <td>{{ period.repeats }}</td>
                    <td>{{ period.tokens }}<span v-if="period.measured">{{ fmt(period.measured) }} measured</span></td>
                  </template>
                </tr>
              </tbody>
            </table>
          </div>
          <p v-else class="note">The four-week comparison needs eight full weeks of history.</p>
          <div class="week-table" tabindex="0" role="region" aria-label="Recall by delivery week">
            <table id="quality-weeks" aria-label="Weekly suggestions and feedback">
              <thead><tr>
                <th scope="col">Week of (UTC)</th>
                <th scope="col">Missed</th>
                <th scope="col">Never captured</th>
                <th scope="col">Useful / rated</th>
                <th scope="col">Rated / shown</th>
                <th scope="col">Not helpful</th>
                <th scope="col">Incomplete</th>
                <th scope="col">Stale</th>
                <th scope="col">Wrong</th>
                <th scope="col">Repeats / shown</th>
                <th scope="col">Shown / session</th>
                <th scope="col">Est. tokens</th>
              </tr></thead>
              <tbody>
                <tr v-for="week in visibleWeeks" :key="week.start">
                  <th scope="row">
                    <time :datetime="week.start">{{ week.date }}</time>
                    <span v-if="week.label">{{ week.label }}</span>
                  </th>
                  <td>{{ week.missedCount }}</td>
                  <td>{{ week.uncapturedCount }}</td>
                  <td v-if="!week.shown" colspan="9">No suggestions acknowledged</td>
                  <template v-else>
                    <td>{{ week.usefulRatio }}<span v-if="week.agents">Agents {{ week.agents.useful }}</span></td>
                    <td>{{ week.coverage }}<span v-if="week.agents">Agents {{ week.agents.coverage }}</span></td>
                    <td>{{ week.unhelpfulCount }}</td>
                    <td>{{ week.incompleteCount }}</td>
                    <td>{{ week.staleCount }}</td>
                    <td>{{ week.wrongCount }}</td>
                    <td>
                      {{ week.repeatRate }}
                      <span v-if="week.split?.routine">Routine {{ week.split.routine }}</span>
                      <span v-if="week.split?.other">Other {{ week.split.other }}</span>
                    </td>
                    <td>{{ week.perSession }}<span>{{ fmt(week.sessions) }} {{ week.sessions === 1 ? "session" : "sessions" }}</span></td>
                    <td>{{ week.tokens }}<span>{{ fmt(week.measured) }} of {{ fmt(week.shown) }} measured</span></td>
                  </template>
                </tr>
              </tbody>
            </table>
          </div>
          <p class="note">Missed means the source existed but Clio didn’t show it. Never captured means the information was never recorded. Both require a report, even in sessions with no suggestions.</p>
          <p class="note">A dash means no ratings. Usefulness is unknown for unrated suggestions. Desktop ratings tied to a delivery count for up to 30 days. Agent ratings and other matching feedback count for seven days. Recent weeks can still change.</p>
          <details class="note">
            <summary>How weekly figures work</summary>
            <p>Weeks start on Monday at midnight UTC. Each acknowledged suggestion counts once in the week it was shown. We use the latest qualifying desktop rating when available. Otherwise we use the receiving agent’s rating.</p>
            <p v-if="weeks.some(w => w.agents)">Agent coverage counts every suggestion an agent rated, even if a person later changed the verdict. The Agents figures show the agent’s judgement. Each suggestion counts once in the overall figures.</p>
            <p v-if="weeks.some(w => w.split)">Routine includes decisions, ordinary constraints, waiting items, dormant tasks and project session reminders. Other includes task matches, protected reminders and items with unknown priority. Each repeat rate uses the number shown in that group.</p>
            <p>Repeats count further showings of the same version within a week. Per-session figures include only sessions with suggestions. Token estimates cover measured suggestions only.</p>
          </details>
        </template>
      </section>
      <div class="snapshot">
        <strong>Current checks</strong>
        <span>Overdue follow-ups <b>{{ fmt(report.overdue) }}</b></span>
        <span>Conflicts <b>{{ fmt(report.conflicts) }}</b></span>
        <span>Exact duplicate copies <b>{{ fmt(report.duplicates) }}</b></span>
      </div>
      <p class="note">{{ report.working_memory
        ? `Each project keeps up to ${report.cap} ordinary memories in routine recall, plus protected items. Search still reaches long-term storage.`
        : "The project working memory cap is off." }}</p>
      <details class="learnt">
        <summary>What Clio learnt ({{ report.learnt.length }})</summary>
        <p class="note">Up to 12 recent session captures. Open a memory to read the evidence, change its type or adjust its importance.</p>
        <p v-if="!report.learnt.length">No recent captures to show here.</p>
        <article v-for="item in report.learnt" :key="item.id">
          <button class="title" type="button" :disabled="loading || saving" @click="viewMemory(item)">{{ item.title }}</button>
          <p>{{ item.kind }} · Importance {{ item.importance }}/5 · {{ item.reason }}</p>
          <p class="note">{{ item.namespace }} · {{ item.source }} ·
            <time :datetime="item.created_at" :title="memoryTimestamp(item.created_at)">{{ memoryDate(item.created_at) }}</time>
          </p>
        </article>
      </details>
      <details v-if="report.recent.length" id="quality-review" ref="review">
        <summary>Review recent and muted suggestions ({{ report.recent.length }})</summary>
        <p class="note">Open a memory to check its source. Ratings apply to this version.
          <template v-if="supportsUnhelpful && report.recent.some(item => item.delivery_id)">Choose “Not helpful” for accurate information that didn’t help with this task. It leaves existing warnings in place.</template>
          <template v-if="report.incomplete != null">Choose “Incomplete” when Clio found the right source but left the answer out of the excerpt.</template>
          Wrong or stale ratings keep it out of automatic task matches. Muting lasts across edits until you undo it. Search and explicit reminders stay available.</p>
        <article v-for="item in report.recent" :key="item.id">
          <button type="button" class="title" :disabled="loading || saving" @click="viewMemory(item)">{{ item.title || "Untitled memory" }}</button>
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
            <button v-for="[key, label] in ratingsFor(item)" :key="key" type="button"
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
.weekly { margin-top: var(--space-4); }
.weekly h3 { font-weight: 600; }
.weekly details, .weekly details p { margin-top: var(--space-1); }
.week-table { overflow-x: auto; margin-top: var(--space-2); }
.week-table:focus-visible { outline: 2px solid var(--color-accent); }
table { width: 100%; font-size: 13px; font-variant-numeric: tabular-nums; }
th, td { text-align: right; padding: var(--space-2); border-bottom: 1px solid var(--glass-border); }
th:first-child, td[colspan] { text-align: left; padding-left: 0; }
th:last-child, td:last-child { padding-right: 0; }
th { font-weight: 600; overflow-wrap: normal; }
tbody { white-space: nowrap; }
tbody span { display: block; color: var(--color-text-secondary); font-weight: 400; }
summary, button { cursor: pointer; }
summary { scroll-margin-top: 52px; }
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
