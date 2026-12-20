<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { SBadge, SButton, SCard, SHeading } from "@stuntrocket/ui";
import * as api from "@/api/memory";
import type { ReviewEditsInput, ReviewGroup, ReviewItem } from "@/api/types";
import { useMemoryStore } from "@/stores/memories";
import { memoryKinds } from "@/utils/memoryKinds";
import { memoryTimestamp } from "@/utils/memoryPresentation";
import { writeDraft, removeDraft } from "@/composables/draftStorage";

const store = useMemoryStore();
type InboxGroup = ReviewGroup & { needsRefresh?: boolean; earlier?: Set<string> };
const groups = ref<InboxGroup[]>([]);
const items = computed(() => groups.value.flatMap(group => group.items));
const selectedId = ref<string | null>(null);
const selected = computed(() => items.value.find(item => item.id === selectedId.value) ?? null);
const reminderDetails = computed(() => {
  const metadata = selected.value?.metadata;
  if (!metadata || !Array.isArray(metadata.additional_attention)) return [];
  const labels = {
    due_at: "Due", remind_at: "Remind me", owner: "Owner", trigger: "Trigger",
    waiting_on: "Waiting on", completion_condition: "Complete when",
  };
  return [metadata.attention, ...metadata.additional_attention].map(reminder => {
    if (!reminder || typeof reminder !== "object") return "";
    const fields = Object.entries(labels)
      .filter(([key]) => typeof reminder[key] === "string" && reminder[key].trim())
      .map(([key, label]) => label + " " + reminder[key]);
    return [reminder.explicitness === "explicit" ? "Requested" : "Suggested", ...fields].join(" · ");
  }).filter(Boolean);
});
const selectedGroup = computed(() => groups.value.find(group => group.items.some(item => item.id === selectedId.value)));
// The group whose next page "Load more evidence" fetches: the open one first.
const unfinishedGroup = computed(() => selectedGroup.value?.next_cursor ? selectedGroup.value : groups.value.find(group => group.next_cursor));
// Highlight the span between unchanged leading and trailing words. Render
// the original text through Vue interpolation, including any markup in it.
const comparison = computed(() => {
  const target = selectedGroup.value?.current;
  if (!target || !selected.value?.revision) return null;
  const before = target.content.split(/(\s+)/);
  const after = selected.value.content.split(/(\s+)/);
  const shorter = Math.min(before.length, after.length);
  let start = 0;
  let end = 0;
  while (start < shorter && before[start] === after[start]) start++;
  while (end < shorter - start && before[before.length - 1 - end] === after[after.length - 1 - end]) end++;
  return {
    prefix: before.slice(0, start).join(""),
    previous: before.slice(start, before.length - end).join(""),
    proposed: after.slice(start, after.length - end).join(""),
    suffix: before.slice(before.length - end).join(""),
  };
});
const loading = ref(false);
const loadError = ref<string | null>(null);
const error = ref<string | null>(null);
type Decision = "approve" | "reject" | "same" | "supersede" | "separate";
const busy = ref<"save" | Decision | null>(null);
const confirmingReject = ref(false);
const confirmingReplacement = ref(false);
const saved = ref(false);
const recoveryError = ref<string | null>(null);
const recoveryBlocked = ref(false);
const recovered = ref(false);
const storageKey = "clio-inbox-draft";
type StoredDraft = { reviewId: string; edits: ReviewEditsInput };
const recovery = ref<StoredDraft | null>(null);
let applyingDraft = false;
let active = true;
let request = 0;

