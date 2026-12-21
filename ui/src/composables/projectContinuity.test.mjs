import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { createPinia, setActivePinia } from 'pinia';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { mountSetup } from '../../test/setup.mjs';

const { default: ProjectContinuity } = await import('../components/ProjectContinuity.vue');
const { useMemoryStore } = await import('../stores/memories.ts');
const flush = () => new Promise(resolve => setImmediate(resolve));
const project = 'project:demo';
const review = {
  memory_id: 'task', title: 'Check both releases', evidence_id: 'receipt', evidence: 'First release verified',
  revision: 'version-1', remaining: 'Check both releases',
};
const report = (namespace, reviews = [review]) => ({
  namespace, generated_at: '2026-12-20T12:00:00Z', since: null, reviews, changes: [], open: [],
});

async function mount(t, handler, namespace = project) {
  setActivePinia(createPinia());
  const store = useMemoryStore();
  store.selectedNamespace = namespace;
  store.allNamespaces = ['global', project, 'project:other', 'tool:local', 'project:'];
  const calls = [];
  mockIPC((cmd, args) => { calls.push([cmd, args]); return handler(cmd, args); });
  const mounted = mountSetup(() => ProjectContinuity.setup({}, { expose() {} }));
  t.after(() => { mounted.unmount(); clearMocks(); });
  await flush();
  return { state: mounted.state, store, calls };
}

test('local checks and connection status stay independent and project reads require an explicit project', async t => {
  let offline = false;
  const { state, store, calls } = await mount(t, cmd => {
    if (offline) throw Error('private diagnostic');
    return cmd === 'cmd_local_reliability' ? { backup: 'Checked today', capture: null } : report(project);
  }, 'global');
  assert.deepEqual(state.projects.value, [project, 'project:other']);
  assert.deepEqual(state.local.value, { backup: 'Checked today', capture: null });
  store.connectionStatus = { backend: 'remote', connected: false, detail: 'private diagnostic' };
  assert.equal(state.connection.value, 'Remote · Disconnected');
  store.connectionStatusError = 'private diagnostic';
  assert.equal(state.connection.value, 'Unavailable');
  for (const namespace of ['tool:local', 'project:', '']) state.workspace.value = namespace;
  assert.deepEqual(calls.map(([cmd]) => cmd), ['cmd_local_reliability']);
  state.workspace.value = project;
  await flush();
  assert.deepEqual(calls.at(-1), ['cmd_continuity', { namespace: project }]);
  offline = true;
  state.refresh();
  await flush();
  assert.equal(state.local.value, null);
  assert.equal(state.report.value, null);
  assert.match(state.error.value, /Could not load/);
  assert.doesNotMatch(state.error.value, /private/);
});

test('switching projects drops old evidence and ignores late or mismatched reports', async t => {
  let finish;
  const { state, store } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_local_reliability') return { backup: null, capture: null };
    if (args.namespace === project) return new Promise(resolve => { finish = resolve; });
    return report('project:other');
  });
  state.workspace.value = 'project:other';
  await flush();
  finish(report(project));
  await flush();
  assert.equal(state.report.value.namespace, 'project:other');
  state.choose(review, 'partial');
  state.remaining.value = 'Private draft';
  store.selectedNamespace = 'project:wrong';
  await flush();
  assert.equal(state.report.value, null);
  assert.equal(state.pending.value, null);
  assert.equal(state.remaining.value, '');
  assert.match(state.error.value, /Could not load/);
});

test('partial completion requires a new next step and submits the displayed evidence exactly once', async t => {
  const next = 'Check the second release';
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_local_reliability') return { backup: null, capture: null };
    if (cmd === 'cmd_continuity') return writes.length
      ? { ...report(project, []), open: [{ id: review.memory_id, detail: next }] } : report(project);
    writes.push([cmd, args]);
    return true;
  });
  state.choose(review, 'partial');
  assert.equal(state.remaining.value, '');
  for (const text of ['', '   ', 'x'.repeat(401), 'two\nlines']) {
    state.remaining.value = text;
    await state.confirm();
  }
  assert.equal(writes.length, 0);
  state.remaining.value = `  ${next}  `;
  await Promise.all([state.confirm(), state.confirm()]);
  assert.deepEqual(writes, [['cmd_review_commitment', {
    namespace: project, memoryId: 'task', evidenceId: 'receipt', revision: 'version-1',
    action: 'partial', remaining: next,
  }]]);
  assert.equal(state.report.value.open[0].detail, next);
  state.choose(review, 'resolve');
  assert.equal(state.pending.value, null, 'a reviewed row cannot be reused');
});

