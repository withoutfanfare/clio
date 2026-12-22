import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { mountSetup } from '../../test/setup.mjs';

const { default: Trial } = await import('../components/QualityTrial.vue');

test('the local trial balances questions, scores each answer once and clears results', t => {
  const { state, unmount } = mountSetup(() => Trial.setup({}, { expose() {} }));
  t.after(unmount);
  state.start();
  assert.equal(new Set(state.tasks.value.map(q => q.query)).size, 9);
  for (let i = 0; i < 9; i++) {
    const q = state.current.value;
    assert.equal(q.options.length, 2);
    assert.ok(q.options.includes(q.answer) && q.options.every(Boolean));
    if (q.variant === 'none') assert.deepEqual(q.notes, []);
    else assert.ok(q.notes.some(line => line.includes(q.answer)));
    state.choose(q.variant === 'none' ? null : q.answer);
    state.choose(null);
    assert.equal(state.results.value.length, i + 1);
    assert.equal(state.current.value, q);
    state.advance();
    state.advance();
    assert.equal(state.index.value, i + 1);
  }
  state.choose(null);
  assert.equal(state.results.value.length, 9);
  assert.deepEqual(state.totals.value.map(row => [row.correct, row.unsure]), [[0, 3], [3, 0], [3, 0]]);
  state.clear();
  assert.equal(state.results.value.length + state.tasks.value.length, 0);
});

test('advancing moves focus to the answers and finally the results', async t => {
  const { state, unmount } = mountSetup(() => Trial.setup({}, { expose() {} }));
  t.after(unmount);
  const focused = [];
  state.answers.value = { querySelector: () => ({ focus: () => focused.push('answer') }) };
  state.start();
  await Promise.resolve();
  for (let i = 0; i < 9; i++) {
    state.choose(null);
    state.advance();
    if (i === 8) {
      state.answers.value = null;
      state.resultsHeading.value = { focus: () => focused.push('results') };
    }
    await Promise.resolve();
  }
  assert.deepEqual(focused, [...Array(9).fill('answer'), 'results']);
});
