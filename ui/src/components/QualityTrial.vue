<script setup lang="ts">
import { computed, nextTick, ref } from "vue";
import { SButton } from "@stuntrocket/ui";
import samples from "@/utils/qualityTrial";

const variants = ["none", "before", "after"] as const;
type Variant = typeof variants[number];
const names = { none: "No recall", before: "Earlier recall", after: "Revised recall" };
const alternatives = [
  "Listen on port 80.", "Stop after 3 attempts.", "TTL is 60 seconds.",
  "The first incident was a power cut.", "Initially we used MariaDB.", "The first trial was called Finch.",
  "The current timeout is 503 seconds.", "Use region west-507 for production.", "Use builds/current/511 now.",
];

function shuffle<T>(values: T[]) {
  const copy = [...values];
  for (let i = copy.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [copy[i], copy[j]] = [copy[j], copy[i]];
  }
  return copy;
}

function round() {
  // Assign one fact, one historical question and one changing fact per arm.
  return shuffle([0, 3, 6].flatMap(offset => shuffle([...variants]).map((variant, n) => {
    const sample = samples[offset + n];
    return {
      variant, query: sample.query, answer: sample.answer,
      notes: variant === "none" ? [] : sample[variant],
      options: shuffle([sample.answer, alternatives[offset + n]]),
    };
  })));
}

const tasks = ref<ReturnType<typeof round>>([]);
const results = ref<{ variant: Variant; correct: boolean; unsure: boolean; seconds: number }[]>([]);
const index = ref(0);
const current = computed(() => tasks.value[index.value]);
const answered = computed(() => results.value.length > index.value);
const totals = computed(() => variants.map(variant => {
  const group = results.value.filter(r => r.variant === variant);
  return {
    label: names[variant], correct: group.filter(r => r.correct).length,
    unsure: group.filter(r => r.unsure).length,
    seconds: group.reduce((sum, r) => sum + r.seconds, 0).toFixed(1),
  };
}));
const answers = ref<HTMLElement | null>(null);
const resultsHeading = ref<HTMLElement | null>(null);
function focusStep() {
  void nextTick(() => {
    const target = answers.value?.querySelector<HTMLButtonElement>("button:enabled") ?? resultsHeading.value;
    target?.focus();
  });
}
let started = 0;
function start() {
  index.value = 0;
  results.value = [];
  tasks.value = round();
  focusStep();
  started = performance.now();
}
function choose(answer: string | null) {
  const task = current.value;
  if (!task || answered.value) return;
  const now = performance.now();
  results.value.push({ variant: task.variant, correct: answer === task.answer, unsure: answer === null, seconds: (now - started) / 1000 });
}
function advance() {
  if (!answered.value) return;
  index.value++;
  focusStep();
  started = performance.now();
}
function clear() {
  index.value = 0;
  tasks.value = [];
  results.value = [];
}
</script>

<template>
  <details class="trial" @toggle="!($event.target as HTMLDetailsElement).open && clear()">
    <summary>Try a recall comparison</summary>
    <template v-if="!tasks.length">
      <p>Answer nine questions about fictional projects. Each has either no notes or a saved example from one of two versions of Clio. The version is hidden until the end.</p>
      <p>Time starts when you begin. Closing this exercise clears your results. Nothing is sent or stored.</p>
      <SButton size="sm" @click="start">Begin comparison</SButton>
    </template>
    <template v-else-if="current">
      <div aria-live="polite" aria-atomic="true">
        <p>Question {{ index + 1 }} of {{ tasks.length }}</p>
        <strong>{{ current.query }}</strong>
        <ul v-if="current.notes.length"><li v-for="line in current.notes" :key="line">{{ line }}</li></ul>
        <p v-else>No notes available for this question.</p>
      </div>
      <div ref="answers" class="answers">
        <SButton v-for="option in current.options" :key="option" size="sm" variant="secondary" :disabled="answered" @click="choose(option)">{{ option }}</SButton>
        <SButton size="sm" variant="secondary" :disabled="answered" @click="choose(null)">I’m unsure</SButton>
      </div>
      <SButton v-if="answered" size="sm" @click="advance">{{ results.length === tasks.length ? "Show results" : "Next question" }}</SButton>
      <button class="clear" @click="clear">End and discard</button>
    </template>
    <template v-else>
      <h3 ref="resultsHeading" tabindex="-1">Your results for this exercise</h3>
      <table>
        <thead><tr><th>Context</th><th>Correct</th><th>Unsure</th><th>Time</th></tr></thead>
        <tbody><tr v-for="row in totals" :key="row.label">
          <th scope="row">{{ row.label }}</th><td>{{ row.correct }} / 3</td><td>{{ row.unsure }}</td><td>{{ row.seconds }}s</td>
        </tr></tbody>
      </table>
      <p>Each version used different questions. This small sample measures your answers here. It cannot establish how well an agent performs on real projects.</p>
      <SButton size="sm" variant="secondary" @click="clear">Clear results</SButton>
    </template>
  </details>
</template>

<style scoped>
.trial { margin-block: var(--space-4); padding-block: var(--space-3); border-block: 1px solid var(--glass-border); }
summary, .clear { cursor: pointer; }
summary, strong, th { font-weight: 600; }
p, ul, .clear { color: var(--color-text-secondary); font-size: 13px; margin-block: var(--space-3); }
ul { padding-left: var(--space-4); list-style: disc; }
li { margin-block: var(--space-2); }
.answers { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.answers button { white-space: normal; height: auto; padding: var(--space-2); }
table { width: 100%; max-width: 32rem; font-variant-numeric: tabular-nums; font-size: 13px; }
td, th { padding-block: var(--space-2); text-align: start; }
.clear { text-decoration: underline; }
</style>