type Draft = { namespace: string; kind: string; title: string; summary: string; tags: string; importance: number };
const draft = ref<Draft>({ namespace: "global", kind: "note", title: "", summary: "", tags: "", importance: 3 });
const kinds = computed(() => memoryKinds(store.availableKinds, items.value.map(item => item.suggested_kind), [draft.value.kind]));
const changes = computed<ReviewEditsInput>(() => {
  const item = selected.value;
  if (!item) return {};
  const edits: ReviewEditsInput = {};
  if (draft.value.namespace !== item.suggested_namespace) edits.namespace = draft.value.namespace;
  if (draft.value.kind !== item.suggested_kind) edits.kind = draft.value.kind;
  if (draft.value.title !== (item.suggested_title ?? "")) edits.title = draft.value.title;
  if (draft.value.summary !== (item.suggested_summary ?? "")) edits.summary = draft.value.summary;
  const tags = [...new Set(draft.value.tags.split(",").map(tag => tag.trim()).filter(Boolean))];
  if (JSON.stringify(tags) !== JSON.stringify(item.suggested_tags)) edits.tags = tags;
  if (draft.value.importance !== item.suggested_importance) edits.importance = draft.value.importance;
  return edits;
});
const dirty = computed(() => Object.keys(changes.value).length > 0);
// A refresh rebases only the fields edited locally. Show the current values
// before the reviewer chooses whether to replace them with the retained draft.
const serverValues = computed(() => {
  const item = selected.value;
  if (!item || !recovered.value) return [];
  const values = {
    namespace: item.suggested_namespace, kind: item.suggested_kind,
    title: item.suggested_title, summary: item.suggested_summary,
    tags: item.suggested_tags.join(", "), importance: item.suggested_importance,
  };
  return (Object.keys(changes.value) as (keyof typeof values)[])
    .map(field => ({ field, value: values[field] || "(empty)" }));
});
const recoveryStatus = computed(() => {
  if (!recovery.value) return null;
  if (selectedId.value !== recovery.value.reviewId) return `An unsaved draft for capture ${recovery.value.reviewId} is not in the loaded queue. It may already have been reviewed. Refresh to retry, or discard the draft before reviewing another capture.`;
  if (recoveryError.value) return "Unsaved suggestions remain in this view.";
  return recovered.value ? "Recovered unsaved suggestions. Review them before saving." : "Unsaved suggestions are retained locally until saved or explicitly discarded.";
});

function readRecovery() {
  try {
    const raw = localStorage.getItem(storageKey);
    if (!raw) return;
    if (raw.length > 1_000_000) throw new Error("Recovery exceeds the storage limit");
    const stored = JSON.parse(raw);
    const value = stored.draft;
    if (stored.version !== 1 || !value || typeof value.reviewId !== "string" || !value.reviewId || !value.edits || typeof value.edits !== "object" || Array.isArray(value.edits)) throw new Error("Unsupported recovery format");
    const entries = Object.entries(value.edits);
    if (!entries.length || !entries.every(([key, field]) => {
      if (["namespace", "kind", "title", "summary"].includes(key)) return typeof field === "string";
      if (key === "tags") return Array.isArray(field) && field.every(tag => typeof tag === "string");
      return key === "importance" && Number.isInteger(field) && Number(field) >= 1 && Number(field) <= 5;
    })) throw new Error("Unsupported suggestion fields");
    recovery.value = value;
  } catch {
    recoveryBlocked.value = true;
    recoveryError.value = "Could not read the existing inbox recovery. It has been kept. Explicitly discard it before editing another capture.";
  }
}

function clearRecovery(): boolean {
  try {
    removeDraft(storageKey);
    recovery.value = null;
    recoveryBlocked.value = false;
    recoveryError.value = null;
    recovered.value = false;
    return true;
  } catch {
    recoveryError.value = "Could not clear the local recovery copy. Retry discarding it before editing another capture.";
    return false;
  }
}

function persistDraft() {
  if (applyingDraft || !selected.value || recoveryBlocked.value) return;
  if (recovery.value && recovery.value.reviewId !== selected.value.id) return;
  if (!dirty.value) {
    if (recovery.value) clearRecovery();
    return;
  }
  recovery.value = { reviewId: selected.value.id, edits: { ...changes.value } };
  try {
    writeDraft(storageKey, recovery.value);
    recoveryError.value = null;
  } catch {
    recoveryError.value = "Local draft recovery is unavailable. Keep this inbox open until your suggestions are saved, or they may be lost.";
  }
}

