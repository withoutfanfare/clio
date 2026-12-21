#!/usr/bin/env python3
"""Turn a working memory preview into a private, offline review page."""
import argparse
import base64
import hashlib
import json
import os
import stat
import tempfile
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

MAX_WORKING_SET = 512 * 1024 * 1024


def review_data(report):
    """Include only the fields displayed on the page. Never embed the raw report."""
    if (report["preview_only"] is not True or type(report["cap"]) is not int or report["cap"] < 1
            or type(report["excluded_non_project"]) is not int or report["excluded_non_project"] < 0
            or not isinstance(report["projects"], list)):
        raise ValueError("Expected a read-only preview")
    generated = datetime.fromisoformat(report["generated_at"].replace("Z", "+00:00"))
    if generated.tzinfo is None:
        raise ValueError("Unknown preview time zone")
    projects, seen = {}, set()
    groups = 0
    for p in report["projects"]:
        namespace = p["namespace"]
        if not isinstance(namespace, str) or namespace in projects:
            raise ValueError("Invalid project")
        counts = Counter()
        items = []
        for entry in p["items"]:
            row = {k: entry[k] for k in ("id", "title", "updated_at", "kind", "reason", "tier")}
            tier = row["tier"]
            if (not all(isinstance(v, str) for v in row.values()) or row["id"] in seen
                    or tier not in ("long_term", "working", "protected")
                    or type(entry["importance"]) is not int):
                raise ValueError("Invalid memory")
            rank = entry.get("rank")
            if tier == "protected":
                if rank is not None:
                    raise ValueError("Unexpected protected rank")
            elif (type(rank) is not int or rank < 1
                  or (rank <= report["cap"]) != (tier == "working")):
                raise ValueError("Inconsistent memory rank")
            seen.add(row["id"])
            counts[tier] += 1
            items.append(dict(row, rank=rank, importance=entry["importance"]))
        ranks = sorted(item["rank"] for item in items if item["tier"] != "protected")
        if (any(counts[t] != p[t] for t in ("working", "long_term", "protected"))
                or ranks != list(range(1, len(ranks) + 1))):
            raise ValueError("Inconsistent project counts")
        long_term = {item["id"]: item for item in items if item["tier"] == "long_term"}
        for group in p.get("groups", []):
            if not isinstance(group["topic"], str):
                raise ValueError("Invalid topic")
            groups += 1
            for member in group["members"]:
                long_term.pop(member)["topic"] = group["topic"]
        projects[namespace] = items
    return dict(date=generated.astimezone(timezone.utc).isoformat(), cap=report["cap"],
                excluded=report["excluded_non_project"], projects=projects, groups=groups)


