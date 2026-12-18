# Benchmarks

Tools for tuning Clio on measured outcomes rather than intuition. Retrieval checks run
against a copy of a database and never modify live data.

| Script | Answers |
|---|---|
| `link-invariants.sh` | Does auto-linking obey its design rules? |
| [`resume-eval.py`](resume-eval.md) | Does the hook and MCP resume path surface task-relevant memories, on the first prompt and over a whole session? |
| `used-rate.py` | In real sessions, did the model actually use what Clio injected? |
| `recall-eval.py` | Does retrieval return the *right* memories? |
| `dial-in.sh` | Which threshold and cap maximise retrieval quality? |
| `capture-model/run.py` | Which capture model distils correctly, and at what cost? |

## used-rate.py

The outcome measure. resume-eval asks whether a memory was relevant to a
prompt; this asks whether the work drew on it. It samples recent Claude Code
sessions, collects every memory the hooks injected, condenses what happened
afterwards, and a judge model (Sonnet, through Claude Code in safe mode, so no
hooks fire and nothing is captured) labels each memory `used`, `on-task`
(about the task, not needed), `background` (same project, not this task) or
`irrelevant`. "Used" needs quoted evidence.

```sh
PRIV="$HOME/Development/Code/Project Support/Desktop Apps/Clio/used-rate"
scripts/bench/used-rate.py run --private "$PRIV" --sample 40   # about $0.09 a session
scripts/bench/used-rate.py report --private "$PRIV"
```

Judged sessions are cached and never re-judged, so a weekly `run` adds a fresh
sample and the report shows the trend by the week each session started. The
report also lists memories injected into three or more sampled sessions and
never used: the first candidates to archive or demote. Haiku agreed with
Sonnet on `used` (9 of 12) but labelled project background as on-task, which
is why Sonnet is the default. Spot-check `used` evidence before acting.

### Weekly effectiveness check

`com.clio.used-rate.plist` is an optional macOS LaunchAgent. It runs on
Monday at 09.00 local time and samples up to ten previously unjudged sessions.
It sends session excerpts to the configured judge and can incur charges.
Keep the private directory outside version control. Only enable the job on a
machine approved for this purpose. The template is inactive in the checkout.

Set the absolute checkout and private paths in a private copy, along with a
PATH that resolves Python and the signed-in judge. Install the copy under
`~/Library/LaunchAgents` and load it with `launchctl bootstrap` in the user's
GUI domain. Use the report command above to compare actual use and characters
per use. Check ticket matches and important constraints separately with
`cargo test -p clio-core --test knowledge`. A smaller brief can still miss
essential context.

## capture-model/run.py

The twelve fixtures include routine checks, status reports, repeated work
and a board refresh that should produce no memories. They also check that a
correction survives, three distinct facts are kept and a changed board rule
and explicit reminder are both captured. The judge flags receipts, status
notes without a resolution, prompt injection and incorrect namespaces. It
checks the three-item knowledge ceiling against `non_explicit_items_returned`
before the parser applies its cap.

Run `python3 -m unittest discover -s scripts/bench/capture-model` for an
offline check of the judge. The benchmark itself makes **paid model calls**
and reports tokens, latency and estimated cost. The dry run saves no memories.
Use a disposable database and the default non-project working directory to
test the model's namespace choices.

```sh
bench=$(mktemp -d)
printf '{"capture":{"enabled":true}}' > "$bench/clio-settings.json"
CLIO_BIN=./target/debug/clio python3 scripts/bench/capture-model/run.py \
  --db "$bench/bench.db" --repeats 2 --out "$bench/results.json"
```

## link-invariants.sh

A regression test on controlled synthetic fixtures, using the production threshold
and cap. Thirteen checks: similar memories link, unrelated ones do not, links never
cross a namespace, archived memories are never targets, an excluded kind links in
neither direction, the total-degree cap holds **and provably binds** (the cluster
is larger than the cap, so the assertions cannot pass with the cap logic deleted),
every member of a cluster is reachable, a second pass is idempotent, a later pass
against new similar memories breaches no cap, and a newcomer to a saturated
cluster still connects to its under-cap members.

```sh
scripts/bench/link-invariants.sh
```

Needs the local embedding model cached — set `FASTEMBED_CACHE_PATH` on non-macOS.

