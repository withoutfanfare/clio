"""Isolated repository fixtures for the housekeeping inventory."""
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("inventory", Path(__file__).with_name("housekeeping-inventory.py"))
inventory = importlib.util.module_from_spec(spec)
spec.loader.exec_module(inventory)


class InventoryTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.herd = self.home / "Herd"
        self.herd.mkdir()
        (self.home / "Development/Code").mkdir(parents=True)

    def test_linked_checkout_keeps_alias_and_prunes_cycles(self):
        checkout = self.home / "External"
        (checkout / ".git").mkdir(parents=True)
        (checkout / "back").symlink_to(self.herd)
        (self.herd / "First").symlink_to(checkout)
        (self.herd / "Second").symlink_to(checkout)
        self.assertEqual(inventory.local(self.home), {
            "complete": True, "projects": ["external", "first", "second"],
        })
        (self.herd / "Missing").symlink_to(self.home / "absent")
        self.assertFalse(inventory.local(self.home)["complete"])

    def test_hidden_checkout_includes_scp_alias_without_slash(self):
        repo = self.herd / ".github/.git"
        repo.mkdir(parents=True)
        (repo / "config").write_text('[remote "origin"]\nurl = git@host:canonical.git\n')
        self.assertEqual(inventory.local(self.home), {
            "complete": True, "projects": ["canonical", "github"],
        })

    def test_oversized_metadata_is_incomplete_without_losing_other_projects(self):
        (self.herd / "Valid/.git").mkdir(parents=True)
        broken = self.herd / "Broken"
        broken.mkdir()
        (broken / ".git").write_text("gitdir: ../common")
        common = self.herd / "common"
        common.mkdir()
        for path in (broken / ".clio-namespace", common / "commondir", broken / ".git"):
            path.write_bytes(b"a" * 4097)
            result = inventory.local(self.home)
            self.assertFalse(result["complete"])
            self.assertIn("valid", result["projects"])
            path.unlink()

    def test_oversized_config_never_reaches_git(self):
        repo = self.herd / "Local/.git"
        repo.mkdir(parents=True)
        (repo / "config").write_bytes(b"a" * (1024 * 1024 + 1))
        with patch.object(inventory, "run") as run:
            self.assertFalse(inventory.local(self.home)["complete"])
            run.assert_not_called()

    def test_nested_worktree_has_directory_repository_namespace_and_origin(self):
        path = self.herd / "sample-worktrees/One.Ticket"
        path.mkdir(parents=True)
        common = self.home / "RenamedRepo.git"
        gitdir = common / "worktrees/One.Ticket"
        gitdir.mkdir(parents=True)
        (path / ".git").write_text(f"gitdir: {gitdir}\n")
        (gitdir / "commondir").write_text("../..\n")
        (common / "config").write_text(
            '[remote "origin"]\nurl = https://user:SECRET@example.org/team/Original_name.git?token=SECRET\n'
        )
        (path / ".clio-namespace").write_text("project:custom-project")
        (self.herd / "vendor/not-a-project/.git").mkdir(parents=True)
        self.assertEqual(inventory.local(self.home), {
            "complete": True,
            "projects": ["custom-project", "one-ticket", "original_name", "renamedrepo"],
        })

    def test_nested_checkout_inside_an_ordinary_repository_directory(self):
        repo = self.herd / "parent"
        for folder in (".git", "tools/child/.git", ".worktrees/linked/.git", "vendor/ignored/.git"):
            (repo / folder).mkdir(parents=True)
        self.assertEqual(inventory.local(self.home), {
            "complete": True, "projects": ["child", "linked", "parent"]
        })

    def test_checkout_named_like_a_generated_folder_is_included(self):
        (self.home / "Development/Code/build/.git").mkdir(parents=True)
        (self.herd / "other/.git").mkdir(parents=True)
        self.assertEqual(inventory.local(self.home), {"complete": True, "projects": ["build", "other"]})

    def test_hidden_parent_and_unreadable_generated_directory(self):
        (self.herd / ".clients/sample/.git").mkdir(parents=True)
        blocked = self.herd / "build"
        blocked.mkdir()
        original = Path.stat

        def guarded(path, *args, **kwargs):
            if path == blocked / ".git":
                raise PermissionError
            return original(path, *args, **kwargs)

        self.assertEqual(inventory.local(self.home), {"complete": True, "projects": ["sample"]})
        with patch.object(Path, "stat", guarded):
            self.assertEqual(inventory.local(self.home), {"complete": False, "projects": ["sample"]})

    def test_repository_below_eight_levels_is_included(self):
        (self.herd / ("nested/" * 8) / "example/.git").mkdir(parents=True)
        self.assertEqual(inventory.local(self.home), {"complete": True, "projects": ["example"]})

    def test_manifest_only_workspace_keeps_nested_repositories(self):
        workspace = self.herd / "team"
        (workspace / "service/.git").mkdir(parents=True)
        (workspace / "node_modules/copied/.git").mkdir(parents=True)
        (workspace / "target/dependency/.git").mkdir(parents=True)
        for marker in ("package.json", "Cargo.toml", ".clio-namespace"):
            with self.subTest(marker=marker):
                (workspace / marker).touch()
                self.assertEqual(inventory.local(self.home), {
                    "complete": True, "projects": ["service", "team"]
                })
                (workspace / marker).unlink()

    def test_pruned_worktree_still_has_an_identifiable_parent_repository(self):
        repo = self.home / "Master/.git"
        repo.mkdir(parents=True)
        (repo / "config").write_text('[remote "origin"]\nurl = git@example.org:team/Previous.git\n')
        (self.herd / "Detached").mkdir()
        (self.herd / "Detached/.git").write_text(f"gitdir: {repo}/worktrees/missing")
        self.assertEqual(inventory.local(self.home), {
            "complete": True, "projects": ["detached", "master", "previous"]
        })

    def test_inaccessible_root_or_broken_worktree_marks_partial_coverage(self):
        (self.herd / "Existing/.git").mkdir(parents=True)
        (self.herd / "Incomplete").mkdir()
        (self.herd / "Incomplete/.git").write_text("gitdir: absent")
        result = inventory.local(self.home)
        self.assertFalse(result["complete"])
        self.assertIn("existing", result["projects"])
        self.assertFalse(inventory.local(self.home / "missing")["complete"])

    def test_offline_sources_are_unknown(self):
        with patch.object(inventory, "run", side_effect=subprocess.TimeoutExpired("ssh", 1)):
            self.assertFalse(inventory.mini()["complete"])
            self.assertFalse(inventory.github()["complete"])

    def test_reject_invalid_or_empty_results(self):
        for reply in ("", "[]", '{"complete":true,"projects":["/private/project"]}'):
            with patch.object(inventory, "run", return_value=reply):
                self.assertFalse(inventory.mini()["complete"])
                self.assertFalse(inventory.github()["complete"])

    def test_github_distinguishes_archived_and_requests_all_pages(self):
        with patch.object(inventory, "run", return_value="Sample.App\tfalse\nLegacy\ttrue\n") as api:
            self.assertEqual(inventory.github(), {
                "complete": True, "active": ["sample-app"], "archived": ["legacy"]
            })
            self.assertIn("--paginate", api.call_args.args[0])


if __name__ == "__main__":
    unittest.main()