test('opening a source checks its eligibility and cannot follow a move to another project', async t => {
  const { state, store } = await mount(t, (cmd, args) =>
    cmd === 'cmd_local_reliability' ? { backup: null, capture: null } : report(args.namespace));
  const opened = [];
  store.openDrawer = async (id, options) => { opened.push([id, options]); return true; };
  await state.openSource(review, 'memory_id');
  await state.openSource(review, 'evidence_id');
  assert.deepEqual(opened.map(([id]) => id), ['task', 'receipt']);
  assert.ok(opened.every(([, opts]) => opts.eligibleOnly && opts.namespace === project && opts.isCurrent()));
  state.workspace.value = 'project:other';
  assert.ok(opened.every(([, opts]) => !opts.isCurrent()));
});

test('full completion and keeping a commitment open require confirmation, with duplicate replies acknowledged', async t => {
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_local_reliability') return { backup: null, capture: null };
    if (cmd === 'cmd_continuity') return report(project);
    writes.push(args);
    return args.action !== 'keep';
  });
  state.choose(review, 'resolve');
  state.cancel();
  await state.confirm();
  assert.deepEqual(writes, []);
  state.choose(review, 'keep');
  await state.confirm();
  assert.match(state.message.value, /Already reviewed/);
  state.choose(review, 'resolve');
  assert.equal(writes.length, 1);
  await state.confirm();
  assert.match(state.message.value, /completed/);
  assert.deepEqual(writes.map(row => [row.action, row.remaining]), [['keep', null], ['resolve', null]]);
});

test('an uncertain decision clears the stale report and cannot be retried by refreshing', async t => {
  const { state, calls } = await mount(t, cmd => {
    if (cmd === 'cmd_local_reliability') return { backup: null, capture: null };
    if (cmd === 'cmd_continuity') return report(project);
    throw Error('private diagnostic');
  });
  state.choose(review, 'resolve');
  await state.confirm();
  assert.equal(state.report.value, null);
  assert.match(state.error.value, /Refresh/);
  assert.doesNotMatch(state.error.value, /private/);
  state.refresh();
  await flush();
  await state.confirm();
  assert.equal(calls.filter(([cmd]) => cmd === 'cmd_review_commitment').length, 1);
});

test('fact history requires selecting a known key and stays within the project', async t => {
  const key = 'backups.frequency';
  const { state, calls, store } = await mount(t, (cmd, args) => {
    if (cmd !== 'cmd_continuity') return {};
    return { ...report(args.namespace), fact_keys: [key],
      facts: args.factKey ? { key, status: 'supported', current: 'new',
        observations: [{ id: 'new', value: 'hourly' }, { id: 'old', value: 'daily' }] } : null };
  });
  await state.chooseFact('foreign');
  assert.equal(state.factKey.value, '');
  await state.chooseFact(key);
  assert.deepEqual(calls.at(-1), ['cmd_continuity', { namespace: project, factKey: key }]);
  assert.deepEqual(state.readings.value.map(i => i.value), ['hourly']);
  state.history.value = true;
  assert.deepEqual(state.readings.value.map(i => i.value), ['hourly', 'daily']);
  let opened;
  store.openDrawer = async (id, options) => { opened = { id, ...options }; };
  await state.openReading('old');
  assert.equal(opened.namespace, project);
  state.workspace.value = 'project:other';
  assert.equal(opened.isCurrent(), false);
  assert.equal(state.factKey.value, '');
  assert.equal(state.history.value, false);
  await flush();
  assert.deepEqual(state.readings.value, []);
});
