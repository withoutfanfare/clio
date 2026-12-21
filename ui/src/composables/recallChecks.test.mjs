import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { createPinia, setActivePinia } from 'pinia';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { mountSetup } from '../../test/setup.mjs';

const { default: RecallChecks } = await import('../components/RecallChecks.vue');
const namespace = 'project:demo';
const row = { id: 'one', check: { namespace, question: 'Backups?', expected: 'Daily' } };
const source = { memory_id: 'backup', updated_at: 'revision', title: 'Backups' };
const flush = () => new Promise(resolve => setImmediate(resolve));
async function mount(t, handler) {
  setActivePinia(createPinia());
  const events = [];
  mockIPC(handler);
  const mounted = mountSetup(() => RecallChecks.setup({ namespace }, { expose() {}, emit: e => events.push(e) }));
  t.after(() => { mounted.unmount(); clearMocks(); });
  await flush();
  return { ...mounted, events };
}

test('saving is local, replay never reports and confirming only sends identifiers', async t => {
  const writes = [];
  const { state, events } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_recall_checks') return [];
    if (cmd === 'cmd_save_recall_check') { assert.deepEqual(args.check, row.check); return row; }
    if (cmd === 'cmd_run_recall_check') return { outcome: 'missed', source, position: null };
    writes.push([cmd, args]);
    return true;
  });
  state.question.value = 'Backups?';
  state.expected.value = 'Daily ';
  await state.save();
  assert.equal(state.summary.value, '');
  const saved = state.rows.value[0];
  await state.run([saved]);
  assert.equal(state.summary.value, 'Answer shown in 0 of 1 checks run');
  assert.deepEqual(writes, []);
  await state.confirmGap(saved);
  await state.confirmGap(saved);
  assert.deepEqual(writes, [['cmd_report_gap', { gap: {
    namespace, check_id: 'one', kind: 'missed', memory_id: 'backup', updated_at: 'revision',
  } }]]);
  assert.deepEqual(events, ['reported']);
  await state.remove(saved);
  assert.equal(writes.length, 1);
  await state.remove(saved);
  assert.deepEqual(writes[1], ['cmd_remove_recall_check', { namespace, id: 'one' }]);
  assert.equal(state.rows.value.length, 0);
});

test('a missing phrase needs explicit confirmation and a displayed answer cannot be reported', async t => {
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_recall_checks') return [row, { id: 'two', check: { ...row.check, expected: 'Hourly' } }];
    if (cmd === 'cmd_run_recall_check') return args.check.expected === 'Daily'
      ? { outcome: 'present', source, position: 1 } : { outcome: 'not_found', source: null, position: null };
    writes.push(args);
    return true;
  });
  await state.run(state.rows.value);
  assert.equal(state.summary.value, 'Answer shown in 1 of 2 checks run');
  await state.confirmGap(state.rows.value[0]);
  assert.deepEqual(writes, []);
  await state.confirmGap(state.rows.value[1]);
  assert.deepEqual(writes, [{ gap: { namespace, check_id: 'two', kind: 'uncaptured' } }]);
});

test('a foreign example fails closed', async t => {
  const { state } = await mount(t, () => [{ ...row, check: { ...row.check, namespace: 'project:other' } }]);
  assert.equal(state.ready.value, false);
  assert.deepEqual(state.rows.value, []);
});

test('leaving the workspace cancels the remaining checks and ignores late answers', async t => {
  let finish;
  let calls = 0;
  const { state, unmount } = await mount(t, cmd => {
    if (cmd === 'cmd_recall_checks') return [row, { ...row, id: 'two' }];
    calls++;
    return new Promise(resolve => { finish = resolve; });
  });
  const running = state.run(state.rows.value);
  await flush();
  unmount();
  finish({ outcome: 'missed', source, position: null });
  await running;
  assert.equal(calls, 1);
  assert.deepEqual(state.results.value, {});
});

test('a confirmation follows its result and source revision across repeat runs', async t => {
  let result = { outcome: 'not_found', source: null, position: null };
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_recall_checks') return [row];
    if (cmd === 'cmd_run_recall_check') return result;
    writes.push(args.gap);
    return true;
  });
  const saved = state.rows.value[0];
  await state.run([saved]);
  await state.confirmGap(saved);
  result = { outcome: 'missed', position: null, source };
  await state.run([saved]);
  await state.confirmGap(saved);
  assert.deepEqual(writes.map(g => g.kind), ['uncaptured', 'missed']);
  for (const outcome of ['present', 'incomplete']) {
    result = { outcome, position: 1, source };
    await state.run([saved]);
    assert.equal(state.wasReported(saved), false);
    await state.confirmGap(saved);
  }
  result = { outcome: 'missed', position: null, source: { ...source, updated_at: 'later' } };
  await state.run([saved]);
  assert.equal(state.wasReported(saved), false);
  await state.confirmGap(saved);
  assert.equal(state.wasReported(saved), true);
  result = { outcome: 'missed', position: null, source };
  await state.run([saved]);
  assert.equal(state.wasReported(saved), true);
  await state.confirmGap(saved);
  assert.equal(writes.length, 3);
  assert.equal(writes[2].updated_at, 'later');
});
