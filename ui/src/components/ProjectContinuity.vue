<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from "vue";
import { SButton, SHeading, SSelect, STextarea } from "@stuntrocket/ui";
import {
  continuity, localReliability, reviewCommitment,
  type CommitmentReview, type ContinuityReport, type LocalReliability, type ReviewAction,
} from "@/api/continuity";
import { useMemoryStore } from "@/stores/memories";
import { memoryDate, memoryTimestamp } from "@/utils/memoryPresentation";
import RecordReading from "./RecordReading.vue";

const store = useMemoryStore();
const isProject = (name: string) => /^project:\S/.test(name);
const projects = computed(() => store.allNamespaces.filter(isProject));
const workspace = ref(store.selectedNamespace && isProject(store.selectedNamespace) ? store.selectedNamespace : "");
const report = shallowRef<ContinuityReport | null>(null);
const local = shallowRef<LocalReliability | null>(null);
const checking = ref(false);
const loading = ref(false);
const saving = ref(false);
const error = ref("");
const message = ref("");
const pending = shallowRef<{ review: CommitmentReview; action: ReviewAction } | null>(null);
const remaining = ref("");
const remainingLength = computed(() => [...remaining.value.trim()].length);
const validRemaining = computed(() => remainingLength.value > 0 && remainingLength.value <= 400
  && !/\p{Cc}/u.test(remaining.value.trim()));
const sections = [["open", "Open commitments"], ["changes", "What changed"]] as const;
const confirmations = { partial: "Save next step", resolve: "Confirm completion", keep: "Keep commitment open" };
const showAll = ref(false);
const factKey = ref("");
const history = ref(false);
const recording = ref(false);
const locked = computed(() => saving.value || !!pending.value || recording.value);
const facts = computed(() => report.value?.facts);
const readings = computed(() => facts.value?.observations.filter(item =>
  history.value || !facts.value?.current || item.id === facts.value.current,
) ?? []);
let request = 0;

const connection = computed(() => {
  if (store.connectionStatusError) return "Unavailable";
  const status = store.connectionStatus;
  if (!status) return "Checking…";
  return `${status.backend === "remote" ? "Remote" : "Local"} · ${status.connected ? "Connected" : "Disconnected"}`;
});

async function checkLocal() {
  if (checking.value) return;
  checking.value = true;
  try { local.value = await localReliability(); }
  catch { local.value = null; }
  finally { checking.value = false; }
}

function cancel() {
  pending.value = null;
  remaining.value = "";
}

async function loadProject(notice = "", keepPicker = false) {
  const current = ++request;
  const namespace = workspace.value;
  cancel();
  // Leave the selector and any unconfirmed preview mounted. A previous
  // reading must never appear under the newly selected key.
  report.value = keepPicker && report.value?.namespace === namespace
    ? { ...report.value, facts: null } : null;
  if (!keepPicker) showAll.value = false;
  error.value = "";
  message.value = notice;
  loading.value = isProject(namespace);
  if (!loading.value) return;
  try {
    const data = await continuity(namespace, factKey.value || undefined);
    if (current !== request) return;
    if (data.namespace !== namespace || (factKey.value && data.facts?.key !== factKey.value)) {
      throw new Error("Unexpected project or fact");
    }
    report.value = { ...data, fact_keys: data.fact_keys ?? [] };
  } catch {
    if (current === request) error.value = "Could not load this project. Check the connection and refresh.";
  } finally {
    if (current === request) loading.value = false;
  }
}

function chooseFact(key: string | number) {
  if (locked.value || (key && !report.value?.fact_keys.includes(String(key)))) return;
  factKey.value = String(key);
  history.value = false;
  return loadProject("", true);
}

function startReading() {
  if (loading.value || locked.value || report.value?.namespace !== workspace.value) return;
  message.value = "";
  recording.value = true;
}

function closeReading() {
  recording.value = false;
  if (report.value && !report.value.fact_keys.includes(factKey.value) && !facts.value?.observations.length) {
    factKey.value = "";
    report.value = { ...report.value, facts: null };
  }
}

async function recorded(namespace: string, key: string, id: string | null) {
  if (!recording.value || namespace !== workspace.value || report.value?.namespace !== namespace) return;
  recording.value = !id;
  factKey.value = key;
  history.value = true;
  await loadProject(id ? "Reading saved." : "", true);
  if (id && workspace.value === namespace && facts.value?.current === id) history.value = false;
}

function openReading(id: string) {
  if (locked.value || !readings.value.some(r => r.id === id)) return;
  const current = request;
  return store.openDrawer(id, {
    eligibleOnly: true,
    namespace: workspace.value,
    isCurrent: () => current === request && !locked.value,
    onUnavailable: () => void loadProject("This reading is now historical or unavailable. Check the latest evidence."),
  });
}

function choose(review: CommitmentReview, action: ReviewAction) {
  if (loading.value || locked.value || !report.value?.reviews.includes(review)) return;
  pending.value = { review, action };
}

