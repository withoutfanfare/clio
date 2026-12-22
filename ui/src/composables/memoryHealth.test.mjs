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
  assert.equal(view.categories.value.length, 7);
  assert.equal(view.counts.value.supersession, 0);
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

test('monthly checks for older facts are filterable', async t => {
  const fact = finding('revalidation', 'project:test', 'old');
  const view = await preview(t, () => ({ ...report, cadence: 'monthly', findings: [...report.findings, fact] }));
  assert.equal(view.labels.revalidation, 'Facts to verify');
  assert.equal(view.counts.value.revalidation, 1);
  view.category.value = 'revalidation';
  assert.deepEqual(view.filtered.value, [fact]);
});

test('conflicts and older follow-ups appear before duplicates without changing the saved order', async t => {
  const findings = [
    ...report.findings,
    finding('contradiction', 'project:test', 'fourth'),
    finding('contradiction', 'project:test-old', 'fifth'),
  ];
  const view = await preview(t, () => ({ ...report, findings }));
  const ids = () => view.filtered.value.map(f => f.records[0].id);
  assert.deepEqual(ids(), ['fourth', 'fifth', 'third', 'first', 'second']);
  assert.equal(findings[0].category, 'duplicate');
  view.workspace.value = 'project:test';
  assert.deepEqual(ids(), ['fourth', 'third', 'first']);
  await view.showPriority('follow_up');
  assert.deepEqual(ids(), ['third']);
  await view.showPriority('contradiction');
  assert.deepEqual(ids(), ['fourth']);
});

test('newer evidence can be reviewed weekly with or without a citing summary', async t => {
  const make = id => finding('supersession', 'project:test', id);
  const pair = make('older');
  pair.records.push({ ...make('newer').records[0], updated_at: '2026-12-19T00:00:00Z' });
  const summary = { ...make('summary-id').records[0], kind: 'summary', title: 'Project summary', excerpt: '' };
  const cited = { ...pair, records: [...pair.records, summary] };
  const view = await preview(t, () => ({
    ...report, cadence: 'weekly', findings: [...report.findings, pair, cited],
  }));
  assert.equal(view.labels.supersession, 'Newer evidence');
  assert.equal(view.counts.value.supersession, 2);
  view.category.value = 'supersession';
  assert.deepEqual(view.filtered.value, [pair, cited]);
  view.search.value = 'summary-id';
  assert.equal(view.counts.value.supersession, 1);
  assert.deepEqual(view.filtered.value[0].records.map(r => r.id), ['older', 'newer', 'summary-id']);
  assert.deepEqual(view.supersessionRoles, ['Earlier memory', 'Newer evidence', 'Project summary citing the earlier memory']);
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
  assert.deepEqual(view.categories.value, ['contradiction', 'follow_up', 'supersession', 'duplicate']);
  response = Error('private diagnostic');
  await view.refresh();
  assert.match(view.error.value, /Could not open/);
  assert.doesNotMatch(view.error.value, /private diagnostic/);
  assert.equal(view.filtered.value.length, 0);
  response = null;
  await view.refresh();
  assert.equal(view.report.value, null);
  assert.equal(view.error.value, '');
});

test('a workspace stays selected after its last finding clears', async t => {
  let data = report;
  const view = await preview(t, () => data);
  view.workspace.value = 'project:test';
  data = { ...report, findings: [report.findings[1]] };
  await view.refresh();
  assert.deepEqual(view.workspaces.value, ['project:test', 'project:test-old']);
  assert.equal(view.workspace.value, 'project:test');
  assert.equal(view.filtered.value.length, 0);
});
