<script setup lang="ts">
import { computed, nextTick, onMounted, ref, shallowRef, watch } from "vue";
import { SButton, SHeading, SInput, SSelect } from "@stuntrocket/ui";
import { memoryHealth, type Finding, type HealthReport } from "@/api/housekeeping";
import { memoryDate, memoryTimestamp } from "@/utils/memoryPresentation";
import ProjectContinuity from "@/components/ProjectContinuity.vue";
import MemoryQuality from "@/components/MemoryQuality.vue";
import QualityTrial from "@/components/QualityTrial.vue";

type Category = Finding["category"];
const labels: Record<Category, string> = {
  contradiction: "Conflicts",
  follow_up: "Older follow-ups",
  supersession: "Newer evidence",
  revalidation: "Facts to verify",
  repository: "Repositories",
  workflow: "Workflows",
  duplicate: "Duplicates",
};
const priority = Object.keys(labels) as Category[];
const supersessionRoles = ["Earlier memory", "Newer evidence", "Project summary citing the earlier memory"];
const report = shallowRef<HealthReport | null>(null);
const loading = ref(false);
const error = ref("");
const category = ref<Category | "">("");
const checks = ref<HTMLElement | null>(null);
const workspace = ref("");
const search = ref("");
const pageSize = 25;
const limit = ref(pageSize);

const findings = computed(() => (report.value?.findings ?? []).slice()
  .sort((a, b) => priority.indexOf(a.category) - priority.indexOf(b.category)));
const workspaces = computed(() => {
  const names = new Set(findings.value.map(f => f.namespace));
  if (workspace.value) names.add(workspace.value);
  return [...names].sort();
});
const categories = computed(() => priority
  .filter(key => report.value?.cadence !== "weekly" || !["repository", "workflow", "revalidation"].includes(key)));

const matching = computed(() => {
  const query = search.value.trim().toLocaleLowerCase();
  return findings.value.filter(f => {
    if (workspace.value && f.namespace !== workspace.value) return false;
    if (!query) return true;
    const matches = (value: string) => value.toLocaleLowerCase().includes(query);
    return [f.namespace, f.reason, f.proposal, f.advice ?? ""].some(matches)
      || f.records.some(r => [r.id, r.title, r.excerpt, r.source].some(matches));
  });
});
const counts = computed(() => {
  const totals: Record<Category, number> = {
    duplicate: 0, contradiction: 0, supersession: 0, follow_up: 0, revalidation: 0, repository: 0, workflow: 0,
  };
  for (const finding of matching.value) totals[finding.category]++;
  return totals;
});
const filtered = computed(() => category.value
  ? matching.value.filter(f => f.category === category.value)
  : matching.value);
watch(filtered, () => { limit.value = pageSize; });

async function showPriority(key: "contradiction" | "follow_up") {
  category.value = key;
  await nextTick();
  checks.value?.querySelector<HTMLButtonElement>('[aria-pressed="true"]')?.focus({ preventScroll: true });
  checks.value?.scrollIntoView({ block: "center" });
}

function clearFilters() {
  workspace.value = "";
  search.value = "";
  category.value = "";
}

async function refresh() {
  if (loading.value) return;
  loading.value = true;
  error.value = "";
  try {
    report.value = await memoryHealth();
    if (category.value && !categories.value.includes(category.value)) category.value = "";
  } catch {
    report.value = null;
    error.value = "Could not open the local preview. Check the report on this Mac and refresh.";
  } finally {
    loading.value = false;
  }
}

onMounted(refresh);
</script>