function openSource(review: CommitmentReview, source: "memory_id" | "evidence_id") {
  if (loading.value || locked.value || !report.value?.reviews.includes(review)) return;
  const current = request;
  return store.openDrawer(review[source], {
    eligibleOnly: true,
    namespace: workspace.value,
    isCurrent: () => current === request && !locked.value,
    onUnavailable: () => void loadProject("This source is no longer available here. Check the latest evidence."),
  });
}

async function confirm() {
  if (!pending.value || saving.value) return;
  const { review, action } = pending.value;
  if (report.value?.namespace !== workspace.value || !report.value.reviews.includes(review)) return;
  if (action === "partial" && !validRemaining.value) return;
  const current = request;
  saving.value = true;
  try {
    const saved = await reviewCommitment(workspace.value, review, action, action === "partial" ? remaining.value.trim() : null);
    if (current !== request) return;
    await loadProject(!saved ? "Already reviewed." : action === "resolve" ? "Commitment completed."
      : action === "partial" ? "Next step saved. The commitment is still open." : "Commitment kept open.");
  } catch {
    if (current === request) {
      cancel();
      report.value = null;
      error.value = "Could not confirm this change. Refresh to check the latest evidence before deciding again.";
    }
  } finally {
    saving.value = false;
  }
}

function refresh(reloadProjects = false) {
  if (locked.value) return;
  if (reloadProjects && !projects.value.length) void store.fetchNamespaces();
  void checkLocal();
  void loadProject();
}

watch(workspace, () => {
  recording.value = false;
  factKey.value = "";
  history.value = false;
  void loadProject();
}, { flush: "sync" });
watch(() => store.selectedNamespace, ns => { workspace.value = ns && isProject(ns) ? ns : ""; });
onMounted(() => {
  refresh();
  window.addEventListener("focus", checkLocal);
});
onUnmounted(() => {
  request++;
  window.removeEventListener("focus", checkLocal);
});
</script>

