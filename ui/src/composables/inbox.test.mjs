import '../../test/setup.mjs';
import assert from 'node:assert/strict';
import test, { beforeEach } from 'node:test';
import { createPinia, setActivePinia } from 'pinia';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { mountSetup, memory } from '../../test/setup.mjs';
const { default: InboxView } = await import('../views/InboxView.vue');
beforeEach(() => { localStorage.clear(); setActivePinia(createPinia()); });
function review(overrides = {}) { return { id: 'review-one', proposal_revision: 'original', content: 'Original captured text', suggested_namespace: 'clio', suggested_kind: 'custom-kind', suggested_title: 'Review this', suggested_summary: null, suggested_tags: ['original'], suggested_importance: 3, suggested_confidence: 0.4, status: 'pending', created_at: '2026-09-04T12:00:00Z', source_route: 'desktop', source_ref: null, metadata: {}, reviewed_at: null, ...overrides }; }
async function setup(t, handler, withMount = false) {
  assert.ok(InboxView, 'An actionable review inbox is required');
  mockIPC((command, args) => {
    const result = handler(command, args);
    if (command !== 'cmd_inbox_groups') return result;
    // Standalone fixtures have one capture per group.
    return result.map(value => value.items ? value : { current: null, items: [value] });
  });
  const mounted = mountSetup(() => InboxView.setup({}, { expose() {} }));
  let active = true;
  const unmount = () => { if (active) { mounted.unmount(); active = false; } };
  t.after(() => { unmount(); clearMocks(); });
  await new Promise(resolve => setImmediate(resolve));
  mounted.state.selectItem(mounted.state.items.value[0]);
  return withMount ? { view: mounted.state, unmount } : mounted.state;
}

test('failed inbox approval retains the selected item and error', async t => {
  const view = await setup(t, command => { if (command === 'cmd_inbox_groups') return [review()]; throw new Error('offline'); });
  await view.approve();
  assert.equal(view.items.value.length, 1);
  assert.equal(view.selected.value.id, 'review-one');
  assert.match(view.error.value, /offline/);
});

test('suggestions are saved before approval and the confirmed server destination is shown', async t => {
  let saved = review();
  let resolved = false;
  const calls = [];
  const view = await setup(t, (command, args) => {
    calls.push(command);
    if (command === 'cmd_inbox_groups') return resolved ? [] : [saved];
    if (command === 'cmd_inbox_edit') {
      assert.equal(args.reviewId, 'review-one');
      assert.equal(args.namespace, 'explicit');
      saved = review({ suggested_namespace: 'server-confirmed', status: 'edited', proposal_revision: 'confirmed' });
      return saved;
    }
    if (command === 'cmd_inbox_approve') { assert.equal(args.expectedRevision, 'confirmed'); assert.equal(saved.suggested_namespace, 'server-confirmed'); resolved = true; return memory({ namespace: saved.suggested_namespace }); }
    throw new Error(command);
  });
  view.draft.value.namespace = 'explicit';
  assert.equal(view.dirty.value, true);
  await view.approve();
  assert.equal(calls.includes('cmd_inbox_approve'), false);
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(view.draft.value.namespace, 'server-confirmed');
  assert.equal(view.dirty.value, false);
  await view.approve();
  assert.equal(view.items.value.length, 0);
  assert.ok(calls.indexOf('cmd_inbox_edit') < calls.indexOf('cmd_inbox_approve'));
});

test('failed suggestion edits preserve the draft and block approval', async t => {
  const view = await setup(t, command => { if (command === 'cmd_inbox_groups') return [review()]; throw new Error('save failed'); });
  view.draft.value.title = 'Keep this draft';
  assert.equal(await view.saveSuggestions(), false);
  assert.equal(view.draft.value.title, 'Keep this draft');
  assert.equal(view.dirty.value, true);
  await view.approve();
  assert.equal(view.selected.value.id, 'review-one');
});

