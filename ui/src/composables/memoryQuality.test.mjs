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
function weeks() {
  return Array.from({ length: 9 }, (_, i) => ({
    start: new Date(Date.UTC(2026, 10, 9 + i * 7)).toISOString().slice(0, 10),
    partial: i === 8, sessions: 3, shown: 7, repeats: 1, measured: 0, estimated_tokens: 0,
    useful: 0, unhelpful: 0, stale: 0, wrong: 0,
  }));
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
  assert.deepEqual(state.visibleWeeks.value, [], 'older backends have no weekly history');
  assert.equal(state.deliveryCount.value, null);
  assert.equal(state.ratings.value.some(([key]) => key === 'unhelpful'), false);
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

test('Not helpful counts a rating without marking an accurate suggestion wrong or stale', async t => {
  const data = { ...report(), weeks: weeks(), unhelpful: 0 };
  data.recent[0].delivery_id = 'receipt-1';
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_memory_quality') return structuredClone(data);
    writes.push(args);
    data.unhelpful = 1;
    data.weeks.at(-1).unhelpful = 1;
    data.recent[0].verdict = args.verdict;
    return true;
  });
  assert.ok(state.ratings.value.some(([key]) => key === 'unhelpful'));
  assert.equal(state.hasUnrated.value, true);
  await state.respond(state.report.value.recent[0], 'unhelpful');
  assert.deepEqual(writes, [{ memoryId: item.id, updatedAt: item.updated_at, deliveryId: 'receipt-1', verdict: 'unhelpful' }]);
  assert.equal(state.ratingCount.value, 1);
  assert.equal(state.hasUnrated.value, false);
  const current = state.visibleWeeks.value[0];
  assert.equal(current.coverage, '1 / 7');
  assert.equal(current.usefulRatio, '0 / 1');
  assert.equal(current.unhelpfulCount, '1');
  assert.equal(current.staleCount, '0');
  assert.equal(current.wrongCount, '0');
});

test('ratings use the displayed receipt while mute preferences stay independent of delivery', async t => {
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_memory_quality') return {
      ...report(), weeks: weeks(), recent: [{ ...item, delivery_id: `receipt-${writes.length}` }],
    };
    writes.push(args);
    return true;
  });
  for (const verdict of ['useful', 'wrong', 'stale', 'mute', 'unmute']) {
    await state.respond(state.report.value.recent[0], verdict);
  }
  assert.deepEqual(writes.map(w => w.deliveryId), ['receipt-0', 'receipt-1', 'receipt-2', undefined, undefined]);
});

test('muted memories without a delivery retain source ratings and unmute but cannot rate relevance', async t => {
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_memory_quality') return {
      ...report(), weeks: weeks(), recent: [{ ...item, delivery_id: null, shown_at: null, muted: true }],
    };
    writes.push(args);
    return true;
  });
  const muted = state.report.value.recent[0];
  assert.deepEqual(state.ratingsFor(muted).map(([key]) => key), ['useful', 'wrong', 'stale']);
  await state.respond(muted, 'unhelpful');
  await state.respond(muted, 'wrong');
  await state.respond(state.report.value.recent[0], 'unmute');
  assert.deepEqual(writes.map(w => w.verdict), ['wrong', 'unmute']);
  assert.ok(writes.every(write => !('deliveryId' in write)));
});

test('Rate suggestions focuses the existing review without a second request and ignores undelivered memories', async t => {
  let reads = 0;
  const { state } = await mount(t, () => {
    reads++;
    return { ...report(), weeks: weeks(), recent: [{ ...item, shown_at: reads === 1 ? item.shown_at : null }] };
  });
  const calls = [];
  state.review.value = {
    open: false,
    querySelector(selector) {
      assert.equal(selector, 'summary');
      assert.equal(this.open, true);
      return {
        focus: options => calls.push(['focus', options]),
        scrollIntoView: options => calls.push(['scroll', options]),
      };
    },
  };
  assert.equal(state.hasUnrated.value, true);
  state.openReview();
  assert.deepEqual(calls, [['focus', { preventScroll: true }], ['scroll', { block: 'start' }]]);
  assert.equal(reads, 1);
  await state.refresh();
  assert.equal(state.hasUnrated.value, false);
});