readRecovery();
watch(draft, persistDraft, { deep: true, flush: "sync" });

function resetDraft(item: ReviewItem) {
  applyingDraft = true;
  draft.value = {
    namespace: item.suggested_namespace,
    kind: item.suggested_kind,
    title: item.suggested_title ?? "",
    summary: item.suggested_summary ?? "",
    tags: item.suggested_tags.join(", "),
    importance: item.suggested_importance,
  };
  applyingDraft = false;
}

function restoreRecovery(item: ReviewItem) {
  if (recovery.value?.reviewId !== item.id) return;
  selectedId.value = item.id;
  resetDraft(item);
  applyingDraft = true;
  const { tags, ...fields } = recovery.value.edits;
  Object.assign(draft.value, fields);
  if (tags) draft.value.tags = tags.join(", ");
  applyingDraft = false;
  recovered.value = true;
}

function selectItem(item: ReviewItem | undefined) {
  if (!item || busy.value || loading.value) return false;
  if (recoveryBlocked.value || (recovery.value && recovery.value.reviewId !== item.id)) {
    error.value = "Resolve or explicitly discard the existing recovery before reviewing another capture.";
    return false;
  }
  if (dirty.value) {
    error.value = "Save or discard your suggestion changes before choosing another capture.";
    return false;
  }
  selectedId.value = item.id;
  resetDraft(item);
  error.value = null;
  confirmingReject.value = false;
  confirmingReplacement.value = false;
  saved.value = false;
  return true;
}

function discardRecovery(): boolean {
  if (busy.value || loading.value || !clearRecovery()) return false;
  if (selected.value) resetDraft(selected.value);
  error.value = null;
  saved.value = false;
  return true;
}

function discardSuggestions() { return discardRecovery(); }

function invalidateComparison(group: InboxGroup) {
  if (group === selectedGroup.value) {
    confirmingReject.value = false;
    confirmingReplacement.value = false;
  }
  group.current = null;
  group.needsRefresh = true;
  group.next_cursor = undefined;
  for (const item of group.items) {
    item.revision = null;
    item.reason = null;
  }
}

function appendEvidence([next]: ReviewGroup[], cursor: string) {
  return groups.value.map(group => {
    if (group.next_cursor !== cursor) return group;
    // Older pages are snapshots. Recheck a capture before acting on it.
    const earlier = new Set(group.items.map(item => item.id));
    if (!next) return { ...group, earlier, next_cursor: undefined };
    if (next.group_id !== group.group_id || next.current?.id !== group.current?.id || next.current?.updated_at !== group.current?.updated_at) {
      invalidateComparison(group);
      throw new Error("The comparison changed. Refresh the inbox before loading more evidence.");
    }
    const proposals = new Map(group.items.map(item => [item.id, item]));
    for (const item of next.items) {
      earlier.delete(item.id);
      proposals.set(item.id, item);
    }
    return { ...next, earlier, items: [...proposals.values()] };
  });
}

// A moved or later-page proposal may no longer be among the oldest groups.
async function includeFocused(page: ReviewGroup[], id: string) {
  if (page.some(group => group.items.some(item => item.id === id))) return;
  const [focused] = await api.inboxGroups(undefined, id);
  if (focused?.items.length !== 1 || focused.items[0].id !== id) return;
  const group = page.find(group => group.group_id && group.group_id === focused.group_id);
  if (!group) {
    page.push(focused);
    return;
  }
  if (group.current?.id !== focused.current?.id || group.current?.updated_at !== focused.current?.updated_at) {
    throw new Error("The comparison changed while refreshing. Try again.");
  }
  group.items.push(focused.items[0]);
}