test('rejection requires deliberate confirmation and duplicate submissions are ignored', async t => {
  let rejected = false;
  let finish;
  let calls = 0;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return rejected ? [] : [review()];
    assert.equal(args.revision, 'original');
    if (command === 'cmd_inbox_reject') { calls++; return new Promise(resolve => { finish = () => { rejected = true; resolve(review({ status: 'rejected' })); }; }); }
    throw new Error(command);
  });
  await view.reject();
  assert.equal(calls, 0);
  assert.equal(view.confirmingReject.value, true);
  const first = view.reject();
  const duplicate = view.reject();
  assert.equal(calls, 1);
  finish();
  await Promise.all([first, duplicate]);
  assert.equal(view.items.value.length, 0);
});

test('a stale rejection uses the displayed comparison, refreshes and requires fresh confirmation', async t => {
  let revision = 'before';
  const sent = [];
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return [{ current: memory(), items: [review({ revision })] }];
    if (command === 'cmd_inbox_reject') {
      sent.push(args.revision);
      throw new Error('Comparison changed');
    }
    throw new Error(command);
  });
  await view.reject();
  revision = 'after';
  await view.reject();
  assert.deepEqual(sent, ['before']);
  assert.equal(view.selected.value.revision, 'after');
  assert.equal(view.confirmingReject.value, false);
  assert.match(view.error.value, /Comparison changed/);
  await view.reject();
  assert.equal(sent.length, 1);
});

test('confirmed approval refills the bounded inbox from the server', async t => {
  let resolved = false;
  let lists = 0;
  const view = await setup(t, command => {
    if (command === 'cmd_inbox_groups') { lists++; return [review(resolved ? { id: 'next-oldest' } : {})]; }
    if (command === 'cmd_inbox_approve') { resolved = true; return memory(); }
    throw new Error(command);
  });
  await view.approve();
  assert.equal(lists, 2);
  assert.deepEqual(view.items.value.map(item => item.id), ['next-oldest']);
  assert.equal(view.selected.value, null);
});

test('clearing an existing title sends an empty string without clearing unchanged nullable fields', async t => {
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return [review()];
    if (command === 'cmd_inbox_edit') {
      assert.deepEqual(args, { reviewId: 'review-one', expectedRevision: 'original', title: '' });
      return review({ suggested_title: '', status: 'edited' });
    }
    throw new Error(command);
  });
  view.draft.value.title = '';
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(view.draft.value.title, '');
  assert.equal(view.dirty.value, false);
});

test('failed suggestion drafts recover after leaving the inbox or restarting it', async t => {
  const handler = command => { if (command === 'cmd_inbox_groups') return [review()]; throw new Error('offline'); };
  const first = await setup(t, handler, true);
  first.view.draft.value.title = 'Recover this unsaved title';
  await first.view.saveSuggestions();
  first.unmount();
  setActivePinia(createPinia());
  const recovered = await setup(t, handler);
  assert.equal(recovered.draft.value.title, 'Recover this unsaved title');
  assert.equal(recovered.selected.value.id, 'review-one');
  assert.equal(recovered.dirty.value, true);
  assert.match(recovered.recoveryStatus.value, /recover/i);
});

test('a recovery missing from the bounded queue cannot be overwritten by another capture', async t => {
  const first = await setup(t, () => [review()], true);
  first.view.draft.value.namespace = 'unsaved-destination';
  first.unmount();
  const recovered = await setup(t, () => [review({ id: 'another' })]);
  assert.equal(recovered.selectItem(recovered.items.value[0]), false);
  assert.equal(recovered.selected.value, null);
  assert.match(recovered.recoveryStatus.value, /not.*loaded|unavailable/i);
  const stored = localStorage.getItem('clio-inbox-draft');
  assert.match(stored, /unsaved-destination/);
  assert.equal(recovered.discardRecovery(), true);
  assert.equal(localStorage.getItem('clio-inbox-draft'), null);
  assert.equal(recovered.selectItem(recovered.items.value[0]), true);
});

