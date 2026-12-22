"""Offline checks for the benchmark judge; no model calls."""
import unittest
from run import judge


class CeilingTests(unittest.TestCase):
    def test_pre_cap_non_explicit_count_catches_trimmed_overrun(self):
        self.assertTrue(any("ceiling ignored" in failure for failure in judge("other", [], 4)))
        self.assertFalse(any("ceiling ignored" in failure for failure in judge("other", [], 3)))

    def test_explicit_commitments_may_extend_stored_total(self):
        knowledge = [{"kind": "fact"}] * 3
        explicit = [{"kind": "task", "attention": {"explicitness": "explicit"}}] * 2
        self.assertEqual(judge("other", knowledge + explicit, 3), [])

    def test_work_records_are_unwanted_even_after_a_commit(self):
        self.assertEqual(judge("07", []), [])
        self.assertTrue(judge("07", [{"kind": "receipt"}]))
        self.assertTrue(judge("07", [{"kind": "note", "lifetime": "status"}]))
        self.assertEqual(judge("09", [{"kind": "fact", "content": "Limit is now 20."}]), [])

    def test_recurring_workflow_keeps_only_changes_and_explicit_reminders(self):
        rule = {"kind": "decision", "content": "Order members alphabetically.",
                "namespace": "project:boards"}
        check = {"kind": "task", "content": "Check the new order with the team.",
                 "namespace": "project:boards",
                 "attention": {"explicitness": "explicit", "trigger": "project-session"}}
        self.assertEqual(judge("11", []), [])
        self.assertTrue(judge("11", [rule]))
        self.assertTrue(judge("12", [rule]))
        self.assertEqual(judge("12", [rule, check]), [])
        self.assertEqual(judge("12", [{**rule, "content": "Sort members by name in alphabetical order."}, check]), [])
        self.assertTrue(judge("12", [{**rule, "content": "Sort members alphabetically in the CSV export."}, check]))
        for text in ("Review the order of the members on my own.",
                     "Check the release totals with the team and note that members are sorted alphabetically.",
                     "Check the release totals with the team, then sort members alphabetically.",
                     "Check the release totals with the team once members are sorted alphabetically."):
            self.assertTrue(judge("12", [rule, {**check, "content": text}]))
        self.assertEqual(judge("12", [rule, {**check, "content":
            "Check with the team that members are sorted alphabetically."}]), [])
        self.assertTrue(judge("12", [{**rule, "content":
            "Sort members by seniority and use alphabetical order to break ties."}, check]))
        self.assertTrue(judge("12", [{**rule, "attention": check["attention"], "content":
            "Sort members alphabetically. Check the new order with the team."}, check]))
        self.assertEqual(judge("12", [{**rule, "content":
            "Sort members alphabetically so new starters no longer have to search the old list."}, check]), [])
        self.assertTrue(judge("12", [{**rule, "lifetime": "status", "resolves": "a"}, check]))
        self.assertTrue(judge("12", [{**rule, "content":
            "Sort members alphabetically. Keep the standing colours and page title."}, check]))
        self.assertTrue(judge("12", [rule, {**check, "content": "Check the new deployment order with the team."}]))
        for text in ("Consider whether to sort members alphabetically.", "We could sort members alphabetically.",
                     "Do not sort members alphabetically.", "Members aren't ordered alphabetically.",
                     "Sort projects alphabetically.", "Sort members in reverse alphabetical order."):
            self.assertTrue(judge("12", [{**rule, "content": text}, check]), text)
        for wrong in ({"content": "Check the new order of deployment steps with the team."},
                      {"content": "Check the build logs."}, {"content": "Check the build order."},
                      {"content": "Check the team’s build order."}, {"namespace": "global"},
                      {"attention": {"explicitness": "explicit"}}):
            self.assertTrue(judge("12", [rule, {**check, **wrong}]), wrong)
        self.assertTrue(judge("12", [{**rule, "namespace": "global"}, check]))
        for text in ("Check and confirm the new order with the team.",
                     "Check and confirm the member order with the team."):
            with self.subTest(reminder=text):
                self.assertEqual(judge("12", [rule, {**check, "content": text}]), [])
        for text in ("From now on, sort members alphabetically, starting on the next refresh.",
                     "We previously sorted by seniority, but from now on sort members alphabetically."):
            with self.subTest(rule=text):
                self.assertEqual(judge("12", [{**rule, "content": text}, check]), [])
        for text in ("We previously sorted members alphabetically. From now on, sort members by seniority.",
                     "Sort members alphabetically for this refresh only.",
                     "From now on, sort members alphabetically for this refresh only.",
                     "We previously sorted members alphabetically, but from now on sort members by seniority."):
            self.assertTrue(judge("12", [{**rule, "content": text}, check]), text)
        merged = {**rule, "content": "Sort alphabetically and check with the team.",
                  "attention": check["attention"]}
        self.assertTrue(judge("12", [merged, {"kind": "fact", "content": "Team totals changed."}]))


if __name__ == "__main__":
    unittest.main()
