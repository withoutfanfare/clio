import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { mountSetup } from '../../test/setup.mjs';

const { default: MemoryHealthView } = await import('../views/MemoryHealthView.vue');

function finding(category, namespace, id) {
  return {
    category, namespace, reason: 'Compare statements', proposal: 'Review separately',
    records: [{ id, title: 'Sample', excerpt: 'Board refresh', source: 'fixture', kind: 'task',
      updated_at: '2026-12-18T00:00:00Z', importance: 5, open: true }],
  };
}
const report = {
  generated_at: '2026-12-19T00:00:00Z', cadence: 'historical', scanned: 32, namespaces: 2,
  warnings: ['Incomplete inventory'],
  findings: [
    finding('duplicate', 'project:test', 'first'),
    finding('duplicate', 'project:test-old', 'second'),
    finding('follow_up', 'project:test', 'third'),
  ],
};

async function preview(t, load) {
  const calls = [];
  mockIPC(command => { calls.push(command); return load(); });
  const mounted = mountSetup(() => MemoryHealthView.setup({}, { expose() {} }));
  t.after(() => {
    mounted.unmount();
    clearMocks();
    assert.ok(calls.length > 0 && calls.every(cmd => cmd === 'cmd_memory_health'));
  });
  await new Promise(resolve => setImmediate(resolve));
  return mounted.state;
}

test('health filters use exact workspaces and match evidence without reading live memories', async t => {
  const view = await preview(t, () => report);
  assert.equal(view.counts.value.duplicate, 2);
  assert.equal(view.categories.value.length, 5);
  view.workspace.value = 'project:test';
  view.search.value = 'REFRESH';
  assert.equal(view.counts.value.duplicate, 1);
  assert.equal(view.filtered.value.length, 2);
  view.category.value = 'follow_up';
  assert.equal(view.filtered.value[0].records[0].id, 'third');
  view.search.value = 'first';
  assert.equal(view.filtered.value.length, 0);
  view.clearFilters();
  assert.equal(view.filtered.value.length, 3);
});

test('refresh drops stale results and distinguishes a missing preview from failure', async t => {
  let response = report;
  const view = await preview(t, () => {
    if (response instanceof Error) throw response;
    return response;
  });
  view.category.value = 'repository';
  response = { ...report, cadence: 'weekly' };
  await view.refresh();
  assert.equal(view.category.value, '');
  assert.deepEqual(view.categories.value, ['duplicate', 'contradiction', 'follow_up']);
  response = Error('Unavailable');
  await view.refresh();
  assert.match(view.error.value, /Unavailable/);
  assert.equal(view.filtered.value.length, 0);
  response = null;
  await view.refresh();
  assert.equal(view.report.value, null);
  assert.equal(view.error.value, '');
});
