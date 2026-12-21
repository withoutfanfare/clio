<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef } from "vue";
import { SButton, SInput } from "@stuntrocket/ui";
import { prepareReading, type ContinuityReport, type ReadingPreview } from "@/api/continuity";
import { remember } from "@/api/memory";
import { memoryTimestamp } from "@/utils/memoryPresentation";

const props = defineProps<{
  namespace: string;
  factKey: string;
  history?: ContinuityReport["facts"];
  loading?: boolean;
}>();
const emit = defineEmits<{
  cancel: [];
  reload: [];
  recorded: [namespace: string, key: string, id: string | null];
}>();
const key = ref(props.factKey);
const value = ref("");
const source = ref("");
const checked = ref("");
const preview = shallowRef<ReadingPreview | null>(null);
const busy = ref(false);
const uncertain = ref(false);
const checkedHistory = computed(() => !!preview.value && !props.loading
  && props.history?.key === preview.value.metadata.fact_key);
const inHistory = computed(() => {
  const draft = preview.value;
  return !!(draft && checkedHistory.value && props.history?.observations.some(item =>
    !item.undated && item.source === draft.source && item.value === draft.metadata.value
    && item.at === draft.metadata.observed_at));
});
const error = ref("");
const ready = computed(() => key.value.trim() && value.value.trim() && source.value.trim());
let active = true;
onUnmounted(() => { active = false; });

async function review() {
  if (!active || busy.value || preview.value || !ready.value) return;
  busy.value = true;
  error.value = "";
  const at = checked.value;
  try {
    // A datetime-local control has no offset. The field is labelled UTC.
    const when = at ? at + (at.length === 16 ? ":00Z" : "Z") : null;
    const draft = await prepareReading(props.namespace, key.value.trim(), value.value.trim(), source.value.trim(), when);
    if (!active) return;
    if (draft.namespace !== props.namespace || draft.kind !== "fact" || !draft.source_ref
      || draft.metadata.evidence !== "observation" || draft.metadata.fact_key !== key.value.trim()
      || draft.metadata.value !== value.value.trim() || draft.upsert !== false) throw new Error();
    preview.value = draft;
  } catch {
    error.value = "Check the key, value, source and date. Use a past or present time and leave out links and private details.";
  } finally {
    busy.value = false;
  }
}

async function confirm() {
  const draft = preview.value;
  if (!active || !draft || busy.value || draft.namespace !== props.namespace
    || (uncertain.value && (!checkedHistory.value || inHistory.value))) return;
  busy.value = true;
  let id: string | null = null;
  try {
    const result = await remember(draft);
    if (result.namespace === draft.namespace && result.source_ref === draft.source_ref
      && result.content === draft.content && result.id) id = result.id;
  } catch {
    // The remote write may have succeeded. Open history before any new attempt.
  } finally {
    uncertain.value = !id;
    if (id) preview.value = null;
    busy.value = false;
    if (active) emit("recorded", draft.namespace, draft.metadata.fact_key, id);
  }
}
</script>

<template>
  <section class="record" aria-label="Record a checked value" :aria-busy="busy">
    <template v-if="preview">
      <h4>Save this reading in {{ preview.namespace }}?</h4>
      <p class="preview">{{ preview.content }}</p>
      <p class="note">Fact key · {{ preview.metadata.fact_key }}</p>
      <p class="note">Checked {{ memoryTimestamp(preview.metadata.observed_at) }} · Previous readings will stay in history.</p>
      <template v-if="uncertain">
        <p v-if="loading" role="status">Checking history for this reading…</p>
        <p v-else-if="inHistory" role="status">History already shows this value at the same time.</p>
        <p v-else-if="checkedHistory" role="alert">Save unconfirmed. Check the history below before retrying. The original time will stay the same.</p>
        <p v-else role="alert">Save unconfirmed. Reload history before retrying.</p>
        <div class="actions">
          <SButton v-if="!loading && !checkedHistory" size="sm" :disabled="busy" @click="emit('reload')">Reload history</SButton>
          <SButton v-if="checkedHistory && !inHistory" size="sm" :disabled="busy" @click="confirm">
            {{ busy ? "Saving…" : "Retry save" }}
          </SButton>
          <SButton size="sm" variant="secondary" :disabled="busy || loading" @click="emit('cancel')">
            {{ inHistory ? "Done" : "Discard preview" }}
          </SButton>
        </div>
      </template>
      <div v-else class="actions">
        <SButton size="sm" :disabled="busy" @click="confirm">{{ busy ? "Saving…" : "Save reading" }}</SButton>
        <SButton size="sm" variant="secondary" :disabled="busy" @click="preview = null">Edit</SButton>
        <SButton size="sm" variant="ghost" :disabled="busy" @click="emit('cancel')">Cancel</SButton>
      </div>
    </template>
    <form v-else autocomplete="off" @submit.prevent="review">
      <h4>{{ factKey ? "New reading for " + factKey : "Track a changing fact" }}</h4>
      <p class="note">Record a value you checked in {{ namespace }}. Leave out private details and links.</p>
      <div class="fields">
        <label v-if="!factKey">Fact key
          <SInput v-model="key" :maxlength="160" :disabled="busy" placeholder="mac-mini.capture-limit" />
          <small>Separate the device or place and the setting with a dot. Use lower-case letters, numbers, hyphens or underscores.</small>
        </label>
        <label>Value with units
          <SInput v-model="value" :maxlength="160" :disabled="busy" placeholder="30 attempts per day" />
        </label>
        <label>Where did you check?
          <SInput v-model="source" :maxlength="100" :disabled="busy" placeholder="Subscription settings" />
        </label>
        <label>Checked at (UTC)
          <input v-model="checked" type="datetime-local" step="1" :disabled="busy" />
          <small>Leave blank if you just checked.</small>
        </label>
      </div>
      <p v-if="error" role="alert">{{ error }}</p>
      <div class="actions">
        <SButton size="sm" type="submit" :disabled="busy || !ready">Review reading</SButton>
        <SButton size="sm" type="button" variant="ghost" :disabled="busy" @click="emit('cancel')">Cancel</SButton>
      </div>
    </form>
  </section>
</template>

<style scoped>
.record { margin-block: var(--space-3); padding: var(--space-3); border: 1px solid var(--glass-border); border-radius: var(--radius-md); }
.fields { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, max(260px, 40%)), 1fr)); gap: var(--space-3); margin-block: var(--space-3); }
.actions { display: flex; flex-wrap: wrap; gap: var(--space-2); margin-top: var(--space-2); }
label { display: grid; align-content: start; min-width: 0; gap: var(--space-1); }
h4 { font-weight: 600; }
.preview { white-space: pre-wrap; overflow-wrap: anywhere; padding-block: var(--space-2); user-select: text; -webkit-user-select: text; }
small, .note { color: var(--color-text-secondary); font-size: 13px; }
[role="alert"] { color: var(--color-warning); }
input[type="datetime-local"] { min-width: 0; width: 100%; padding: var(--space-2); background: transparent; border: 1px solid var(--glass-border); border-radius: var(--radius-sm); font: inherit; color: inherit; }
input:focus-visible { outline: 2px solid var(--color-accent); outline-offset: 2px; }
</style>
