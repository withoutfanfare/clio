<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef } from "vue";
import { SButton, SInput } from "@stuntrocket/ui";
import {
  listChecks, saveCheck, removeCheck, reportGap, runCheck,
  type SavedCheck, type CheckResult,
} from "@/api/checks";
import { useMemoryStore } from "@/stores/memories";

const props = defineProps<{ namespace: string }>();
const emit = defineEmits<{ reported: [] }>();
const store = useMemoryStore();
const rows = shallowRef<SavedCheck[]>([]);
const results = ref<Record<string, CheckResult>>({});
const reported = ref(new Map<string, Set<string>>());
const question = ref("");
const expected = ref("");
const busy = ref("");
const removing = ref("");
const error = ref("");
const ready = ref(false);
const summary = computed(() => {
  const checked = Object.values(results.value);
  const present = checked.filter(r => r.outcome === "present").length;
  return checked.length ? `Answer shown in ${present} of ${checked.length} checks run` : "";
});
const labels = {
  present: "Answer shown",
  incomplete: "Right source, answer left out",
  missed: "Possible missed source",
  not_found: "No eligible source matched the phrase",
};
let active = true;
const current = (row: SavedCheck) => active && row.check.namespace === props.namespace && rows.value.includes(row);

async function perform(name: string, action: () => Promise<void>, failure: string) {
  if (busy.value || !active) return;
  busy.value = name;
  error.value = "";
  removing.value = "";
  try { await action(); }
  catch { if (active) error.value = failure; }
  finally { busy.value = ""; }
}

function load() {
  return perform("loading", async () => {
    const data = await listChecks(props.namespace);
    if (!active || data.some(row => row.check.namespace !== props.namespace)) throw new Error();
    rows.value = data;
    ready.value = true;
  }, "Could not load the private checks on this Mac.");
}

function save() {
  if (!ready.value || !question.value.trim() || !expected.value.trim()) return;
  return perform("saving", async () => {
    const row = await saveCheck({
      namespace: props.namespace, question: question.value.trim(), expected: expected.value.trim(),
    });
    if (!active || row.check.namespace !== props.namespace) throw new Error();
    rows.value = [row, ...rows.value.filter(other => other.id !== row.id)];
    question.value = expected.value = "";
  }, "Could not save. Use short examples without links, credentials or private details.");
}

function run(items: SavedCheck[]) {
  if (!items.length || !items.every(current)) return;
  return perform("running", async () => {
    for (const item of items) delete results.value[item.id];
    for (const item of items) {
      if (!current(item)) return;
      const result = await runCheck(item.check);
      if (current(item)) results.value[item.id] = result;
    }
  }, "Could not finish the checks. Check the connection and try again.");
}

function remove(row: SavedCheck) {
  if (!current(row)) return;
  if (removing.value !== row.id) { removing.value = row.id; return; }
  return perform("removing", async () => {
    await removeCheck(props.namespace, row.id);
    rows.value = rows.value.filter(item => item !== row);
    delete results.value[row.id];
    reported.value.delete(row.id);
  }, "Could not remove the check from this Mac.");
}

function gapKey(result?: CheckResult) {
  if (result?.outcome === "not_found") return "uncaptured";
  if (result?.outcome !== "missed") return null;
  return JSON.stringify([result.outcome, result.source.memory_id, result.source.updated_at]);
}

function wasReported(row: SavedCheck) {
  const key = gapKey(results.value[row.id]);
  return key !== null && !!reported.value.get(row.id)?.has(key);
}

function confirmGap(row: SavedCheck) {
  const result = results.value[row.id];
  const key = gapKey(result);
  if (!current(row) || !result || !key || reported.value.get(row.id)?.has(key)) return;
  return perform("reporting", async () => {
    if (!await reportGap(row, result)) throw new Error();
    if (current(row)) {
      const keys = reported.value.get(row.id) ?? new Set<string>();
      reported.value.set(row.id, keys.add(key));
      emit("reported");
    }
  }, "Could not confirm this gap. It may have been reported already or the source may have changed. Run the check again.");
}