test('weekly history separates partial weeks, coverage and measured volume without inferring usefulness', async t => {
  const history = weeks();
  Object.assign(history[7], { useful: 2, stale: 1, wrong: 1, measured: 3, estimated_tokens: 1345 });
  Object.assign(history[6], { stale: 1 });
  const { state } = await mount(t, () => ({ ...report(), useful: 99, weeks: history }));
  const [current, last, previous] = state.visibleWeeks.value;
  assert.equal(state.visibleWeeks.value.length, 3);
  assert.deepEqual(state.visibleWeeks.value.map(w => w.label), ['In progress', 'Last full week', 'Week before']);
  assert.equal(current.date, '4 Jan 2027');
  assert.equal(current.usefulRatio, 'Unknown');
  assert.equal(current.staleCount, '—');
  assert.equal(current.wrongCount, '—');
  assert.equal(current.coverage, '0 / 7');
  assert.equal(current.tokens, 'Unknown');
  assert.equal(last.usefulRatio, '2 / 4');
  assert.equal(last.coverage, '4 / 7');
  assert.equal(last.agents, null, 'older weekly reports cannot identify agent ratings');
  assert.equal(last.split, null, 'older weekly reports cannot identify routine repeats');
  assert.equal(last.repeatRate, '14.3% (1 / 7)');
  assert.equal(last.tokens, '1,345');
  assert.equal(last.measured, 3);
  assert.equal(last.perSession, '2.3');
  assert.equal(previous.usefulRatio, '0 / 1');
  assert.equal(previous.wrongCount, '0');
  state.expanded.value = true;
  assert.equal(state.visibleWeeks.value.length, 9);
  assert.equal(state.visibleWeeks.value.at(-1).start, '2026-11-09');
  assert.equal(history[0].start, '2026-11-09');
});

test('a corrected rating counts once per suggestion and twice in submissions', async t => {
  let writes = 0;
  const { state } = await mount(t, cmd => {
    if (cmd === 'cmd_quality_feedback') {
      writes++;
      return true;
    }
    return {
      ...report(), weeks: weeks(), shown: 1, useful: Number(writes > 0), unhelpful: Number(writes === 2),
      recent: [{ ...item, delivery_id: 'unchanged-receipt' }],
      rated_deliveries: { useful: Number(writes === 1), unhelpful: Number(writes === 2), wrong: 0, stale: 0 },
    };
  });
  assert.equal(state.deliveryCount.value, 0);
  await state.respond(state.report.value.recent[0], 'useful');
  assert.equal(state.deliveryCount.value, 1);
  await state.respond(state.report.value.recent[0], 'unhelpful');
  assert.equal(state.deliveryCount.value, 1);
  assert.equal(state.report.value.rated_deliveries.useful, 0);
  assert.equal(state.report.value.rated_deliveries.unhelpful, 1);
  assert.equal(state.ratingCount.value, 2);
});

test('four-week comparison uses totals, skips the partial week and counts only measured suggestions for tokens', async t => {
  const history = weeks();
  Object.assign(history[8], { shown: 200, useful: 100, measured: 100, estimated_tokens: 700 });
  Object.assign(history[7], { shown: 9, useful: 3, wrong: 1, repeats: 3, measured: 4, estimated_tokens: 500 });
  Object.assign(history[6], { shown: 1, unhelpful: 1, repeats: 0, measured: 1, estimated_tokens: 100 });
  Object.assign(history[0], { useful: 1, stale: 1 });
  const { state } = await mount(t, () => ({ ...report(), weeks: history }));
  const [latest, prior] = state.comparison.value;
  assert.equal(latest.start, '7 Dec 2026');
  assert.equal(latest.coverage, '20.8% (5 / 24)');
  assert.equal(latest.useful, '60% (3 / 5)');
  assert.equal(latest.repeats, '20.8% (5 / 24)');
  assert.equal(latest.tokens, '120');
  assert.equal(latest.measured, 5);
  assert.equal(prior.start, '9 Nov 2026');
  assert.equal(prior.coverage, '7.1% (2 / 28)');
  assert.equal(prior.useful, '50% (1 / 2)');
  assert.equal(prior.tokens, 'Not measured');
});

