# Review repeated captures

Open **Review inbox** on the desktop, run `clio inbox groups` or call
`memory_inbox` with `action: "groups"`. The oldest unresolved group appears
first. A capture without a proposed match gets its own group. Each reply
contains up to 100 captures, split across the requested groups. Use **Load
more evidence** to see further captures.

Clio groups both existing and new proposals by their proposed memory ID,
workspace and kind. A bare project name and its canonical name share the
same group across pages. Clio follows an unambiguous replacement chain to show the
current version. Archived, expired, future-dated, missing and out-of-scope targets cannot
be used for a comparison. The **Evidence** selector lets you compare each
capture separately against the stored content. Check both summaries too.
After you save an edit, Clio keeps that capture selected for a fresh
comparison. A changed number, negation or explicit correction may be flagged
as a possible conflict. These labels are prompts to check the wording,
never automatic decisions.

## Choose what one capture means

- **Record as already known** records a sighting of the existing memory.
  The approved wording can then be recognised on future captures while
  that version remains current.
- **Replace current memory** stores the proposed version and links it to
  the old one with `supersedes`. The old content remains in history.
  A pending follow-up on the old memory prevents replacement.
- **Keep separately** approves an independent fact. If someone deleted a
  revival or canonical match, this explicitly creates a new memory without
  overwriting any existing source match.
- **Reject** closes this proposal without promoting it.

When a comparison changes, refresh and review it again. Decisions never
accept or reject the other captures in the group.

If a concurrent edit prevents saving, choose **Refresh and keep draft**.
Compare the latest suggestions with your edits before saving again.
Clio can retrieve the draft's capture by ID even outside the first 100 groups.
If someone has resolved the capture, the retained draft cannot reopen it.

## Use the adapters

```sh
clio --json inbox groups --limit 10
clio inbox resolve "$review_id" same "$revision"
clio inbox resolve "$review_id" supersede "$revision"
```

Choose one of the two resolution commands per capture. The corresponding
`memory_inbox` actions are `same` and `supersede`. Both take `review_id` and
`revision` from the selected proposal. The revision covers both the
suggestion and the existing memory. Editing either invalidates it.

For edits, use the separate `proposal_revision` on the individual capture.
The desktop checks it automatically. The CLI and MCP accept it as an
optional safeguard against overwriting another person's suggestions.

```sh
clio inbox edit "$review_id" --expected-revision "$proposal_revision" --title "$new_title"
```

When a comparison is visible, including a previously confirmed match with
`changed_target` set, use `clio inbox resolve "$review_id" separate "$revision"`.
Clio verifies both sides before saving the independent memory. If reminders
differ, review the alternative dates alongside the latest explicit request.

When `missing_target` is true, use
`clio inbox resolve "$review_id" separate "$proposal_revision"` to keep
the capture. In MCP use `action: "separate"` with the proposal revision in
`revision`. Clio rechecks that the original is still missing at approval.

The JSON groups response is an array of objects with `group_id`, `current`
and `items`. When a group has more evidence, pass its `next_cursor` to
`clio --json inbox groups --proposal-cursor "$next_cursor"` or use `proposal_cursor` in
`memory_inbox`. To recheck just one capture, call `memory_inbox` with
`action: "groups"` and its `review_id` instead of a cursor.
Each entry in `items` includes the original review fields, `reason` and
`revision`. A missing comparison has null values for the latter two.
The existing `list` action and `clio inbox list` still return individual
pending and edited rows. The desktop needs a backend with the groups action.