async function load(cursor?: string, focusId?: string) {
  if (dirty.value && cursor) {
    error.value = "Save or discard your suggestion changes before refreshing.";
    return;
  }
  const current = ++request;
  loading.value = true;
  loadError.value = null;
  try {
    const result = await api.inboxGroups(cursor);
    if (current !== request) return;
    if (cursor && result[0]) {
      // A capture may have moved since its previous group was loaded.
      const incoming = new Set(result[0].items.map(item => item.id));
      let moved = false;
      for (const group of groups.value) {
        if (group.next_cursor === cursor) continue;
        if (group.items.some(item => incoming.has(item.id))) {
          moved = true;
          invalidateComparison(group);
        }
      }
      if (moved) {
        const destination = groups.value.find(group => group.next_cursor === cursor);
        if (destination) invalidateComparison(destination);
        // Preserve the reviewer's selection, even if a different capture moved.
        await load();
        return;
      }
    }
    const focus = recovery.value?.reviewId ?? focusId ?? selectedId.value;
    if (!cursor && focus) {
      await includeFocused(result, focus);
      if (current !== request) return;
    }
    groups.value = cursor ? appendEvidence(result, cursor) : result;
    error.value = null;
    confirmingReject.value = false;
    confirmingReplacement.value = false;
    const recoveredItem = items.value.find(item => item.id === recovery.value?.reviewId);
    if (recoveredItem) {
      restoreRecovery(recoveredItem);
      return;
    }
    const currentItem = items.value.find(item => item.id === (focusId ?? selectedId.value));
    selectedId.value = currentItem?.id ?? null;
    if (currentItem) resetDraft(currentItem);
    else if (focusId) loadError.value = "This capture is no longer in the review queue.";
  } catch (e) {
    if (current === request) {
      // A failed focused refresh can mean that the comparison changed
      // between the first page and the focused read.
      const group = cursor
        ? groups.value.find(group => group.next_cursor === cursor)
        : selectedGroup.value;
      if (group) invalidateComparison(group);
      loadError.value = `Could not refresh the review inbox: ${e}`;
    }
  } finally {
    if (current === request) loading.value = false;
  }
}

async function checkEarlier(group: InboxGroup, item: ReviewGroup["items"][number]) {
  const [fresh] = await api.inboxGroups(undefined, item.id);
  const proposal = fresh?.items.find(candidate => candidate.id === item.id);
  if (!proposal || fresh.group_id !== group.group_id || proposal.revision !== item.revision
    || (!item.revision && JSON.stringify(proposal) !== JSON.stringify(item))) {
    invalidateComparison(group);
    throw new Error("This earlier capture changed. Refresh the inbox.");
  }
}

async function saveSuggestions(): Promise<boolean> {
  if (!selected.value || busy.value || loading.value) return false;
  if (!dirty.value) return true;
  if (!draft.value.namespace.trim() || !draft.value.kind.trim()) {
    error.value = "Choose an exact destination namespace and kind before saving.";
    return false;
  }
  const id = selected.value.id;
  busy.value = "save";
  error.value = null;
  saved.value = false;
  try {
    if (selectedGroup.value?.earlier?.has(id)) {
      await checkEarlier(selectedGroup.value, selected.value);
      if (!active) return false;
    }
    if (!selected.value.proposal_revision) throw new Error("Update the backend before editing captures.");
    const updated = await api.inboxEdit(id, changes.value, selected.value.proposal_revision);
    if (!active) return true;
    // A saved suggestion invalidates any previous comparison revision.
    const needsComparison = !!selected.value.metadata.possible_duplicate_of || !!selected.value.metadata.canonical_memory_id || selected.value.missing_target || selected.value.changed_target;
    for (const group of groups.value) {
      group.items = group.items.map(item => item.id === id ? updated : item);
    }
    clearRecovery();
    resetDraft(updated);
    confirmingReject.value = false;
    confirmingReplacement.value = false;
    if (needsComparison) {
      if (selectedGroup.value) invalidateComparison(selectedGroup.value);
      await load(undefined, id);
    }
    saved.value = true;
    return true;
  } catch (e) {
    error.value = `Could not save suggestions. Your draft is still here: ${e}`;
    return false;
  } finally {
    busy.value = null;
  }
}