test('unreadable recovery storage is surfaced and blocks overwriting a possible draft', async t => {
  const getItem = localStorage.getItem;
  localStorage.getItem = key => { if (key === 'clio-inbox-draft') throw new Error('denied'); return getItem(key); };
  t.after(() => { localStorage.getItem = getItem; });
  const view = await setup(t, () => [review()]);
  assert.equal(view.selected.value, null);
  assert.match(view.recoveryError.value, /recover|read/i);
  assert.equal(view.selectItem(view.items.value[0]), false);
});

test('confirmed suggestion save clears its local recovery', async t => {
  const view = await setup(t, (command, args) => command === 'cmd_inbox_groups' ? [review()] : review({ suggested_title: args.title, status: 'edited' }));
  view.draft.value.title = 'Saved title';
  assert.ok(localStorage.getItem('clio-inbox-draft'));
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(localStorage.getItem('clio-inbox-draft'), null);
});

test('a save completing after navigation cannot erase a newer recovered draft', async t => {
  let finish;
  const first = await setup(t, command => {
    if (command === 'cmd_inbox_groups') return [review()];
    return new Promise(resolve => { finish = resolve; });
  }, true);
  first.view.draft.value.title = 'First draft';
  const saving = first.view.saveSuggestions();
  first.unmount();
  const reopened = await setup(t, () => [review()]);
  reopened.draft.value.title = 'Newer draft';
  finish(review({ suggested_title: 'First draft', status: 'edited' }));
  await saving;
  assert.match(localStorage.getItem('clio-inbox-draft'), /Newer draft/);
  assert.equal(reopened.draft.value.title, 'Newer draft');
});

test('unsupported recovery records remain intact until explicitly discarded', async t => {
  const stored = JSON.stringify({ version: 99, draft: { reviewId: 'old-review', edits: { title: 'Keep for recovery' } } });
  localStorage.setItem('clio-inbox-draft', stored);
  const view = await setup(t, () => [review()]);
  assert.equal(view.selected.value, null);
  assert.equal(localStorage.getItem('clio-inbox-draft'), stored);
  assert.equal(view.discardRecovery(), true);
  assert.equal(view.selectItem(view.items.value[0]), true);
});

test('oversized recovery writes retain the in-view draft and show a storage warning', async t => {
  const view = await setup(t, () => [review()]);
  view.draft.value.summary = 'x'.repeat(1_000_001);
  assert.equal(view.draft.value.summary.length, 1_000_001);
  assert.match(view.recoveryError.value, /unavailable.*keep.*open/i);
  assert.equal(localStorage.getItem('clio-inbox-draft'), null);
});

for (const action of ['approve', 'reject']) {
  test(`confirmed ${action} clears matching recovery and allows the next capture`, async t => {
    localStorage.setItem('clio-inbox-draft', JSON.stringify({ version: 1, draft: { reviewId: 'review-one', edits: { title: 'Saved title' } } }));
    let resolved = false;
    const view = await setup(t, command => {
      if (command === 'cmd_inbox_groups') return [review(resolved ? { id: 'next-oldest' } : { suggested_title: 'Saved title' })];
      resolved = true;
      return action === 'approve' ? memory() : review({ status: 'rejected' });
    });
    assert.equal(view.dirty.value, false);
    if (action === 'reject') await view.reject();
    await view[action]();
    assert.equal(localStorage.getItem('clio-inbox-draft'), null);
    assert.equal(view.selectItem(view.items.value[0]), true);
    assert.equal(view.selected.value.id, 'next-oldest');
  });
}