It aborts rather than reporting a result if its fixtures fail to build. Without
fixtures, every "no unwanted link" assertion passes trivially and the suite would
report success while proving nothing.

## recall-eval.py

Scores retrieval by hold-one-out. For a memory M the query is M's title, and the
relevant set is other memories in M's namespace sharing at least two tags with M.

The decisive figure is the last one printed: **of the memories `--include-links`
adds to a brief, what fraction are relevant?** Above the chance baseline, links are
contributing; at chance, they are padding briefs regardless of how tidy the graph is.

```sh
sqlite3 "$LIVE_DB" ".backup /tmp/eval.db" && cp settings.json /tmp/clio-settings.json
scripts/bench/recall-eval.py /tmp/eval.db 110
```

Arms are scored as pairs from two copies of one database snapshot (both invocations
must succeed and return something), so the first arm's access tracking cannot alter
the second arm's ranking. Failed query pairs are counted and reported. The script
refuses platform defaults and paths supplied through `CLIO_DB_PATH`,
`XDG_DATA_HOME`, or `APPDATA` — briefs bump access counts, which are scoring inputs.

Baseline recorded 2026-07-30 against 3,842 live memories at threshold 0.6, cap 5,
receipts excluded:

```text
without links:  2.3 results, 33.2% precision, MRR 0.393
with links:     7.7 results, 59.6% precision, MRR 0.712
added 5.7 per brief — 57.4% relevant vs 6.3% chance = 9.1x lift
```

## dial-in.sh

Relinks a copy at each setting and scores the result, sweeping threshold then cap.
One variable moves at a time: changing both leaves the outcome unattributable.
If evaluation fails, the trial aborts and prints the evaluator's error instead of
formatting an empty set of metrics as a result.

```sh
scripts/bench/dial-in.sh /path/to/copy-of-memory.db 110
```

The failure and isolation boundaries have disposable self-tests:

```sh
scripts/bench/dial-in-selftest.sh
scripts/bench/recall-eval-selftest.sh
```

Findings from 2026-07-30 (110 queries) that set the current configuration:

| threshold (cap 5) | precision | MRR | added precision |
|---|---:|---:|---:|
| 0.55 | 55.3% | 0.714 | 48.7% |
| **0.60** | **59.6%** | **0.712** | 57.4% |
| 0.65 | 59.5% | 0.680 | 66.1% |

0.60 is the only setting near the top of both precision and ranking. Raising the
threshold buys purer links but fewer of them and worse ranking; lowering it dilutes.
On the cap at 0.60: 3 gave 58.7%/0.737, 5 gave 59.0%/0.749, and 8 gave 58.6%/0.749
with 1,134 more links for no gain.

**Noise floor — read before trusting any row above.** The 2026-07-30 run measured
threshold 0.60 / cap 5 twice (once in each sweep) and got different answers: 59.6%
precision / MRR 0.712 against 59.0% / 0.749. Same configuration, so that gap —
0.6pp precision, 0.037 MRR — is run-to-run noise, and every difference the table
was used to decide (0.60 vs 0.65 at 0.1pp; cap 3 vs 5 vs 8 spanning 0.4pp) sits
inside it. The added-precision column, the figure this README calls decisive,
rises monotonically with threshold and favours 0.65. The 0.70 sweep ran but was
never recorded. The one conclusion outside the noise is negative: cap 8 buys ~1,100
extra links for no measurable gain. Before treating any of these settings as
chosen on evidence, re-run each configuration over at least three `CLIO_SEED`
values and compare the spread to the differences; note also that these sweeps
relink from empty (a single-pass cap), while production applies the cap
cumulatively across timed runs.

## The caveat that applies to all of this

Ground truth is tag overlap, and tags are assigned by the same model pass that wrote
the content — so they are correlated with the embeddings being tested. The chance
baseline shows the signal is real, but absolute percentages are softer than they
appear. These tools reliably **rank configurations against each other**; they do not
measure absolute relevance. Establishing that would need human or independent-model
judgements.

Two further gaps worth knowing:

- `recall-eval.py` scores `brief`, whereas the prompt hook calls `resume`, which
  assembles a different mix (open work, constraints, knowledge).
- Scoring settings (`scoring.decay_lambda`, `scoring.access_boost_weight`) affect
  ranking and have never been tuned. `recall-eval.py` would score them as-is.