async function resolveItem(action: Decision) {
  if (!selected.value || busy.value || loading.value) return;
  if (selectedGroup.value?.needsRefresh) {
    error.value = "Refresh the comparison before deciding.";
    return;
  }
  if (dirty.value) {
    error.value = "Save or discard your suggestion changes before approving or rejecting this capture.";
    return;
  }
  if (action === "reject" && !confirmingReject.value) {
    confirmingReject.value = true;
    return;
  }
  if (action === "supersede" && !confirmingReplacement.value) {
    confirmingReplacement.value = true;
    return;
  }
  const id = selected.value.id;
  const proposalRevision = selected.value.proposal_revision;
  const revision = (action === "separate" || action === "reject") && !selected.value.revision
    ? selected.value.proposal_revision : selected.value.revision;
  const group = selectedGroup.value;
  const resolvingRecovery = recovery.value;
  busy.value = action;
  error.value = null;
  try {
    if (group?.earlier?.has(id)) {
      await checkEarlier(group, selected.value);
      if (!active) return;
    }
    if (action === "same" || action === "supersede" || action === "separate") {
      if (!revision) throw new Error("Refresh the comparison first.");
      await api.inboxResolve(id, action, revision);
      store.invalidateSearchCache();
      const messages = {
        same: "Recorded another sighting",
        supersede: "Replaced the memory and retained its history",
        separate: "Kept the capture as a new memory",
      };
      store.pushToast(messages[action], "success");
    } else if (action === "approve") {
      if (!proposalRevision) throw new Error("Refresh the capture before approving it.");
      const memory = await api.inboxApprove(id, proposalRevision);
      store.invalidateSearchCache();
      store.pushToast(`Approved into ${memory.namespace}`, "success");
    } else {
      if (!revision) throw new Error("Refresh the comparison first.");
      await api.inboxReject(id, revision);
      store.pushToast("Capture rejected", "info");
    }
    if (!active) return;
    if (selectedId.value === id && recovery.value?.reviewId === id && recovery.value === resolvingRecovery) clearRecovery();
    // Only a confirmed decision removes the item. Never decide for its siblings.
    for (const group of groups.value) {
      if (group === selectedGroup.value) {
        group.next_cursor = undefined;
        if (action === "supersede") invalidateComparison(group);
      }
      group.items = group.items.filter(item => item.id !== id);
    }
    groups.value = groups.value.filter(group => group.items.length);
    selectedId.value = null;
    confirmingReject.value = false;
    confirmingReplacement.value = false;
    saved.value = false;
    await load();
  } catch (e) {
    if (action === "reject" && active) {
      if (group) invalidateComparison(group);
      await load(undefined, id);
      error.value = `Could not confirm rejection. Check the latest capture before deciding. ${e}`;
      return;
    }
    if (group && (action === "same" || action === "supersede" || action === "separate")) invalidateComparison(group);
    error.value = `Could not ${action} this capture. Refresh to check its status. ${e}`;
  } finally {
    busy.value = null;
  }
}

async function approve() {
  const item = selected.value;
  await resolveItem(item?.missing_target || item?.changed_target || item?.metadata.possible_duplicate_of
    ? "separate" : "approve");
}
async function reject() { await resolveItem("reject"); }

onMounted(() => load());
onUnmounted(() => { active = false; request++; });
</script>