<template>
  <div class="health">
    <SHeading :level="1">Memory health</SHeading>
    <div v-if="report && !loading && (counts.contradiction || counts.follow_up)" class="categories priorities"
      role="group" aria-label="Priority checks in the saved preview">
      <p class="muted">Saved preview · {{ memoryDate(report.generated_at) }} · {{ workspace || "All workspaces" }}<template v-if="search.trim()"> · “{{ search.trim() }}”</template></p>
      <button v-if="counts.contradiction" @click="showPriority('contradiction')">Review conflicts <span>{{ counts.contradiction }}</span></button>
      <button v-if="counts.follow_up" @click="showPriority('follow_up')">Review older follow-ups <span>{{ counts.follow_up }}</span></button>
    </div>
    <ProjectContinuity />
    <MemoryQuality />
    <QualityTrial />
    <header class="preview" :aria-busy="loading">
      <SHeading :level="2">Housekeeping preview</SHeading>
      <SButton variant="secondary" size="sm" :disabled="loading" @click="refresh">
        {{ loading ? "Loading…" : "Refresh preview" }}
      </SButton>
    </header>
    <p class="muted">Read-only preview from this Mac. Reviewing suggestions leaves memories and follow-ups unchanged.</p>
    <p v-if="error" role="alert">{{ error }}</p>
    <template v-else-if="report">
      <div class="snapshot">
        <p><strong>{{ findings.length.toLocaleString("en-GB") }}</strong> {{ findings.length === 1 ? "suggestion" : "suggestions" }}
          from {{ report.scanned.toLocaleString("en-GB") }} memories across {{ report.namespaces }} workspaces</p>
        <p class="muted"><span class="cadence">{{ report.cadence }}</span> review · {{ memoryTimestamp(report.generated_at) }}</p>
        <p v-if="report.cadence === 'weekly'" class="muted">Checks for older facts, repositories and workflows run monthly.</p>
      </div>
      <ul v-if="report.warnings.length" class="warnings" role="status">
        <li v-for="(warning, i) in report.warnings" :key="i">{{ warning }}</li>
      </ul>
      <p v-if="!findings.length" role="status">The completed checks found no suggestions for review.</p>
      <template v-else>
        <div class="filters">
          <SInput v-model="search" type="search" aria-label="Search suggestions" placeholder="Search suggestions, excerpts or IDs" />
          <SSelect v-model="workspace" aria-label="Filter by workspace">
            <option value="">All workspaces</option>
            <option v-for="name in workspaces" :key="name" :value="name">{{ name }}</option>
          </SSelect>
        </div>
        <div ref="checks" class="categories" role="group" aria-label="Filter by check">
          <button :aria-pressed="!category" @click="category = ''">All <span>{{ matching.length }}</span></button>
          <button v-for="key in categories" :key="key" :aria-pressed="key === category" @click="category = key">
            {{ labels[key] }} <span>{{ counts[key] }}</span>
          </button>
        </div>
        <div class="results">
          <p class="muted" role="status">
            {{ filtered.length ? `Showing ${Math.min(limit, filtered.length)} of ${filtered.length} suggestions` : "No suggestions match these filters." }}
          </p>
          <SButton v-if="workspace || search || category" size="sm" variant="ghost" @click="clearFilters">Clear filters</SButton>
        </div>
        <details v-for="finding in filtered.slice(0, limit)"
          :key="JSON.stringify([finding.category, finding.namespace, finding.records.map(r => r.id)])">
          <summary>
            <span class="check">{{ labels[finding.category] }}</span> · {{ finding.namespace }}
            <strong>{{ finding.records[0]?.title || finding.proposal }}</strong>
            <span class="muted">{{ finding.reason }}</span>
          </summary>
          <div class="evidence">
            <p><b>Suggested action</b> {{ finding.proposal }}</p>
            <p v-if="finding.advice"><b>Model review</b> {{ finding.advice }}</p>
            <article v-for="(record, index) in finding.records" :key="record.id">
              <p v-if="finding.category === 'supersession'" class="muted">{{ supersessionRoles[index] }}</p>
              <h2>{{ record.title || "Untitled memory" }}</h2>
              <p class="muted">{{ record.kind }} · <template v-if="record.source">{{ record.source }} · </template>Updated
                <time :datetime="record.updated_at" :title="memoryTimestamp(record.updated_at)">{{ memoryDate(record.updated_at) }}</time>
                · Importance {{ record.importance }}/5
                <strong v-if="record.open" class="protected"> · Open follow-up</strong>
              </p>
              <p v-if="record.excerpt" class="excerpt">{{ record.excerpt }}</p>
              <code>{{ record.id }}</code>
            </article>
          </div>
        </details>
        <SButton v-if="filtered.length > limit" variant="secondary" @click="limit += pageSize">Show more suggestions</SButton>
      </template>
    </template>
    <div v-else-if="!loading" class="snapshot" role="status">
      <strong>No preview on this Mac yet</strong>
      <p class="muted">Run the housekeeping preview on this Mac or wait for its scheduled review, then refresh.</p>
    </div>
  </div>
</template>

<style scoped>
.health {
  max-width: 900px;
  margin: auto;
  padding-block: var(--space-4);
  color: var(--color-text-primary);
  font-size: 14px;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
header, .results, .categories { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
header, .results { justify-content: space-between; }
.preview { margin-block: var(--space-6) var(--space-2); }
.muted, code, summary { font-size: 13px; color: var(--color-text-secondary); }
.snapshot { margin-block: var(--space-5); }
.snapshot strong { font-size: 19px; font-variant-numeric: tabular-nums; }
.cadence { text-transform: capitalize; }
.warnings, [role="alert"], .protected { color: var(--color-warning); }
.warnings, [role="alert"] { margin-block: var(--space-4); }
.filters { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(245px, 100%), 1fr)); gap: var(--space-2); }
.filters > * { width: 100%; min-width: 0; }
.categories { margin-top: var(--space-3); }
.categories button {
  background: transparent;
  color: var(--color-text-secondary);
  border-radius: var(--radius-md);
  font-size: 13px;
  padding: 6px 9px;
  cursor: pointer;
}
.categories button:hover, summary:hover { background: var(--colour-surface-overlay); }
.priorities button, .categories [aria-pressed="true"] { background: var(--color-accent-subtle); color: var(--color-text-primary); font-weight: 600; }
.categories span { margin-left: 4px; font-variant-numeric: tabular-nums; }
.results { min-height: 42px; }
details, article { border-top: 1px solid var(--glass-border); }
summary { cursor: pointer; padding: var(--space-4) var(--space-2); }
summary .check { font-weight: 600; }
summary strong, summary .muted { display: block; margin-left: var(--space-4); }
summary strong { color: var(--color-text-primary); margin-block: 3px; font-size: 15px; }
.evidence { padding: 0 var(--space-3) var(--space-4) var(--space-6); user-select: text; -webkit-user-select: text; }
.evidence p + p { margin-top: var(--space-2); }
article { padding-block: var(--space-3); margin-top: var(--space-3); }
article h2 { font-size: 14px; font-weight: 600; }
.excerpt { white-space: pre-wrap; }
code { display: block; margin-top: var(--space-2); font-size: 12px; }
.health :is(button, summary, select, input):focus-visible { outline: 2px solid var(--color-accent); outline-offset: 2px; }
</style>