test('four-week comparison distinguishes no ratings, no deliveries and too few complete weeks', async t => {
  const history = weeks();
  for (const week of history.slice(0, 4)) Object.assign(week, { shown: 0, repeats: 0, sessions: 0 });
  const { state } = await mount(t, (_, { namespace }) => ({
    ...report(namespace), weeks: namespace ? history.slice(1) : history,
  }));
  const [latest, prior] = state.comparison.value;
  assert.equal(latest.coverage, '0% (0 / 28)');
  assert.equal(latest.useful, 'No ratings');
  assert.equal(prior.coverage, null);
  state.workspace.value = 'project:new';
  await flush();
  assert.deepEqual(state.comparison.value, []);
});

test('agent coverage and usefulness survive a desktop correction without doubling the overall count', async t => {
  const history = weeks();
  Object.assign(history[8], { shown: 1, sessions: 1, repeats: 0, unhelpful: 1, agent_rated: 1, agent_useful: 1 });
  const { state } = await mount(t, () => ({ ...report(), weeks: history }));
  const current = state.visibleWeeks.value[0];
  assert.equal(current.usefulRatio, '0 / 1');
  assert.equal(current.coverage, '1 / 1');
  assert.deepEqual(current.agents, { useful: '1 / 1', coverage: '1 / 1' });
});

test('weekly agent figures are included once while 30-day submissions count every correction', async t => {
  const history = weeks();
  Object.assign(history[8], {
    useful: 3, unhelpful: 1, wrong: 1, agent_rated: 3, agent_useful: 2,
    repeats: 3, background_shown: 5, background_repeats: 2,
  });
  Object.assign(history[7], {
    useful: 1, agent_rated: 0, agent_useful: 0, background_shown: 0, background_repeats: 0,
  });
  Object.assign(history[6], {
    useful: 2, agent_rated: null, agent_useful: null, background_shown: 7, background_repeats: 1,
  });
  const { state } = await mount(t, () => ({ ...report(), weeks: history, useful: 11, wrong: 2 }));
  const [current, last, prior] = state.visibleWeeks.value;
  assert.equal(state.ratingCount.value, 13);
  assert.equal(current.usefulRatio, '3 / 5');
  assert.equal(current.coverage, '5 / 7');
  assert.deepEqual(current.agents, { useful: '2 / 3', coverage: '3 / 7' });
  assert.equal(current.repeatRate, '42.9% (3 / 7)');
  assert.deepEqual(current.split, { routine: '40% (2 / 5)', other: '50% (1 / 2)' });
  assert.deepEqual(last.agents, { useful: 'Unknown', coverage: '0 / 7' });
  assert.deepEqual(last.split, { routine: null, other: '14.3% (1 / 7)' });
  assert.equal(prior.agents, null);
  assert.deepEqual(prior.split, { routine: '14.3% (1 / 7)', other: null });
});

test('weekly rows follow the workspace and never divide by zero in a quiet project', async t => {
  const { state } = await mount(t, (_, { namespace }) => ({
    ...report(namespace),
    weeks: namespace ? weeks().map(w => ({ ...w, shown: 0, sessions: 0, repeats: 0 })) : weeks(),
  }));
  state.expanded.value = true;
  state.workspace.value = 'project:quiet';
  await flush();
  assert.equal(state.expanded.value, false);
  assert.equal(state.weeks.value.some(w => w.shown), false);
  assert.equal(state.hasWeeklyData.value, false);
  assert.ok(state.weeks.value.every(w => w.perSession === 'Unknown' && w.usefulRatio === 'Unknown' && w.repeatRate === null));
});

