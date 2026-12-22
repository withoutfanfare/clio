"""No real database, Clio binary or provider is needed for these checks."""

import importlib.util
import json
import os
import unittest
from collections import Counter
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("quality", Path(__file__).with_name("quality-eval.py"))
quality = importlib.util.module_from_spec(spec)
spec.loader.exec_module(quality)


def brief(*rows):
    items = [{"memory_id": row["id"], "content": row["body"]} for row in rows]
    return {"sections": [{"heading": "Relevant knowledge", "items": items}], "total_items": len(items)}


class QualityTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = list(quality.scenarios())

    def test_replayable_unique_cases_with_disjoint_holdout_in_each_category(self):
        self.assertEqual(self.cases, list(quality.scenarios()))
        self.assertEqual(len({case["id"] for case in self.cases}), 250)
        self.assertEqual(Counter(case["category"] for case in self.cases), quality.COUNTS)
        holdout = [case for case in self.cases if case["split"] == "holdout"]
        self.assertEqual(Counter(case["category"] for case in holdout),
                         {key: n // 5 for key, n in quality.COUNTS.items()})
        ids = [row["id"] for case in self.cases for row in case["rows"]]
        self.assertEqual(len(ids), len(set(ids)))

    def test_both_splits_exercise_each_question_form(self):
        for category, templates in quality.TEMPLATES.items():
            for split in ("development", "holdout"):
                queries = [c["query"] for c in self.cases if c["category"] == category and c["split"] == split]
                for template, _, _ in templates:
                    forms = {template.format(f"{p} {s}") for p in quality.PROJECTS for s in quality.SERVICES}
                    self.assertTrue(forms.intersection(queries), (category, split, template))

    def test_empty_context_is_silent_and_scores_no_answers(self):
        totals = quality.control(self.cases)
        self.assertEqual(totals["silent_correct"], 35)
        self.assertEqual(totals["missed"], 215)
        self.assertEqual(totals["hit"], 0)
        self.assertEqual(totals["chars"], 0)
        self.assertIsNone(totals["useful_fraction"])

    def test_duplicate_answer_counts_once_and_needs_its_content(self):
        case = self.cases[0]
        answer = case["rows"][0]
        row = quality.score(case, brief(answer), brief(answer))
        self.assertTrue(row["hit"] and row["top_hit"])
        self.assertEqual(row["items"], 1)
        self.assertEqual(row["prompt_chars"], 0)
        self.assertTrue(quality.score(case, {}, brief(dict(answer, body="...")))["missed"])

    def test_trial_and_rank_use_only_the_rendered_excerpt(self):
        case = self.cases[0]
        answer = case["rows"][0]
        short = brief(dict(answer, body="partial"))
        row = quality.score(case, brief(answer), {}, short)
        self.assertTrue(row["hit"])
        self.assertFalse(row["top_hit"])
        notes = quality.trial_notes(case, short, [{"id": answer["id"]}], {answer["id"]: answer})
        self.assertEqual(notes, [f'(untitled) ({answer["age"]} days ago) — partial'])

    def test_trial_marks_other_workspaces_and_renderer_changes_invalidate_baselines(self):
        case = self.cases[0]
        foreign = self.cases[1]["rows"][0]
        notes = quality.trial_notes(case, brief(foreign), [{"id": foreign["id"]}], {foreign["id"]: foreign})
        self.assertTrue(notes[0].startswith("[Other workspace]"))
        fingerprint = quality.fixture_digest([case])
        with patch.object(quality, "RENDERER", Path(__file__)):
            self.assertNotEqual(quality.fixture_digest([case]), fingerprint)

    def test_acknowledge_startup_before_scoring_the_session(self):
        case = self.cases[0]
        answer, noise = case["rows"][:2]
        start = brief(noise)
        results = [None, start, brief(noise), None, brief(answer)]
        with patch.object(quality, "seed"), patch.object(quality.subprocess, "run",
                side_effect=[quality.subprocess.CompletedProcess([], 0, json.dumps(v))
                             for v in results]) as call:
            row, = quality.run(Path("/fake"), [case])
            ack = call.call_args_list[3]
            self.assertEqual(ack.args[0][-3:], ["--acknowledge", "--shown-id", noise["id"]])
            self.assertEqual(json.loads(ack.kwargs["input"]), start)
            self.assertTrue(row["hit"])
            self.assertFalse(row["top_hit"])

    def test_stale_or_foreign_answer_is_flagged_even_if_right_one_also_appears(self):
        for case in self.cases:
            if case["category"] in ("contradictions", "isolation"):
                right, wrong = case["rows"][:2]
                row = quality.score(case, {}, brief(wrong, right))
                self.assertTrue(row["hit"])
                self.assertFalse(row["top_hit"])
                self.assertEqual(row["stale_top1"], case["category"] == "contradictions")
                self.assertEqual(row["wrong_workspace"], case["category"] == "isolation")

    def test_matching_totals_do_not_hide_a_lost_answer(self):
        a, b = self.cases[:2]
        before = [quality.score(a, {}, brief(a["rows"][0])), quality.score(b, {}, {})]
        after = [quality.score(a, {}, {}), quality.score(b, {}, brief(b["rows"][0]))]
        result = quality.compare(before, after)
        self.assertEqual(result["delta"]["hit"], 0)
        self.assertEqual(result["lost"], [a["id"]])
        self.assertEqual(result["gained"], [b["id"]])

    def test_mismatched_settings_missing_cases_and_inconsistent_totals_are_refused(self):
        cases = self.cases[:2]
        report = dict(fixture_sha256="hash", no_memory=quality.control(cases))
        rows = [quality.score(case, {}, {}) for case in cases]
        previous = dict(report, rows=rows, total=quality.summarise(rows))
        quality.validate_baseline(previous, report, cases)
        for change in (dict(fixture_sha256="other"), dict(rows=rows[:1]), dict(rows=rows[::-1]),
                       dict(total={}), dict(no_memory={})):
            with self.assertRaises(ValueError):
                quality.validate_baseline(dict(previous, **change), report, cases)

    def test_gate_rejects_losses_noise_stale_and_foreign_results(self):
        total = dict(ok=250, expected=215, hit=215, missed=0, top_hit=205,
                     stale_shown=0, wrong_workspace=0, silent_correct=34, items=240)
        self.assertEqual(quality.regression_failures(total), [])
        for key, value in dict(ok=249, top_hit=204, missed=1, stale_shown=1,
                               wrong_workspace=1, silent_correct=33, items=270).items():
            self.assertTrue(quality.regression_failures({**total, key: value}), key)

    def test_child_cannot_inherit_the_live_path_or_provider_credentials(self):
        def invoke(args, cwd, env, **kwargs):
            path = Path(cwd) / "memory.db"
            self.assertEqual(args[1:5], ["--db-path", str(path), "--local", "--json"])
            self.assertEqual(env["CLIO_DB_PATH"], str(path))
            self.assertEqual(env["HOME"], cwd)
            self.assertNotIn("OPENAI_API_KEY", env)
            settings = json.loads((path.parent / "clio-settings.json").read_text())
            self.assertEqual(settings["embeddings"]["provider"], "disabled")
            self.assertFalse(settings["capture"]["enabled"])
            self.assertIsNone(settings["remote"])
            return quality.subprocess.CompletedProcess(args, 0, json.dumps(brief()))

        with patch.dict(os.environ, CLIO_DB_PATH="live", OPENAI_API_KEY="fake"), \
                patch.object(quality, "seed"), patch.object(quality.subprocess, "run", side_effect=invoke) as call:
            quality.run(Path("/fake"), self.cases[:1])
            self.assertEqual(call.call_count, 3)
            self.assertFalse(Path(call.call_args.kwargs["cwd"]).exists())


if __name__ == "__main__":
    unittest.main()