test('failed approval keeps recovery even when its suggestions already match the server', async t => {
  const stored = JSON.stringify({ version: 1, draft: { reviewId: 'review-one', edits: { title: 'Saved title' } } });
  localStorage.setItem('clio-inbox-draft', stored);
  const view = await setup(t, command => {
    if (command === 'cmd_inbox_groups') return [review({ suggested_title: 'Saved title' })];
    throw new Error('offline');
  });
  await view.approve();
  assert.equal(localStorage.getItem('clio-inbox-draft'), stored);
  assert.equal(view.selected.value.id, 'review-one');
  assert.match(view.error.value, /offline/);
});

test('a decision completing after navigation cannot clear a newer recovery', async t => {
  localStorage.setItem('clio-inbox-draft', JSON.stringify({ version: 1, draft: { reviewId: 'review-one', edits: { title: 'Saved title' } } }));
  let finish;
  const first = await setup(t, command => {
    if (command === 'cmd_inbox_groups') return [review({ suggested_title: 'Saved title' })];
    return new Promise(resolve => { finish = resolve; });
  }, true);
  const approving = first.view.approve();
  first.unmount();
  const reopened = await setup(t, () => [review({ suggested_title: 'Saved title' })]);
  reopened.draft.value.title = 'Newer recovery';
  finish(memory());
  await approving;
  assert.match(localStorage.getItem('clio-inbox-draft'), /Newer recovery/);
  assert.equal(reopened.draft.value.title, 'Newer recovery');
});

test('the selected comparison revision is required and a failed replacement leaves every proposal visible', async t => {
  const calls = [];
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return [{
      current: memory({ id: 'existing', content: 'Poll every 5 minutes.' }),
      items: [review({ revision: 'a' }), review({ id: 'other', revision: 'b', reason: 'possible_conflict', content: 'Poll every 15 minutes.' })],
    }];
    assert.equal(command, 'cmd_inbox_resolve');
    calls.push(args);
    throw new Error('comparison changed');
  });
  assert.equal(view.groups.value.length, 1);
  assert.equal(view.items.value.length, 2);
  assert.equal(view.selectItem(view.items.value[1]), true);
  assert.deepEqual(view.comparison.value, { prefix: 'Poll every ', previous: '5', proposed: '15', suffix: ' minutes.' });
  await view.resolveItem('supersede');
  assert.equal(calls.length, 0);
  await view.resolveItem('supersede');
  assert.deepEqual(calls, [{ reviewId: 'other', decision: 'supersede', revision: 'b' }]);
  assert.equal(view.items.value.length, 2);
  assert.match(view.error.value, /comparison changed/);
});

test('recording the same knowledge accepts one sighting and reloads its sibling', async t => {
  let accepted = false;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return [{
      current: memory({ id: 'existing' }),
      items: [...(accepted ? [] : [review({ revision: 'a' })]), review({ id: 'other', revision: 'b' })],
    }];
    assert.equal(command, 'cmd_inbox_resolve');
    assert.deepEqual(args, { reviewId: 'review-one', decision: 'same', revision: 'a' });
    accepted = true;
    return memory();
  });
  await view.resolveItem('same');
  assert.deepEqual(view.items.value.map(item => item.id), ['other']);
  assert.equal(view.selected.value, null);
});

test('a failed refresh after replacement withholds every stale sibling comparison until refresh succeeds', async t => {
  let replaced = false;
  let offline = true;
  const calls = [];
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') {
      if (replaced && offline) throw new Error('offline');
      return [{
        current: memory({ id: replaced ? 'new' : 'existing' }),
        items: [
          ...(!replaced ? [review({ revision: 'a' })] : []),
          review({ id: 'other', revision: replaced ? 'fresh' : 'b', metadata: { possible_duplicate_of: 'existing' } }),
        ],
      }];
    }
    calls.push(command);
    replaced = true;
    return memory({ id: 'new' });
  });
  await view.resolveItem('supersede');
  await view.resolveItem('supersede');
  assert.match(view.loadError.value, /offline/);
  assert.equal(view.selectItem(view.items.value[0]), true);
  assert.equal(view.selectedGroup.value.current, null);
  assert.equal(view.comparison.value, null);
  assert.ok(!view.selected.value.revision);
  await view.resolveItem('same');
  await view.approve();
  assert.deepEqual(calls, ['cmd_inbox_resolve']);
  offline = false;
  await view.load();
  assert.equal(view.selectedGroup.value.current.id, 'new');
  assert.equal(view.selected.value.revision, 'fresh');
});

