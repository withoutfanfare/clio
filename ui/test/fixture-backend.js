// Synthetic data only. Loaded solely by fixture-server.mjs; all IPC is intercepted.
import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';
const now = () => new Date().toISOString();
const qualityFeedback = [];
const examples = new Map();
const gaps = new Map();
let commitmentReviewed = false;
const deliveryId = memory => `fixture-receipt-${memory.id}`;
const muted = new Set();
const memories = Array.from({ length: 125 }, (_, i) => ({ id: `018f675c-379a-70cd-813d-${String(i + 1).padStart(12, '0')}`, namespace: i < 120 ? 'project:demo' : 'project:other', kind: ['fact', 'task', 'constraint', 'note', 'custom-kind'][i % 5], title: `Synthetic memory ${String(i + 1).padStart(3, '0')}`, summary: 'Disposable browser evidence.', content: `Synthetic evidence ${i + 1}. Safe to edit.`, tags: ['demo'], importance: 3, confidence: null, metadata: {}, source: 'fixture', source_ref: null, valid_from: null, valid_until: null, archived_at: i >= 115 && i < 120 ? now() : null, created_at: '2025-08-12T12:00:00Z', updated_at: '2026-09-01T12:00:00Z', rank: null, linked_from: null }));
let inbox = [{ id: '018f675c-379a-70cd-813d-000000000900', content: 'Review this synthetic capture.', suggested_namespace: 'project:demo', suggested_kind: 'fact', suggested_title: 'Synthetic capture awaiting approval', suggested_tags: ['demo'], suggested_importance: 3, suggested_confidence: 0.5, suggested_summary: null, source_route: 'fixture', source_ref: null, metadata: {}, status: 'pending', created_at: now(), reviewed_at: null }];
let action = { id: '018f675c-379a-70cd-813d-000000000800', memory_id: memories[0].id, namespace: 'project:demo', status: 'open', owner: null, trigger: null, waiting_on: null, external_system: null, external_ref: null, reason: 'overdue', completion_condition: 'Confirm synthetic behaviour', created_at: now(), updated_at: now(), due_at: '2026-09-01T09:00:00Z', remind_at: null, resolved_at: null };
function find(id) { const m = memories.find(m => m.id === id); if (!m)
    throw Error('Not found'); return m; }
function recall(a) { let selected = memories.filter(m => (!a.namespace || m.namespace === a.namespace) && (!a.kind || m.kind === a.kind) && (a.archivedOnly ? !!m.archived_at : a.includeArchived || !m.archived_at)); if (a.query)
    selected = selected.filter(m => `${m.title} ${m.content}`.toLowerCase().includes(a.query.toLowerCase())); if (a.tags?.length)
    selected = selected.filter(m => a.tags.every(t => m.tags.includes(t))); selected = selected.filter(m => (!a.importanceMin || m.importance >= a.importanceMin) && (!a.importanceMax || m.importance <= a.importanceMax)); const [field, direction] = (a.sortBy || 'updated_desc').split('_'); const key = field === 'importance' ? 'importance' : `${field}_at`; selected.sort((x, y) => (String(x[key]).localeCompare(String(y[key])) * (direction === 'asc' ? 1 : -1)) || x.id.localeCompare(y.id)); const offset = a.offset || 0, limit = Math.min(a.limit || 10, 100); return { archived_only: !!a.archivedOnly, total: selected.length, count: Math.min(limit, Math.max(0, selected.length - offset)), offset, limit, items: selected.slice(offset, offset + limit) }; }
