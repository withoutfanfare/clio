import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { createPinia, setActivePinia } from 'pinia';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { mountSetup } from '../../test/setup.mjs';

const { default: MemoryQuality } = await import('../components/MemoryQuality.vue');
const { useMemoryStore } = await import('../stores/memories.ts');
const flush = () => new Promise(resolve => setImmediate(resolve));
const item = {
  id: '018f675c-379a-70cd-813d-000000000001', namespace: 'project:one', title: 'Audit logs',
  updated_at: '2026-12-10T00:00:00Z', shown_at: '2026-12-12T00:00:00Z',
  reason: 'Relevant knowledge', source: 'fixture', muted: false, verdict: null,
};
function report(namespace = null) {
  return { namespace, shown: 22, useful: 0, wrong: 0, stale: 0, measured: 0,
    recent: [{ ...item, namespace: namespace || item.namespace }] };
}
async function mount(t, handler, namespace = null) {
  setActivePinia(createPinia());
  const store = useMemoryStore();
  store.selectedNamespace = namespace;
  mockIPC(handler);
  const mounted = mountSetup(() => MemoryQuality.setup({}, { expose() {} }));
  t.after(() => { mounted.unmount(); clearMocks(); });
  await flush();
  return { state: mounted.state, store };
}

test('suggestions do not imply usefulness and opening a memory checks eligibility and scope', async t => {
  const { state, store } = await mount(t, (cmd, args) => {
    assert.equal(cmd, 'cmd_memory_quality');
    assert.deepEqual(args, { namespace: item.namespace });
    return report(item.namespace);
  }, item.namespace);
  assert.equal(state.ratingCount.value, 0);
  assert.equal(state.report.value.shown, 22);
  let opened;
  store.openDrawer = async (id, options) => { opened = { id, ...options }; return true; };
  await state.viewMemory(item);
  assert.equal(opened.eligibleOnly, true);
  assert.equal(opened.namespace, item.namespace);
  assert.equal(opened.id, item.id);
  assert.equal(opened.isCurrent(), true);
  await state.refresh();
  assert.equal(opened.isCurrent(), false);
});

test('quick changes of workspace ignore late and out-of-scope responses', async t => {
  let resolveOld;
  const { state } = await mount(t, (_, args) => {
    if (args.namespace === 'project:old') return new Promise(resolve => { resolveOld = resolve; });
    if (args.namespace === 'project:bad') return { ...report('project:bad'), recent: [item] };
    return report(args.namespace);
  });
  state.workspace.value = 'project:old';
  await flush();
  assert.equal(state.report.value, null);
  state.workspace.value = 'project:new';
  await flush();
  resolveOld(report('project:old'));
  await flush();
  assert.equal(state.report.value.namespace, 'project:new');
  state.workspace.value = 'project:bad';
  await flush();
  assert.equal(state.report.value, null);
  assert.match(state.error.value, /Could not load/);
});

test('feedback submits one versioned write and refreshes before another rating or mute', async t => {
  let data = report();
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_memory_quality') return data;
    assert.equal(cmd, 'cmd_quality_feedback');
    writes.push(args);
    const recent = data.recent[0];
    data = args.verdict === 'useful'
      ? { ...data, useful: 1, recent: [{ ...recent, verdict: 'useful' }] }
      : { ...data, recent: [{ ...recent, muted: args.verdict === 'mute' }] };
    return true;
  });
  const original = state.report.value.recent[0];
  await Promise.all([state.respond(original, 'useful'), state.respond(original, 'wrong')]);
  await state.respond(original, 'stale');
  assert.deepEqual(writes, [{ memoryId: item.id, updatedAt: item.updated_at, verdict: 'useful' }]);
  assert.equal(state.ratingCount.value, 1);
  await state.respond(state.report.value.recent[0], 'mute');
  assert.equal(state.report.value.recent[0].muted, true);
  await state.respond(state.report.value.recent[0], 'unmute');
  assert.equal(state.report.value.recent[0].muted, false);
});

test('offline reads can be retried but an uncertain write is never resubmitted', async t => {
  let offline = true;
  let writes = 0;
  const { state } = await mount(t, cmd => {
    if (cmd === 'cmd_quality_feedback') writes++;
    if (offline) throw new Error('private diagnostic');
    return report();
  });
  assert.equal(state.report.value, null);
  assert.doesNotMatch(state.error.value, /private diagnostic/);
  offline = false;
  await state.refresh();
  offline = true;
  await state.respond(state.report.value.recent[0], 'stale');
  assert.equal(state.report.value, null);
  assert.match(state.error.value, /Could not confirm/);
  offline = false;
  await state.refresh();
  assert.equal(writes, 1);
  assert.equal(state.error.value, '');
});