STYLE = """
:root {
  color-scheme: light dark;
  --bg: #f9f8fc; --paper: white; --ink: #201b2c; --muted: #625c72;
  --accent: #6133bb; --tint: #f0eaff; --border: #dcd8e5;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #111015; --paper: #1a1820; --ink: #f4f1fb; --muted: #c2bdcb;
    --accent: #c3a9ff; --tint: #362953; --border: #403b4c;
  }
}
* { box-sizing: border-box }
body { margin: 0; background: var(--bg); color: var(--ink); font: 15px/1.5 system-ui, sans-serif;
  font-variant-numeric: tabular-nums; overflow-wrap: anywhere }
main { max-width: 1180px; margin: auto; padding: 2rem clamp(1rem, 4vw, 3rem) 4rem }
header, nav, .range { display: flex; align-items: center; flex-wrap: wrap; gap: .6rem }
header, .range { justify-content: space-between; color: var(--muted); font-size: .875rem }
header strong { color: var(--accent); letter-spacing: .08em; text-transform: uppercase }
h1 { margin: 1.3rem 0 .2rem; font-size: clamp(1.8rem, 4vw, 2.6rem); letter-spacing: -.04em }
p { margin: .5rem 0 }
.help { color: var(--muted); max-width: 86ch }
#groups { display: inline-block; margin-top: .6rem; accent-color: var(--accent); cursor: pointer }
#groups[hidden], table[hidden] { display: none }
#grouped { width: 1rem; min-height: 1rem; margin: 0 .4rem 0 0; vertical-align: middle }
.tools, #tiers { display: grid; gap: .7rem; margin: 1.35rem 0 }
.tools { grid-template-columns: 2fr 1.5fr 1fr auto; align-items: end }
#tiers { grid-template-columns: repeat(4, 1fr) }
label, small, code, th { color: var(--muted); font-size: .82rem }
button, input, select { font: inherit; font-size: .9rem; color: var(--ink);
  background: var(--paper); border: 1px solid var(--border); border-radius: 8px;
  min-height: 2.6rem; padding: .5rem .75rem }
input, select { width: 100%; margin-top: .25rem }
label { min-width: 0 }
button { cursor: pointer }
button:hover:enabled { border-color: var(--accent) }
button:disabled { cursor: default; opacity: .55 }
:focus-visible { outline: 3px solid var(--accent); outline-offset: 3px }
#tiers button { text-align: start; padding: .75rem 1rem }
#tiers strong { display: block; font-size: 1.5rem }
button[aria-pressed=true] { color: var(--accent); background: var(--tint); border-color: var(--accent) }
table { width: 100%; table-layout: fixed; text-align: start; border-collapse: collapse;
  margin: .8rem 0 1rem; background: var(--paper) }
th, td { text-align: start; vertical-align: top; border-bottom: 1px solid var(--border); padding: .85rem }
th { background: var(--bg); font-weight: 500 }
th:first-child { width: 37% }
th:nth-child(2) { width: 18% }
th:last-child { width: 16% }
td { font-size: .9rem }
small, code { display: block; margin-top: .25rem }
code { font-size: .74rem; user-select: all }
.destination { color: var(--accent); font-weight: 600 }
nav { justify-content: flex-end }
@media (max-width: 760px) {
  .tools, #tiers { grid-template-columns: repeat(2, minmax(0, 1fr)) }
  thead { position: absolute; clip-path: inset(50%) }
  table, tbody, tr, td { display: block; width: 100% }
  tr { padding: .85rem; border-bottom: 1px solid var(--border) }
  td { border: none; padding: .2rem 0 }
  td:nth-child(2) small, td:last-child small { display: inline; margin-left: .6rem }
}
"""