mockWindows('main');
mockIPC(async (command, a = {}) => {
    if (command.startsWith('plugin:'))
        return null;
    switch (command) {
        case 'cmd_connection_status': return { backend: 'local', label: 'Disposable fixture', connected: true, detail: 'Synthetic data only' };
        case 'cmd_local_reliability': return { backup: 'Present · newest encrypted file 4 h old · integrity unverified', capture: '4 pending · 0 processing · 2 failed' };
        case 'cmd_prepare_reading': {
            const title = a.factKey.replace(/[-_]/g, ' ').replaceAll('.', ' · ');
            return {
                namespace: a.namespace, kind: 'fact', title, content: `${title} — ${a.value}\nChecked in ${a.source}`,
                source: 'desktop-check', source_ref: crypto.randomUUID(), upsert: false, tags: [], importance: 3,
                metadata: { fact_key: a.factKey, value: a.value, evidence: 'observation', observed_at: a.observedAt || now() },
            };
        }
        case 'cmd_continuity': {
            const active = action && action.namespace === a.namespace;
            const current = memories.find(m => m.namespace === a.namespace);
            if (!current) throw Error('Unknown project');
            const evidence = memories[2];
            const readings = memories.filter(m => m.namespace === a.namespace && m.metadata?.fact_key && !m.archived_at);
            const keys = new Set(readings.map(m => m.metadata.fact_key));
            const observations = readings.filter(m => m.metadata.fact_key === a.factKey).map(m => ({
                id: m.id, title: m.title, detail: m.content, at: m.metadata.observed_at,
                kind: 'observation', source: m.source, value: m.metadata.value,
            }));
            if (active) keys.add('backup.cadence');
            if (active && a.factKey === 'backup.cadence') {
                observations.push(...[current, evidence].map((m, i) => ({
                    id: m.id, title: m.title, detail: m.content, at: i ? m.created_at : m.updated_at, kind: m.kind, source: 'fixture',
                    value: i ? 'Weekly backup' : 'Nightly backup',
                })));
            }
            observations.sort((x, y) => Date.parse(y.at) - Date.parse(x.at));
            const conflict = observations.some(m => m.at === observations[0].at && m.value !== observations[0].value);
            return {
                namespace: a.namespace, generated_at: now(), since: current.created_at,
                fact_keys: [...keys],
                facts: a.factKey ? {
                    key: a.factKey, current: conflict ? null : observations[0]?.id ?? null,
                    status: conflict ? 'conflicting' : observations.length ? 'supported' : 'insufficient', observations,
                } : null,
                next_step: active ? 'Check the handover notes' : null,
                changes: [{ id: current.id, title: current.title, detail: current.content, kind: current.kind, at: current.updated_at }],
                open: active ? [{ id: action.memory_id, title: current.title, detail: action.completion_condition, kind: 'task', at: action.updated_at }] : [],
                reviews: active && !commitmentReviewed ? [{
                    memory_id: action.memory_id, title: current.title, evidence_id: evidence.id,
                    evidence: evidence.content, remaining: action.completion_condition, revision: 'first',
                }] : [],
            };
        }
        case 'cmd_review_commitment': {
            if (!action || !a.namespace || action.namespace !== a.namespace || action.memory_id !== a.memoryId ||
                a.evidenceId !== memories[2].id || a.revision !== 'first') throw Error('Stale review');
            if (commitmentReviewed) return false;
            if (a.action === 'resolve') action = null;
            else if (a.action === 'partial' && a.remaining?.trim()) action.completion_condition = a.remaining;
            else if (a.action !== 'keep') throw Error('Invalid review');
            commitmentReviewed = true;
            return true;
        }
        case 'cmd_namespaces': return ['project:demo', 'project:other'];
        case 'cmd_namespace_details': return ['project:demo', 'project:other'].map(name => ({ name, memory_count: memories.filter(m => m.namespace === name).length, last_activity: now() }));
        case 'cmd_recent':
        case 'cmd_recall':
        case 'cmd_search': return structuredClone(recall(a));
        case 'cmd_get': return structuredClone(find(a.memoryId));
        case 'cmd_update': {
            const m = find(a.memoryId);
            if (a.patch.content?.includes('[fail]'))
                throw Error('Synthetic save failure: remove [fail] to retry');
            if (a.patch.expected_updated_at !== m.updated_at)
                throw Error('Conflict: record changed elsewhere');
            const { expected_updated_at, ...patch } = a.patch;
            Object.assign(m, patch, { updated_at: now() });
            return structuredClone(m);
        }
        case 'cmd_remember': {
            const m = { ...memories[0], ...a, id: crypto.randomUUID(), namespace: a.namespace || 'global', source_ref: a.sourceRef ?? null, archived_at: null, updated_at: now(), created_at: now() };
            memories.push(m);
            return structuredClone(m);
        }
        case 'cmd_archive':
        case 'cmd_unarchive': {
            const m = find(a.memoryId);
            m.archived_at = command === 'cmd_archive' ? now() : null;
            return structuredClone(m);
        }
        case 'cmd_get_links':
        case 'cmd_link_contexts':
        case 'cmd_suggest_links':
        case 'cmd_activity': return [];
        case 'cmd_stats': {
            const list = memories.filter(m => !a.namespace || m.namespace === a.namespace);
            const tally = key => [...new Set(list.map(m => m[key]))].map(k => [k, list.filter(m => m[key] === k).length]);
            return { namespace: a.namespace || null, total_memories: list.length, active_memories: list.filter(m => !m.archived_at).length, archived_memories: list.filter(m => m.archived_at).length, total_embeddings: 0, embedding_coverage: 0, by_namespace: tally('namespace'), by_kind: tally('kind'), by_week: [], top_tags: [['demo', list.length]], total_links: 0, link_density: 0 };
        }
        case 'cmd_recall_checks': return [...examples.values()].filter(row => row.check.namespace === a.namespace);
        case 'cmd_save_recall_check': {
            const row = { id: crypto.randomUUID(), check: a.check };
            examples.set(row.id, row);
            return row;
        }
        case 'cmd_remove_recall_check': return examples.delete(a.id);
        case 'cmd_run_recall_check': {
            const m = memories.find(m => a.check.namespace === m.namespace && m.content.includes(a.check.expected));
            if (!m) return { outcome: 'not_found', position: null, source: null };
            const outcome = a.check.question.includes(m.title) ? 'present' : 'missed';
            return { outcome, position: outcome === 'present' ? 1 : null,
                source: { title: m.title, memory_id: m.id, updated_at: m.updated_at } };
        }
        case 'cmd_report_gap':
            gaps.set(JSON.stringify(a.gap), a.gap);
            return true;
        case 'cmd_quality_feedback': {
            const m = find(a.memoryId);
            if (a.updatedAt !== m.updated_at) throw Error('Changed');
            if (a.verdict === 'mute') muted.add(m.id);
            else if (a.verdict === 'unmute') muted.delete(m.id);
            else if (a.deliveryId !== deliveryId(m)) throw Error('Unexpected delivery');
            else qualityFeedback.push({ id: m.id, verdict: a.verdict });
            return true;
        }
        case 'cmd_memory_quality': {
            const recent = [memories[0], memories[1], memories[120]]
                .filter(m => !a.namespace || m.namespace === a.namespace)
                .map(m => ({
                    id: m.id, title: m.title, namespace: m.namespace, source: m.source,
                    reason: m.kind === 'task' ? 'reminder_due' : 'Relevant knowledge',
                    updated_at: m.updated_at, shown_at: now(), delivery_id: deliveryId(m), muted: muted.has(m.id),
                    verdict: qualityFeedback.findLast(row => row.id === m.id)?.verdict ?? null,
                }));
            const count = v => qualityFeedback.filter(row => row.verdict === v && recent.some(m => m.id === row.id)).length;
            const monday = new Date();
            monday.setUTCDate(monday.getUTCDate() - (monday.getUTCDay() + 6) % 7);
            const weeks = Array.from({ length: 9 }, (_, i) => ({
                start: new Date(monday.getTime() - (8 - i) * 7 * 86400000).toISOString().slice(0, 10),
                partial: i === 8, sessions: 0, shown: 0, repeats: 0, measured: 0, estimated_tokens: 0,
                useful: 0, unhelpful: 0, stale: 0, wrong: 0, incomplete: 0, missed: 0, uncaptured: 0,
                agent_rated: 0, agent_useful: 0, background_shown: 0, background_repeats: 0,
            }));
            if (!a.namespace || a.namespace === 'project:demo') {
                weeks[5].missed = 1;
                weeks[7].missed = 0;
                weeks[8].missed = 2;
                Object.assign(weeks[6], {
                    sessions: 4, shown: 10, repeats: 2, useful: 2, wrong: 1,
                    agent_rated: 2, agent_useful: 1, background_shown: 4, background_repeats: 1,
                });
                Object.assign(weeks[7], {
                    sessions: 5, shown: 14, repeats: 1, useful: 3, stale: 1, measured: 10, estimated_tokens: 1260,
                    agent_rated: 3, agent_useful: 3, background_shown: 5, background_repeats: 0,
                });
            }
            for (const gap of gaps.values()) {
                if (!a.namespace || gap.namespace === a.namespace) weeks[8][gap.kind]++;
            }
            const rated = verdict => recent.filter(item => item.verdict === verdict).length;
            Object.assign(weeks[8], {
                sessions: Math.min(2, recent.length), shown: recent.length, measured: recent.length, estimated_tokens: recent.length * 170,
                incomplete: rated('incomplete'), useful: rated('useful'), unhelpful: rated('unhelpful'), stale: rated('stale'), wrong: rated('wrong'),
            });
            const total = key => weeks.slice(6).reduce((sum, row) => sum + row[key], 0);
            return {
                namespace: a.namespace, generated_at: now(), days: 30, cap: 50, working_memory: true,
                sessions: total('sessions'), shown: total('shown'), repeats: total('repeats'), measured: total('measured'),
                estimated_tokens: total('estimated_tokens'), weeks,
                rated_deliveries: {
                    incomplete: total('incomplete'), useful: total('useful'), unhelpful: total('unhelpful'), wrong: total('wrong'), stale: total('stale'),
                },
                useful: count('useful') + weeks[6].useful + weeks[7].useful,
                unhelpful: count('unhelpful'), incomplete: count('incomplete'),
                missed: total('missed'), uncaptured: total('uncaptured'),
                learnt: recent.map(m => ({ ...m, importance: 3, kind: 'fact', created_at: now(), reason: 'Reusable finding' })),
                wrong: count('wrong') + weeks[6].wrong, stale: count('stale') + weeks[7].stale,
                overdue: 1, duplicates: 0, conflicts: 2, recent,
            };
        }
        case 'cmd_memory_health': return {
            generated_at: now(), cadence: 'historical', namespaces: 2, scanned: memories.length, warnings: [],
            findings: ['duplicate', 'contradiction', 'workflow', 'follow_up', 'repository', 'revalidation'].map((category, i) => ({
                category, namespace: i === 4 ? 'project:other' : 'project:demo',
                reason: 'The disposable report contains a possible match.',
                proposal: 'Compare the evidence and keep the original sources.',
                records: (i === 4 ? [memories[120]] : memories.slice(i, i + 2)).map(m => ({
                    id: m.id, title: m.title, kind: m.kind, excerpt: m.content, source: m.source,
                    updated_at: m.updated_at, importance: m.importance, open: m.kind === 'task',
                })),
            })),
        };
        case 'cmd_attention_overview': return { eligible: action ? [action] : [], open: action ? [action] : [], memory_titles: { [memories[0].id]: memories[0].title }, review_pending: inbox.length, consolidation_stale: true, generated_at: now() };
        case 'cmd_action_complete':
        case 'cmd_action_cancel': {
            const old = action;
            action = null;
            return old;
        }
        case 'cmd_action_snooze':
            action = { ...action, remind_at: a.until };
            return action;
        case 'cmd_capture_queue_health': return { pending: 4, processing: null, dead: 2, oldest_pending_age_secs: 7500, scope: 'local', checked_at: now(), unavailable_buckets: ['processing'] };
        case 'cmd_inbox_list': return structuredClone(inbox);
        case 'cmd_inbox_groups': return structuredClone(inbox
            .filter(item => !a.reviewId || item.id === a.reviewId)
            .map(item => ({ current: null, group_id: item.id, items: [{ proposal_revision: 'initial', ...item }] })));
        case 'cmd_inbox_approve': {
            const i = inbox.find(i => i.id === a.reviewId);
            if (!i)
                throw Error('Already reviewed');
            if ((i.proposal_revision ?? 'initial') !== a.expectedRevision)
                throw Error('The capture changed. Refresh before approving it.');
            inbox = inbox.filter(i => i.id !== a.reviewId);
            const m = { ...memories[0], id: crypto.randomUUID(), title: i.suggested_title, content: i.content, namespace: i.suggested_namespace };
            memories.push(m);
            return m;
        }
        case 'cmd_inbox_reject': {
            const i = inbox.find(i => i.id === a.reviewId);
            if (!i || (i.revision ?? i.proposal_revision ?? 'initial') !== a.revision)
                throw Error('The capture changed. Refresh before rejecting it.');
            inbox = inbox.filter(i => i.id !== a.reviewId);
            return i;
        }
        case 'cmd_inbox_edit': {
            const i = inbox.find(i => i.id === a.reviewId);
            if (!i)
                throw Error('Already reviewed');
            if ((i.proposal_revision ?? 'initial') !== a.expectedRevision)
                throw Error('The capture changed. Refresh to compare your draft.');
            for (const k of ['namespace', 'kind', 'title', 'summary', 'tags', 'importance'])
                if (a[k] !== undefined)
                    i[`suggested_${k}`] = a[k];
            i.status = 'edited';
            i.proposal_revision = crypto.randomUUID();
            return structuredClone(i);
        }
        case 'cmd_capture': {
            const item = { ...inbox[0], id: crypto.randomUUID(), content: a.text, suggested_namespace: a.namespace || 'global', suggested_kind: 'note', suggested_title: 'Synthetic captured text', suggested_tags: [], suggested_importance: 3, status: 'pending', created_at: now() };
            inbox.push(item);
            return { ...item, outcome: 'Queued' };
        }
        case 'cmd_copy_to_clipboard': return navigator.clipboard.writeText(a.text);
        case 'cmd_capture_preferences': return { enabled: true, model: 'fixture', review_threshold: 0.8 };
        default: throw Error(`Fixture does not implement ${command}`);
    }
}, { shouldMockEvents: true });
void import('/src/main.ts');