test('more evidence merges by target, leaves other groups intact and reloads from the start after a decision', async t => {
  const cursors = [];
  let resolved = false;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_resolve') {
      assert.equal(args.reviewId, 'extra');
      resolved = true;
      return memory();
    }
    cursors.push(args.proposalCursor);
    const current = memory({ id: 'target' });
    if (args.proposalCursor) return [{ group_id: 'target', current, items: [review({ id: 'extra', revision: 'b' })] }];
    return [review({ id: 'other' }), { group_id: 'target', current, items: [review({ revision: 'a' })], next_cursor: resolved ? undefined : 'after-one' }];
  });
  assert.equal(view.unfinishedGroup.value.next_cursor, 'after-one');
  await view.load(view.unfinishedGroup.value.next_cursor);
  assert.deepEqual(view.items.value.map(item => item.id), ['other', 'review-one', 'extra']);
  assert.equal(view.groups.value.length, 2);
  assert.equal(view.unfinishedGroup.value, undefined);
  assert.equal(view.selectItem(view.items.value[2]), true);
  await view.resolveItem('same');
  assert.deepEqual(cursors, [undefined, 'after-one', undefined]);
  assert.deepEqual(view.items.value.map(item => item.id), ['other', 'review-one']);
});

test('a changed comparison between pages cannot be presented as current', async t => {
  const view = await setup(t, (_command, { proposalCursor }) => [{
    group_id: 'target',
    current: memory({ id: 'existing', updated_at: proposalCursor ? 'new' : 'old' }),
    items: [review({ id: String(proposalCursor), revision: 'a' })],
    next_cursor: 'after-one',
  }]);
  await view.load(view.unfinishedGroup.value.next_cursor);
  assert.match(view.loadError.value, /comparison changed/);
  assert.equal(view.comparison.value, null);
  assert.equal(view.selectedGroup.value.needsRefresh, true);
  assert.equal(view.items.value.length, 1);
});

test('saving suggestions on a later page keeps that capture open for its decision', async t => {
  const current = memory({ id: 'target' });
  const related = { metadata: { possible_duplicate_of: 'target' } };
  let title = 'Review this';
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_edit') { title = args.title; return review({ ...related, id: 'later', suggested_title: title, status: 'edited' }); }
    return [args.proposalCursor || args.reviewId === 'later'
      ? { group_id: 'target', current, items: [review({ ...related, id: 'later', suggested_title: title, revision: 'b' })] }
      : { group_id: 'target', current, items: [review({ ...related, revision: 'a' })], next_cursor: 'after-one' }];
  });
  await view.load(view.unfinishedGroup.value.next_cursor);
  assert.equal(view.selectItem(view.items.value[1]), true);
  view.draft.value.title = 'Better title';
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(view.selected.value?.id, 'later');
  assert.equal(view.selected.value.revision, 'b');
  assert.equal(view.draft.value.title, 'Better title');
  assert.equal(view.dirty.value, false);
});

test('a group with nothing left to load stops offering more evidence', async t => {
  const view = await setup(t, (_command, { proposalCursor }) => proposalCursor ? [] : [{ group_id: 'target', current: memory(), items: [review({ revision: 'a' })], next_cursor: 'after-one' }]);
  await view.load(view.unfinishedGroup.value.next_cursor);
  assert.equal(view.loadError.value, null);
  assert.equal(view.unfinishedGroup.value, undefined);
  assert.equal(view.items.value.length, 1);
});