function openSource(row: SavedCheck) {
  const result = results.value[row.id];
  if (!current(row) || !result?.source) return;
  return store.openDrawer(result.source.memory_id, {
    eligibleOnly: true, namespace: props.namespace,
    isCurrent: () => current(row) && results.value[row.id] === result,
    onUnavailable: () => { error.value = "Source unavailable. Run this check again."; },
  });
}

onMounted(load);
onUnmounted(() => { active = false; });
</script>

<template>
  <details class="checks" :aria-busy="!!busy">
    <summary>Private recall checks ({{ rows.length }})</summary>
    <p>Save a short, non-sensitive example on this Mac. Running a check sends it to your configured Clio store.
      Clio looks for the exact phrase in this workspace, ignoring case. Checks don’t count as suggestions or ratings.</p>
    <p v-if="error" role="alert">{{ error }}</p>
    <SButton v-if="!ready" size="sm" :disabled="!!busy" @click="load">{{ busy ? "Loading…" : "Retry" }}</SButton>
    <template v-else>
      <form autocomplete="off" @submit.prevent="save">
        <label>Question
          <SInput v-model="question" :maxlength="320" :disabled="!!busy" placeholder="How often do we back up?" />
        </label>
        <label>Expected phrase
          <SInput v-model="expected" :maxlength="160" :disabled="!!busy" placeholder="Every night" />
        </label>
        <SButton type="submit" size="sm" :disabled="!!busy || !question.trim() || !expected.trim()">Save check</SButton>
      </form>
      <div v-if="rows.length" class="actions">
        <SButton v-if="rows.length > 1" size="sm" variant="secondary" :disabled="!!busy" @click="run(rows)">Run all</SButton>
        <span role="status">{{ busy === "running" ? "Checking…" : summary }}</span>
      </div>
      <article v-for="row in rows" :key="row.id">
        <strong>{{ row.check.question }}</strong>
        <p>Look for “{{ row.check.expected }}”</p>
        <div v-if="results[row.id]" class="result">
          {{ labels[results[row.id].outcome] }}
          <span v-if="results[row.id].position"> · Suggestion {{ results[row.id].position }}</span>
          <button v-if="results[row.id].source" class="source" type="button" :disabled="!!busy" @click="openSource(row)">
            {{ results[row.id].source?.title }}
          </button>
          <p v-if="wasReported(row)">Gap reported.</p>
          <template v-else-if="['missed', 'not_found'].includes(results[row.id].outcome)">
            <p>Check the source or search for other wording first. Report a gap only if you’re sure.</p>
            <SButton size="sm" variant="secondary" :disabled="!!busy" @click="confirmGap(row)">
              {{ results[row.id].outcome === "missed" ? "Confirm missed source" : "Confirm never captured" }}
            </SButton>
          </template>
        </div>
        <div class="actions">
          <SButton size="sm" variant="secondary" :disabled="!!busy" @click="run([row])">
            {{ results[row.id] ? "Run again" : "Run check" }}
          </SButton>
          <SButton size="sm" variant="ghost" :disabled="!!busy" @click="remove(row)">
            {{ removing === row.id ? "Confirm removal from this Mac" : "Remove check" }}
          </SButton>
          <SButton v-if="removing === row.id" size="sm" variant="ghost" @click="removing = ''">Cancel</SButton>
        </div>
      </article>
    </template>
  </details>
</template>

<style scoped>
.checks { margin-top: var(--space-3); overflow-wrap: anywhere; }
summary { cursor: pointer; font-weight: 600; }
p, .actions span { font-size: 13px; color: var(--color-text-secondary); margin-block: var(--space-2); }
[role="alert"] { color: var(--color-warning); }
form, .actions { display: flex; flex-wrap: wrap; align-items: end; gap: var(--space-2); margin-block: var(--space-2); }
.actions { align-items: center; }
label { display: grid; gap: var(--space-1); min-width: 0; flex: 1 1 200px; font-size: 13px; }
article { border-top: 1px solid var(--glass-border); padding-block: var(--space-3); }
.result { padding-inline-start: var(--space-3); border-inline-start: 2px solid var(--color-accent); }
.source { display: block; text-decoration: underline; text-align: left; background: none; color: inherit; cursor: pointer; }
summary:focus-visible, button:focus-visible { outline: 2px solid var(--color-accent); outline-offset: 2px; }
</style>