<template>
  <section class="continuity" aria-label="Project review" :aria-busy="loading || saving">
    <header>
      <SHeading :level="2">Project review</SHeading>
      <SSelect v-model="workspace" size="sm" aria-label="Project to review" :disabled="locked">
        <option value="">Choose a project</option>
        <option v-for="name in projects" :key="name" :value="name">{{ name }}</option>
      </SSelect>
      <SButton variant="secondary" size="sm" :disabled="checking || loading || locked" @click="refresh(true)">
        {{ checking || loading ? "Checking…" : "Refresh" }}
      </SButton>
    </header>
    <dl class="checks">
      <div><dt>Connection</dt><dd>{{ connection }}</dd></div>
      <div><dt>Backup on this Mac</dt><dd>{{ checking ? "Checking…" : local?.backup || "Unknown" }}</dd></div>
      <div><dt>Capture on this Mac</dt><dd>{{ checking ? "Checking…" : local?.capture || "Unknown" }}</dd></div>
    </dl>
    <p v-if="!workspace" class="note">Choose a project to check commitments, next steps and recent changes.</p>
    <p v-if="message" role="status">{{ message }}</p>
    <p v-if="error" role="alert">{{ error }}</p>
    <template v-if="report">
      <p class="note">
        {{ report.namespace }} · Checked <time :datetime="report.generated_at" :title="memoryTimestamp(report.generated_at)">
          {{ new Date(report.generated_at).toLocaleString("en-GB", { dateStyle: "medium", timeStyle: "short" }) }}
        </time>
      </p>
      <p v-if="report.next_step"><strong>Next step</strong> · {{ report.next_step }}</p>
      <h3 v-if="report.reviews.length">Commitments to review ({{ report.reviews.length }})</h3>
      <p v-else>No commitments need review.</p>
      <article v-for="review in showAll ? report.reviews : report.reviews.slice(0, 1)" :key="review.memory_id">
        <p><strong>{{ review.title }}</strong> <button class="source" :disabled="locked || loading" @click="openSource(review, 'memory_id')">Open commitment</button></p>
        <p>Evidence · {{ review.evidence }} <button class="source" :disabled="locked || loading" @click="openSource(review, 'evidence_id')">Open evidence</button></p>
        <p v-if="review.remaining">Possible remaining step · {{ review.remaining }}</p>
        <template v-if="pending?.review === review">
          <label v-if="pending.action === 'partial'">
            What still needs doing? ({{ remainingLength }}/400)
            <STextarea v-model="remaining" :rows="2" :disabled="saving" />
            <span class="note">Use one line without links or private details.</span>
          </label>
          <p v-else-if="pending.action === 'resolve'">Does this evidence cover the whole commitment? Completion closes the follow-up and archives any associated task.</p>
          <p v-else>Mark this evidence as reviewed and leave the commitment unchanged?</p>
          <div class="actions">
            <SButton size="sm" :disabled="saving || (pending.action === 'partial' && !validRemaining)" @click="confirm">
              {{ saving ? "Saving…" : confirmations[pending.action] }}
            </SButton>
            <SButton size="sm" variant="ghost" :disabled="saving" @click="cancel">Cancel</SButton>
          </div>
        </template>
        <div v-else class="actions" role="group" :aria-label="`Review ${review.title}`">
          <SButton size="sm" variant="secondary" :disabled="locked || loading" @click="choose(review, 'keep')">Keep open</SButton>
          <SButton size="sm" variant="secondary" :disabled="locked || loading" @click="choose(review, 'partial')">Partly done</SButton>
          <SButton size="sm" variant="secondary" :disabled="locked || loading" @click="choose(review, 'resolve')">Mark complete</SButton>
        </div>
      </article>
      <SButton v-if="report.reviews.length > 1" size="sm" variant="ghost" :aria-expanded="showAll"
        :disabled="locked" @click="showAll = !showAll">
        {{ showAll ? "Show first commitment" : `Show all ${report.reviews.length} commitments to review` }}
      </SButton>
      <section class="facts" aria-label="Changing facts">
        <header>
          <h3>Changing facts</h3>
          <SButton v-if="!recording" size="sm" variant="secondary" :disabled="locked || loading" @click="startReading">
            {{ factKey ? "Record new value" : "Track a fact" }}
          </SButton>
        </header>
        <p v-if="!report.fact_keys.length && !facts" class="note">No dated facts recorded yet for this project.</p>
        <div v-else class="actions">
          <SSelect :model-value="factKey" size="sm" aria-label="Fact to inspect" :disabled="locked"
            @update:model-value="chooseFact">
            <option value="">Choose a recent fact</option>
            <option v-for="key in report.fact_keys" :key="key" :value="key">{{ key }}</option>
          </SSelect>
          <template v-if="facts">
            <SButton size="sm" variant="secondary" :disabled="locked" :aria-pressed="!history" @click="history = false">Current</SButton>
            <SButton size="sm" variant="secondary" :disabled="locked" :aria-pressed="history" @click="history = true">History</SButton>
          </template>
        </div>
        <RecordReading v-if="recording" :key="workspace" :namespace="workspace" :fact-key="factKey"
          :history="facts" :loading="loading" @cancel="closeReading" @recorded="recorded" @reload="loadProject('', true)" />
        <p v-if="loading && !recording" class="note" role="status">Loading readings…</p>
        <template v-if="facts">
          <p v-if="facts.status === 'conflicting'" role="alert">The evidence disagrees. Review the sources before using a value.</p>
          <p v-else-if="!facts.current" class="note">There is no reliable current value.</p>
          <article v-for="item in readings" :key="item.id">
            <strong>{{ item.value || item.title }}</strong>
            <span v-if="facts.current === item.id" class="current"> · Current</span>
            <p>{{ item.detail }}</p>
            <p class="note">{{ item.kind }}<template v-if="item.source"> · {{ item.source }}</template>
              · <span v-if="item.undated">Time unknown</span>
              <time v-else :datetime="item.at">{{ memoryTimestamp(item.at) }}</time>
              <button class="source" :disabled="locked" @click="openReading(item.id)">Open source</button>
            </p>
          </article>
        </template>
      </section>
      <div class="overview">
        <div v-for="[key, title] in sections" :key="key">
          <h3>{{ title }}<template v-if="key === 'changes' && report.since"> since <time :datetime="report.since" :title="memoryTimestamp(report.since)">{{ memoryDate(report.since) }}</time></template></h3>
          <p v-if="!report[key].length" class="note">None recorded.</p>
          <details v-for="(item, index) in report[key]" :key="item.id" :open="index === 0">
            <summary>{{ item.title }}</summary>
            <p v-if="item.detail && item.detail !== item.title">{{ item.detail }}</p>
            <p class="note">{{ item.kind }} · <time :datetime="item.at" :title="memoryTimestamp(item.at)">{{ memoryDate(item.at) }}</time></p>
          </details>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.continuity { margin-block: var(--space-4); }
.facts { margin-block: var(--space-3); overflow-wrap: anywhere; }
.facts .actions { margin-bottom: var(--space-2); }
.facts [aria-pressed="true"] { box-shadow: inset 0 -2px var(--color-accent); }
.current { color: var(--color-accent); font-weight: 600; }
.facts .source { margin-inline-start: var(--space-1); }
header, .actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
header > :first-child { margin-right: auto; }
select { max-width: min(100%, 280px); min-width: 0; }
.checks, .overview { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 210px), 1fr)); gap: var(--space-3); }
.checks { margin-block: var(--space-3); padding-block: var(--space-2); border-block: 1px solid var(--glass-border); }
.note, dt { color: var(--color-text-secondary); font-size: 13px; }
[role="alert"] { color: var(--color-warning); }
h3, strong { font-weight: 600; }
h3, .actions, label { margin-top: var(--space-2); }
label { display: block; }
article { border-bottom: 1px solid var(--glass-border); }
article, details { padding-block: var(--space-2); user-select: text; -webkit-user-select: text; }
.source { color: var(--color-text-secondary); font-size: 13px; text-decoration: underline; }
summary, .source:enabled { cursor: pointer; }
.source:disabled { opacity: 0.5; }
:is(button, summary, select, textarea):focus-visible { outline: 2px solid var(--color-accent); outline-offset: 2px; }
</style>