test('comparison invalidation cancels a rejection until the group refreshes', async t => {
  let rejected = 0;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_reject') { rejected++; return review(); }
    return [{
      group_id: 'target',
      current: memory({ id: 'target', updated_at: args.proposalCursor ? 'changed' : 'original' }),
      items: [review({ revision: 'a' })],
      next_cursor: 'next',
    }];
  });
  await view.reject();
  assert.equal(view.confirmingReject.value, true);
  await view.load('next');
  assert.equal(view.confirmingReject.value, false);
  await view.reject();
  await view.reject();
  assert.equal(rejected, 0);
  assert.match(view.error.value, /refresh/i);
  await view.load();
  await view.reject();
  await view.reject();
  assert.equal(rejected, 1);
});

test('an earlier page is checked again before acting on an externally rejected proposal', async t => {
  let decisions = 0;
  const view = await setup(t, (command, args) => {
    if (command !== 'cmd_inbox_groups') { decisions++; return review(); }
    if (args.reviewId) return [];
    return [{
      group_id: 'target',
      current: memory({ id: 'target' }),
      items: [review({ id: args.proposalCursor ? 'second' : 'first', revision: 'a' })],
      next_cursor: args.proposalCursor ? undefined : 'after-first',
    }];
  });
  await view.load('after-first');
  assert.ok(view.selectedGroup.value.earlier.has('first'));
  await view.approve();
  assert.equal(decisions, 0);
  assert.match(view.error.value, /earlier capture changed/);
  assert.equal(view.selectedGroup.value.needsRefresh, true);
});

test('a changed earlier capture without a revision cannot overwrite somebody else’s edit', async t => {
  let edits = 0;
  const view = await setup(t, (command, args) => {
    if (command !== 'cmd_inbox_groups') { edits++; return review(); }
    return [{
      group_id: 'target',
      current: null,
      items: [review({ id: args.proposalCursor ? 'second' : 'first', revision: null,
        suggested_title: args.reviewId ? 'Changed elsewhere' : 'Initial' })],
      next_cursor: args.proposalCursor ? undefined : 'after-first',
    }];
  });
  await view.load('after-first');
  view.draft.value.title = 'My title';
  assert.equal(await view.saveSuggestions(), false);
  assert.equal(edits, 0);
  assert.equal(view.draft.value.title, 'My title');
  assert.match(view.error.value, /earlier capture changed/);
});

test('saving a new kind keeps the edited item visible even beyond the oldest 100 groups', async t => {
  const original = review({ metadata: { possible_duplicate_of: 'target' }, revision: 'rev' });
  const updated = { ...original, suggested_kind: 'decision', status: 'edited', revision: null };
  let edited = false;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_edit') { edited = true; return updated; }
    if (!edited) return [{ group_id: 'old', current: memory({ id: 'target' }), items: [original] }];
    if (args.reviewId === original.id) return [{ group_id: 'new', current: null, items: [updated] }];
    return Array.from({ length: 100 }, (_, i) => review({ id: String(i) }));
  });
  view.draft.value.kind = 'decision';
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(view.selected.value.id, original.id);
  assert.equal(view.selectedGroup.value.group_id, 'new');
  assert.equal(view.draft.value.kind, 'decision');
  assert.equal(view.dirty.value, false);
});