SCRIPT = r"""
'use strict';
const byId = id => document.getElementById(id);
const data = JSON.parse(byId('data').textContent);
const fmt = n => n.toLocaleString('en-GB');
const date = new Date(data.date);
const day = new Intl.DateTimeFormat('en-GB', {day:'numeric', month:'short', year:'numeric', timeZone:'UTC'});
const labels = {long_term:'Long-term', working:'Working', protected:'Protected', all:'All records'};
const projects = Object.keys(data.projects).sort((a,b) => a.localeCompare(b));
const records = [];
let affected = 0, moved = 0;
for (const ns of projects) {
  const name = ns.replace(/^project:/, '');
  const rows = data.projects[ns];
  const count = rows.filter(r => r.tier === 'long_term').length;
  if (count) affected++;
  moved += count;
  byId('project').add(new Option(name + ' · ' + fmt(count) + ' to move', ns));
  for (const r of rows) {
    r.project = ns;
    r.name = name;
    r.time = Date.parse(r.updated_at);
    r.search = [ns, r.id, r.title, r.kind, r.topic].join(' ').toLowerCase();
    records.push(r);
  }
}
byId('stamp').textContent = day.format(date) + ' · ' + data.date.slice(11,16) + ' UTC';
byId('impact').textContent = fmt(moved) + ' of ' + fmt(records.length)
  + ' project memories would move to long-term storage across ' + fmt(affected)
  + ' of ' + fmt(projects.length) + ' projects.';
byId('cap').textContent = fmt(data.cap);
byId('excluded').textContent = fmt(data.excluded) + ' memories outside projects are excluded.';
byId('groups').hidden = !data.groups;
byId('groupCount').textContent = fmt(data.groups) + (data.groups === 1 ? ' group' : ' groups');

function add(parent, tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  parent.append(node);
  return node;
}
const pageSize = 50;
let tier = moved ? 'long_term' : 'all', matches = [], page = 0;
for (const [key,label] of Object.entries(labels)) {
  const button = add(byId('tiers'), 'button', label + ' ');
  add(button, 'strong', '');
  button.dataset.key = key;
  button.onclick = () => { tier = key; byId('grouped').checked = false; filter(); };
}
function filter() {
  const project = byId('project').value;
  const terms = byId('search').value.toLowerCase().trim().split(/\s+/);
  const grouped = byId('grouped').checked;
  byId('order').disabled = grouped;
  const counts = {all:0, long_term:0, working:0, protected:0};
  matches = records.filter(r => {
    if ((project && r.project !== project) || !terms.every(t => r.search.includes(t))) return false;
    if (grouped && !r.topic) return false;
    counts.all++;
    counts[r.tier]++;
    return tier === 'all' || r.tier === tier;
  });
  for (const button of byId('tiers').children) {
    const key = button.dataset.key;
    button.setAttribute('aria-pressed', String(key === tier));
    button.lastChild.textContent = fmt(counts[key]);
  }
  const byDate = direction => (a,b) => {
    if (Number.isNaN(a.time)) return Number.isNaN(b.time) ? 0 : 1;
    if (Number.isNaN(b.time)) return -1;
    return direction * (a.time - b.time);
  };
  const sorts = {
    rank: (a,b) => (a.rank ?? Infinity) - (b.rank ?? Infinity),
    old: byDate(1),
    new: byDate(-1),
    importance: (a,b) => b.importance - a.importance
  };
  if (grouped) matches.sort((a,b) => a.name.localeCompare(b.name) || a.topic.localeCompare(b.topic));
  else matches.sort(sorts[byId('order').value]);
  page = 0;
  render();
}
function render() {
  const start = page * pageSize, end = Math.min(start + pageSize, matches.length);
  const status = matches.length ? fmt(start+1) + '–' + fmt(end) + ' of ' + fmt(matches.length)
    : 'No matches. Try another project or clear the filters.';
  byId('status').textContent = status;
  byId('table').hidden = !matches.length;
  const body = byId('rows');
  body.replaceChildren();
  for (const item of matches.slice(start,end)) {
    const row = body.insertRow();
    const title = row.insertCell();
    add(title, 'strong', item.title || 'Untitled memory');
    add(title, 'code', item.id);
    const details = row.insertCell();
    add(details, 'span', item.name);
    add(details, 'small', item.kind + ' · Importance ' + item.importance + '/5');
    const why = row.insertCell();
    const rank = item.rank ? ' · Rank ' + fmt(item.rank) : ' · Outside the cap';
    add(why, 'span', labels[item.tier] + rank).className = 'destination';
    add(why, 'small', item.reason);
    if (item.topic) add(why, 'small', 'Possible summary · ' + item.topic);
    const updated = row.insertCell();
    const then = item.time;
    if (!Number.isNaN(then)) {
      add(updated, 'span', day.format(then));
      const age = Math.max(0, Math.floor((date - then) / 86400000));
      add(updated, 'small', age < 1 ? 'Under a day' : fmt(age) + (age === 1 ? ' day old' : ' days old'));
    } else updated.textContent = 'Unknown date';
  }
  for (const nav of document.querySelectorAll('nav')) {
    nav.firstElementChild.disabled = !page;
    nav.lastElementChild.disabled = end === matches.length;
    nav.querySelector('span').textContent = matches.length
      ? fmt(page+1) + ' / ' + fmt(Math.ceil(matches.length/pageSize)) : '';
  }
}
for (const nav of document.querySelectorAll('nav')) {
  for (const delta of [-1,1]) {
    if (delta === 1) add(nav,'span','');
    add(nav, 'button', delta === 1 ? 'Next' : 'Previous').onclick = () => {
      page += delta;
      render();
      byId('status').focus();
      byId('status').scrollIntoView({block:'start'});
    };
  }
}
byId('search').oninput = filter;
byId('project').onchange = byId('order').onchange = filter;
byId('grouped').onchange = () => { tier = 'long_term'; filter(); };
byId('clear').onclick = () => {
  byId('search').value = byId('project').value = '';
  byId('order').value = 'rank';
  byId('grouped').checked = false;
  tier = 'all';
  filter();
};
filter();
"""