test('reported misses remain visible in quiet weeks and missing counts are unknown', async t => {
  const history = weeks().map(w => ({ ...w, shown: 0, sessions: 0, repeats: 0 }));
  history[8].missed = 2;
  history[7].missed = 0;
  const { state } = await mount(t, () => ({ ...report(), weeks: history }));
  assert.equal(state.hasWeeklyData.value, true);
  assert.deepEqual(state.visibleWeeks.value.map(w => w.missedCount), ['2', '0', 'Unknown']);
  assert.ok(state.visibleWeeks.value.every(w => w.usefulRatio === 'Unknown'));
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

test('opening a newly archived memory explains its absence and refreshes the report', async t => {
  let reads = 0;
  const { state } = await mount(t, cmd => {
    if (cmd === 'cmd_get') return { ...item, archived_at: '2026-12-15T01:00:00Z' };
    assert.equal(cmd, 'cmd_memory_quality');
    reads++;
    return { ...report(), recent: reads === 1 ? [item] : [] };
  });
  await state.viewMemory(item);
  assert.match(state.message.value, /no longer be available/);
  assert.equal(reads, 2);
  assert.deepEqual(state.report.value.recent, []);
});

test('incomplete needs a delivery and stays separate from a miss or no capture', async t => {
  const data = { ...report(), weeks: weeks(), uncaptured: 2, missed: 3, incomplete: 0,
    rated_deliveries: { useful: 0, unhelpful: 0, stale: 0, wrong: 0, incomplete: 0 } };
  Object.assign(data.weeks.at(-1), { incomplete: 0, missed: 3, uncaptured: 2 });
  const writes = [];
  const { state } = await mount(t, (cmd, args) => {
    if (cmd === 'cmd_memory_quality') return structuredClone(data);
    writes.push(args);
    data.incomplete = data.rated_deliveries.incomplete = data.weeks.at(-1).incomplete = 1;
    return true;
  });
  assert.equal(state.deliveryCount.value, 0);
  await state.respond(state.report.value.recent[0], 'incomplete');
  assert.equal(writes.length, 0);
  data.recent[0].delivery_id = 'receipt';
  await state.refresh();
  await state.respond(state.report.value.recent[0], 'incomplete');
  assert.deepEqual(writes, [{ memoryId: item.id, updatedAt: item.updated_at, deliveryId: 'receipt', verdict: 'incomplete' }]);
  assert.equal(state.ratingCount.value, 1);
  assert.equal(state.deliveryCount.value, 1);
  const week = state.visibleWeeks.value[0];
  assert.deepEqual([week.incompleteCount, week.missedCount, week.uncapturedCount], ['1', '3', '2']);
  assert.equal(week.coverage, '1 / 7');
});

test('learnt items refresh after a drawer edit and reject foreign captures', async t => {
  let learnt = [{ ...item, importance: 3 }];
  const { state, store } = await mount(t, () => ({ ...report(item.namespace), learnt }), item.namespace);
  store.drawerOpen = true;
  await flush();
  learnt = [{ ...item, importance: 4 }];
  store.drawerOpen = false;
  await flush();
  assert.equal(state.report.value.learnt[0].importance, 4);
  learnt = [{ ...item, namespace: 'project:other' }];
  await state.refresh();
  assert.equal(state.report.value, null);
});

for (const saved of [true, false]) {
  test(`gap confirmation waits for a pending rating and keeps its ${saved ? 'success' : 'warning'} visible`, async t => {
    let resolve;
    let reads = 0;
    const { state } = await mount(t, (cmd, args) => {
      if (cmd === 'cmd_memory_quality') {
        reads++;
        return { ...report(args.namespace), missed: reads - 1 };
      }
      return new Promise(done => { resolve = done; });
    }, item.namespace);
    const response = state.respond(state.report.value.recent[0], 'useful');
    await flush();
    await state.gapReported();
    assert.equal(reads, 1);
    resolve(saved);
    await response;
    assert.equal(reads, 2);
    assert.equal(state.report.value.missed, 1);
    if (saved) assert.equal(state.message.value, 'Rating saved.');
    else assert.match(state.error.value, /Could not confirm/);
  });
}