<template>
  <div class="inbox-view">
    <header class="inbox-header">
      <SHeading :level="1">Review inbox</SHeading>
      <SButton variant="ghost" size="sm" :disabled="loading || !!busy" @click="load()">{{ loading ? "Refreshing…" : dirty ? "Refresh and keep draft" : "Refresh" }}</SButton>
    </header>
    <p class="inbox-scope">All workspaces on {{ store.connectionStatus?.label || "the configured backend" }} · unresolved captures, oldest first</p>
    <p class="inbox-scope">{{ items.length }} captures loaded in {{ groups.length }} groups · oldest groups and any capture just edited. Each decision applies to one capture.</p>
    <SButton v-if="unfinishedGroup" variant="ghost" size="sm" :disabled="loading || !!busy || dirty" @click="load(unfinishedGroup.next_cursor)">Load more evidence</SButton>
    <p v-if="loadError" class="inbox-error" role="alert">{{ loadError }} Loaded items are kept.</p>
    <p v-if="error" class="inbox-error" role="alert">{{ error }}</p>
    <div v-if="recoveryStatus || recoveryError" class="recovery-notice">
      <p v-if="recoveryStatus" role="status">{{ recoveryStatus }}</p>
      <p v-if="recoveryError" class="inbox-error" role="alert">{{ recoveryError }}</p>
      <template v-if="serverValues.length">
        <p>Current suggestions that differ from your draft</p>
        <p v-for="entry in serverValues" :key="entry.field"><strong>{{ entry.field }}</strong> · {{ entry.value }}</p>
      </template>
      <template v-if="recovery && !selected">
        <p v-for="(value, field) in recovery.edits" :key="field"><strong>{{ field }}</strong> · {{ value }}</p>
      </template>
      <SButton v-if="recoveryBlocked || (recovery && (!selected || !dirty))" variant="ghost" size="sm" :disabled="!!busy || loading" @click="discardRecovery">Discard retained inbox draft</SButton>
    </div>
    <p v-if="!loading && !loadError && !items.length" class="inbox-empty">No captures await review.</p>

    <div class="inbox-layout">
      <nav v-if="items.length" class="inbox-list" aria-label="Captures awaiting review">
        <button v-for="group in groups" :key="group.items[0].id" class="review-list-item" :class="{ selected: group === selectedGroup }" :aria-current="group === selectedGroup ? 'true' : undefined" :disabled="!!busy || loading" @click="selectItem(group.items[0])">
          <strong>{{ group.current?.title || group.items[0].suggested_title || group.items[0].content.slice(0, 90) }}</strong>
          <span>{{ group.items[0].suggested_namespace }} · {{ group.items[0].suggested_kind }}</span>
          <span v-if="group.items.length > 1">{{ group.items.length }}{{ group.next_cursor ? '+' : '' }} captures</span>
          <span v-else>{{ group.items[0].status === 'edited' ? 'Edited, awaiting decision' : 'Awaiting review' }}</span>
          <span v-if="group.items.some(item => item.reason === 'possible_conflict')" class="inbox-error">Possible conflict</span>
        </button>
      </nav>

      <SCard v-if="selected" variant="glass" class="review-editor" :aria-busy="!!busy">
        <SHeading :level="2">Review capture</SHeading>
        <label v-if="selectedGroup && selectedGroup.items.length > 1" class="field-label">
          Evidence
          <select :value="selected.id" :disabled="!!busy || loading || dirty" @change="selectItem(selectedGroup.items[($event.target as HTMLSelectElement).selectedIndex])">
            <option v-for="(entry, index) in selectedGroup.items" :key="entry.id" :value="entry.id">
              {{ index + 1 }} · {{ memoryTimestamp(entry.created_at) }} · {{ entry.reason === 'possible_conflict' ? 'Possible conflict' : entry.status }}
            </option>
          </select>
        </label>
        <p v-if="selectedGroup?.earlier?.has(selected.id)" class="inbox-scope">Earlier evidence is a snapshot. Clio will check it again before acting.</p>
        <div class="review-meta">
          <SBadge>{{ selected.status }}</SBadge>
          <span>{{ memoryTimestamp(selected.created_at) }}</span>
          <span v-if="selected.source_route">Source: {{ selected.source_route }}</span>
          <span v-if="selected.source_ref">Reference: {{ selected.source_ref }}</span>
          <span v-if="selected.suggested_confidence !== null">Suggested confidence: {{ Math.round(selected.suggested_confidence * 100) }}%</span>
        </div>
        <template v-if="selectedGroup?.current && comparison">
          <h3 class="field-label">Current memory · {{ memoryTimestamp(selectedGroup.current.updated_at) }}</h3>
          <p v-if="selectedGroup.current.summary && selectedGroup.current.summary !== selectedGroup.current.content">Summary · {{ selectedGroup.current.summary }}</p>
          <pre class="capture-content">{{ comparison.prefix }}<mark>{{ comparison.previous }}</mark>{{ comparison.suffix }}</pre>
          <strong :class="{ 'inbox-error': selected.reason === 'possible_conflict' }">{{ selected.reason === 'possible_conflict' ? 'Possible conflict' : 'Possible update' }}</strong>
        </template>
        <p v-else-if="selected.changed_target" class="inbox-scope">The original match changed. You can keep this capture separately without changing the original.</p>
        <p v-else-if="selected.missing_target" class="inbox-scope">The original was deleted. You can keep this capture as a new memory.</p>
        <p v-else-if="selectedGroup?.needsRefresh || selected.metadata.possible_duplicate_of" class="inbox-error">The current memory is unavailable for comparison. Refresh before deciding.</p>
        <h3 class="field-label">Captured content</h3>
        <pre v-if="comparison" class="capture-content">{{ comparison.prefix }}<mark>{{ comparison.proposed }}</mark>{{ comparison.suffix }}</pre>
        <pre v-else class="capture-content">{{ selected.content }}</pre>
        <template v-if="reminderDetails.length">
          <h3 class="field-label">Reminder on approval</h3>
          <p>{{ reminderDetails[0] }}</p>
          <p v-for="(detail, index) in reminderDetails.slice(1)" :key="index">Other reminder · {{ detail }}</p>
        </template>
        <p class="approval-destination">Approval destination: <strong>{{ draft.namespace }}</strong> · <strong>{{ draft.kind }}</strong></p>

        <fieldset class="review-fields" :disabled="!!busy || loading">
          <legend class="field-label">Suggested details</legend>
          <label>Namespace<input v-model="draft.namespace" list="review-namespaces" /></label>
          <datalist id="review-namespaces"><option v-for="namespace in store.allNamespaces" :key="namespace" :value="namespace" /></datalist>
          <label>Kind<select v-model="draft.kind"><option v-for="kind in kinds" :key="kind" :value="kind">{{ kind }}</option></select></label>
          <label>Title<input v-model="draft.title" /></label>
          <label>Summary<textarea v-model="draft.summary" rows="2" /></label>
          <label>Tags, separated by commas<input v-model="draft.tags" /></label>
          <label>Importance<select v-model.number="draft.importance"><option v-for="importance in 5" :key="importance" :value="importance">{{ importance }} of 5</option></select></label>
        </fieldset>
        <p v-if="dirty" class="save-state" role="status">Unsaved suggestions. Save them before making a decision.</p>
        <p v-else-if="saved" class="save-state" role="status">Suggestions saved. This capture still awaits your decision.</p>
        <div class="review-actions">
          <SButton :disabled="!dirty || !!busy || loading" @click="saveSuggestions">{{ busy === 'save' ? "Saving…" : "Save suggestions" }}</SButton>
          <SButton v-if="dirty" variant="ghost" :disabled="!!busy" @click="discardSuggestions">Discard suggestion changes</SButton>
        </div>
        <div v-if="confirmingReject" class="reject-confirm" role="alert">
          <p>Reject this capture and remove it from the review queue?</p>
          <SButton variant="ghost" :disabled="!!busy" @click="confirmingReject = false">Keep reviewing</SButton>
          <SButton variant="danger" :disabled="!!busy || dirty || loading || selectedGroup?.needsRefresh" @click="reject">{{ busy === 'reject' ? "Rejecting…" : "Confirm rejection" }}</SButton>
        </div>
        <div v-else-if="confirmingReplacement" class="reject-confirm" role="alert">
          <p>Replace the current memory with this capture? The previous version will stay in history.</p>
          <SButton variant="ghost" :disabled="!!busy" @click="confirmingReplacement = false">Keep reviewing</SButton>
          <SButton :disabled="!!busy || dirty || loading" @click="resolveItem('supersede')">Confirm replacement</SButton>
        </div>
        <div v-else class="review-actions">
          <template v-if="selected.revision && !selected.changed_target">
            <SButton :disabled="!!busy || dirty || loading" @click="resolveItem('same')">Record as already known</SButton>
            <SButton variant="ghost" :disabled="!!busy || dirty || loading" @click="resolveItem('supersede')">Replace current memory…</SButton>
          </template>
          <SButton :disabled="!!busy || dirty || loading || selectedGroup?.needsRefresh" @click="approve">{{ busy === 'approve' ? "Approving…" : selected.missing_target || selected.changed_target || selected.metadata.possible_duplicate_of ? "Keep separately" : "Approve capture" }}</SButton>
          <SButton variant="ghost" :disabled="!!busy || dirty || loading || selectedGroup?.needsRefresh" @click="reject">Reject…</SButton>
        </div>
      </SCard>
      <p v-else-if="items.length" class="inbox-empty">Choose a capture to review its content and suggested destination.</p>
    </div>
  </div>