def digest(text):
    return base64.b64encode(hashlib.sha256(text.encode()).digest()).decode()


def page(report):
    # Escape the raw-text element terminator even inside quoted JSON strings.
    data = json.dumps(review_data(report), separators=(",", ":")).replace("<", r"\u003c")
    return f"""<!doctype html>
<html lang="en-GB"><head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'; script-src 'sha256-{digest(SCRIPT)}'; style-src 'sha256-{digest(STYLE)}'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Clio · Working memory preview</title>
<style>{STYLE}</style></head>
<body><main>
<header><strong>Clio · Private preview</strong><span id="stamp"></span></header>
<h1>Working memory preview</h1>
<p><strong id="impact"></strong> Nothing has changed.</p>
<p class="help">Each project would keep up to <span id="cap"></span> working memories.
Protected records sit outside this limit. Long-term memories stay searchable and can return to working memory.</p>
<label id="groups" hidden><input type="checkbox" id="grouped">Show only related memories proposed for summaries
 · <span id="groupCount"></span> in this preview</label>
<noscript>This local report needs JavaScript to display the proposals.</noscript>
<section class="tools" aria-label="Filters">
<label>Search<input id="search" type="search" placeholder="Title, project, kind, topic or ID" spellcheck="false" autocomplete="off"></label>
<label>Project<select id="project"><option value="">All projects</option></select></label>
<label>Sort by<select id="order"><option value="rank">Project rank</option><option value="importance">Highest importance</option>
<option value="new">Newest first</option><option value="old">Oldest first</option></select></label>
<button id="clear">Clear filters</button></section>
<div role="group" aria-label="Proposed storage" id="tiers"></div>
<div class="range"><span role="status" id="status" tabindex="-1"></span><nav aria-label="Page controls above results"></nav></div>
<table id="table" aria-label="Proposed locations, ranked within each project">
<thead><tr><th scope="col">Memory</th><th scope="col">Project &amp; kind</th>
<th scope="col">Proposed storage &amp; reason</th><th scope="col">Last updated</th></tr></thead>
<tbody id="rows"></tbody></table>
<nav aria-label="Page controls below results"></nav>
<p><small id="excluded"></small></p></main>
<script id="data" type="application/json">{data}</script>
<script>{SCRIPT}</script></body></html>"""


def read_preview(stream):
    info = os.fstat(stream.fileno())
    if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_WORKING_SET:
        raise ValueError("Expected a bounded regular preview file")
    # One extra byte detects growth without reserving the entire input limit.
    data = stream.read(info.st_size + 1)
    if len(data) != info.st_size:
        raise ValueError("Preview size changed while reading")
    return json.loads(data)


def publish(source, destination):
    fd = os.open(source, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as stream:
        html = page(read_preview(stream))
    # Link only the finished private file, without overwriting any earlier review.
    with tempfile.NamedTemporaryFile(dir=destination.parent) as output:
        output.write(html.encode())
        output.flush()
        os.link(output.name, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    try:
        publish(args.source, args.destination)
    except (OSError, ValueError, TypeError, KeyError, AttributeError) as exc:
        # Do not copy a private record or path into a diagnostic.
        parser.exit(1, f"Could not create the preview ({type(exc).__name__}). Check the input and use a new filename.\n")