test('a conflict refresh keeps the draft and shows the conflicting server suggestion before retry', async t => {
  let current = review();
  let saves = 0;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return [current];
    assert.equal(command, 'cmd_inbox_edit');
    saves++;
    if (saves === 1) {
      assert.equal(args.expectedRevision, 'original');
      current = review({ suggested_title: 'Their title', suggested_summary: 'Their summary', proposal_revision: 'edited' });
      throw Error('The capture changed. Refresh to compare.');
    }
    assert.deepEqual(args, { reviewId: 'review-one', title: 'My title', expectedRevision: 'edited' });
    return review({ ...current, suggested_title: args.title, proposal_revision: 'saved' });
  });
  view.draft.value.title = 'My title';
  assert.equal(await view.saveSuggestions(), false);
  await view.load();
  assert.equal(view.draft.value.title, 'My title');
  assert.equal(view.draft.value.summary, 'Their summary');
  assert.deepEqual(view.serverValues.value, [{ field: 'title', value: 'Their title' }]);
  assert.equal(await view.saveSuggestions(), true);
  assert.equal(view.selected.value.proposal_revision, 'saved');
  assert.equal(localStorage.getItem('clio-inbox-draft'), null);
});

test('a restart retrieves a draft by ID even when its group is outside the first 100', async t => {
  localStorage.setItem('clio-inbox-draft', JSON.stringify({
    version: 1, draft: { reviewId: 'moved', edits: { title: 'Recovered title' } },
  }));
  const view = await setup(t, (_, { reviewId }) => reviewId === 'moved'
    ? [{ group_id: 'new', items: [review({ id: 'moved', suggested_kind: 'decision' })] }]
    : Array.from({ length: 100 }, (_, i) => review({ id: String(i) })));
  assert.equal(view.selected.value.id, 'moved');
  assert.equal(view.draft.value.title, 'Recovered title');
  assert.equal(view.draft.value.kind, 'decision');
  assert.equal(view.dirty.value, true);
});

test('refresh retains suggestions even if another reviewer has resolved the capture', async t => {
  let resolved = false;
  const view = await setup(t, () => resolved ? [] : [review()]);
  view.draft.value.title = 'Retain me';
  resolved = true;
  await view.load();
  assert.equal(view.selected.value, null);
  assert.equal(view.recovery.value.edits.title, 'Retain me');
  assert.match(localStorage.getItem('clio-inbox-draft'), /Retain me/);
});

test('a deleted match can be kept separately using its proposal revision', async t => {
  let resolved = false;
  const view = await setup(t, (command, args) => {
    if (command === 'cmd_inbox_groups') return resolved ? [] : [review({ missing_target: true })];
    assert.equal(command, 'cmd_inbox_resolve');
    assert.deepEqual(args, { reviewId: 'review-one', decision: 'separate', revision: 'original' });
    resolved = true;
    return memory();
  });
  await view.resolveItem('separate');
  assert.equal(view.items.value.length, 0);
  assert.ok(resolved);
});

for (const changed of [false, true]) {
  test(`keep separately submits the displayed revision for a ${changed ? 'changed twin' : 'live comparison'}`, async t => {
    let resolved = false;
    const view = await setup(t, (command, args) => {
      if (command === 'cmd_inbox_groups') return resolved ? [] : [review({
        changed_target: changed, revision: 'displayed',
        metadata: changed ? { canonical_memory_id: 'original' } : { possible_duplicate_of: 'target' },
      })];
      assert.equal(command, 'cmd_inbox_resolve');
      assert.deepEqual(args, { reviewId: 'review-one', decision: 'separate', revision: 'displayed' });
      resolved = true;
      return memory();
    });
    await view.approve();
    assert.ok(resolved);
  });
}

test('pending revival shows current reminder first and preserves older suggestions', async t => {
  const view = await setup(t, () => [review({ metadata: {
    attention: { explicitness: 'explicit', due_at: '2026-07-03' },
    additional_attention: [{ explicitness: 'suggested', due_at: '2026-07-01' }],
  } })]);
  assert.deepEqual(view.reminderDetails.value, ['Requested · Due 2026-07-03', 'Suggested · Due 2026-07-01']);
});