</template>

<style scoped>
.inbox-view { display: flex; flex-direction: column; gap: var(--space-4); padding: 24px; }
.inbox-header { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); }
.inbox-scope, .inbox-empty { color: var(--color-text-secondary); font-size: 13px; }
.inbox-error { color: var(--color-danger); font-size: 13px; }
.recovery-notice { overflow-wrap: anywhere; padding: var(--space-3); border: 1px solid var(--color-border-subtle); border-radius: var(--radius-sm); font-size: 13px; }
.inbox-layout { display: grid; grid-template-columns: minmax(180px, 1fr) minmax(0, 2fr); gap: var(--space-4); align-items: start; }
.inbox-list { display: flex; flex-direction: column; gap: var(--space-2); max-height: 75vh; overflow-y: auto; }
.review-list-item { display: flex; flex-direction: column; gap: var(--space-1); padding: var(--space-3); text-align: left; border: 1px solid var(--color-border-subtle); border-radius: var(--radius-md); background: var(--colour-surface-panel); color: var(--color-text-primary); cursor: pointer; }
.review-list-item span { font-size: 12px; color: var(--color-text-secondary); }
.review-list-item.selected { border-color: var(--color-accent); background: var(--color-accent-subtle); }
.review-list-item:disabled { cursor: wait; }
.review-editor { display: flex; flex-direction: column; gap: var(--space-3); padding: var(--space-4); min-width: 0; }
.review-meta { display: flex; flex-wrap: wrap; gap: var(--space-2); color: var(--color-text-secondary); font-size: 12px; }
.field-label { font-size: 13px; font-weight: 600; }
.capture-content { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 32vh; overflow-y: auto; margin: 0; font: inherit; font-size: 13px; line-height: 1.6; padding: var(--space-3); background: var(--colour-surface-input); border-radius: var(--radius-sm); }
.capture-content mark { color: inherit; background: var(--color-accent-subtle); font-weight: 600; }
.approval-destination { font-size: 13px; }
.review-fields { border: 0; margin: 0; padding: 0; display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-3); }
.review-fields label { display: flex; flex-direction: column; gap: var(--space-1); font-size: 13px; }
.review-fields input, .review-fields select, .review-fields textarea { width: 100%; padding: var(--space-2); border: 1px solid var(--color-border-subtle); border-radius: var(--radius-sm); background: var(--colour-surface-input); color: var(--color-text-primary); font: inherit; }
.review-actions { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.save-state { font-size: 13px; color: var(--color-text-secondary); }
.reject-confirm { padding: var(--space-3); border: 1px solid var(--color-danger); border-radius: var(--radius-sm); font-size: 13px; }
@media (max-width: 760px) { .inbox-layout { grid-template-columns: 1fr; } .inbox-list { max-height: 30vh; } .review-fields { grid-template-columns: 1fr; } }
</style>