test('refresh retains a selected capture beyond the first evidence page', async t => {
  const current = memory({ id: 'existing' });
  const view = await setup(t, (command, args) => {
    assert.equal(command, 'cmd_inbox_groups');
    const later = args.proposalCursor || args.reviewId === 'later';
    return [{
      group_id: 'group', current, items: [review({ id: later ? 'later' : 'first' })],
      next_cursor: later ? undefined : 'after-first',
    }];
  });
  await view.load('after-first');
  view.selectItem(view.items.value.find(item => item.id === 'later'));
  await view.load();
  assert.equal(view.selected.value.id, 'later');
  assert.equal(view.items.value.length, 2);
});

test('a capture moved to a different group is reloaded once and focused on its new revision', async t => {
  let moved = false;
  const incoming = review({ id: 'moving', revision: 'current', suggested_title: 'Latest' });
  const view = await setup(t, (command, args) => {
    assert.equal(command, 'cmd_inbox_groups');
    if (args.proposalCursor) {
      moved = true;
      return [{ group_id: 'b', current: null, items: [incoming] }];
    }
    if (args.reviewId) {
      assert.equal(args.reviewId, 'moving');
      return [{ group_id: 'b', current: null, items: [incoming] }];
    }
    return [
      { group_id: 'a', current: null, items: [review({ id: 'first' }), ...(moved ? [] : [review({ id: 'moving', revision: 'old' })])] },
      { group_id: 'b', current: null, items: [review({ id: 'second' })], next_cursor: 'next' },
    ];
  });
  view.selectItem(view.items.value.find(item => item.id === 'moving'));
  await view.load('next');
  assert.equal(view.items.value.filter(item => item.id === 'moving').length, 1);
  assert.equal(view.selectedGroup.value.group_id, 'b');
  assert.equal(view.selected.value.revision, 'current');
  assert.equal(view.draft.value.title, 'Latest');
});

test('conflicting target snapshots cancel replacement confirmation on a focused refresh', async t => {
  let decisions = 0;
  let changed = true;
  const view = await setup(t, (command, args) => {
    if (command !== 'cmd_inbox_groups') { decisions++; return memory(); }
    const later = args.proposalCursor || args.reviewId;
    return [{
      group_id: 'b',
      current: memory({ id: 'target', updated_at: args.reviewId && changed ? 'new' : 'old' }),
      items: [review({ id: later ? 'later' : 'first', revision: 'revision' })],
      next_cursor: later ? undefined : 'next',
    }];
  });
  await view.load('next');
  view.selectItem(view.items.value[1]);
  await view.resolveItem('supersede');
  assert.equal(view.confirmingReplacement.value, true);
  await view.load();
  assert.equal(view.confirmingReplacement.value, false);
  assert.equal(view.selectedGroup.value.needsRefresh, true);
  await view.resolveItem('supersede');
  await view.resolveItem('supersede');
  assert.equal(decisions, 0);
  changed = false;
  await view.load();
  assert.equal(view.selected.value.id, 'later');
  assert.ok(!view.selectedGroup.value.needsRefresh);
});

for (const pending of [true, false]) {
  test(`moving a sibling never selects it when the current capture is ${pending ? 'pending' : 'resolved'}`, async t => {
    let moved = false;
    const sibling = review({ id: 'moving' });
    const view = await setup(t, (command, args) => {
      assert.equal(command, 'cmd_inbox_groups');
      if (args.proposalCursor) {
        moved = true;
        return [{ group_id: 'b', current: null, items: [sibling] }];
      }
      if (args.reviewId) return [];
      if (moved) return [
        ...(pending ? [{ group_id: 'a', current: null, items: [review()] }] : []),
        { group_id: 'b', current: null, items: [sibling] },
      ];
      return [
        { group_id: 'a', current: null, items: [review(), sibling] },
        { group_id: 'b', current: null, items: [review({ id: 'other' })], next_cursor: 'next' },
      ];
    });
    await view.load('next');
    assert.equal(view.selected.value?.id ?? null, pending ? 'review-one' : null);
    assert.equal(view.items.value.filter(item => item.id === 'moving').length, 1);
  });
}
