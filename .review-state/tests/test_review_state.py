import sys
import json
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import review_state


class RecordTests(unittest.TestCase):
    def setUp(self):
        self.ledger = {"version": 1, "scope": "pr-1", "round": 0, "findings": []}
        self.finding = {
            "file": "src/example.py",
            "key": "stale-result-after-error",
            "anchor": ["return value"],
            "problem_key": "stale-result-after-error",
            "fingerprint": review_state.fingerprint("stale-result-after-error"),
            "title": "Incorrect result",
            "details": "This branch returns a stale value.",
            "tag": "bug",
            "severity": 2,
            "confidence": 9,
            "start_line": 10,
            "end_line": 10,
            "proposal": "Return the updated value.",
            "matches": None,
        }

    def test_reopened_finding_drops_its_old_resolution(self):
        review_state.record(self.ledger, [self.finding], 7, "first-head")
        entry = self.ledger["findings"][0]
        entry["thread"] = "thread-1"
        review_state._resolve(self.ledger, entry, review_state.FIXED, "operator", "fixed")

        result = review_state.record(self.ledger, [self.finding], 7, "second-head")

        self.assertEqual([entry["id"] for entry in result["reopened"]], ["RV-1"])
        self.assertEqual(entry["status"], review_state.OPEN)
        self.assertNotIn("resolution", entry)
        self.assertIsNone(entry["thread"])
        self.assertIsNone(result["reopened"][0]["resolution"])
        thread_result = review_state.apply_threads(
            self.ledger,
            [{"thread": "thread-1", "resolved": True, "resolved_by": "author"}],
        )
        self.assertEqual(thread_result["unknown"], ["thread-1"])
        self.assertEqual(entry["status"], review_state.OPEN)

    def test_findings_with_the_same_anchor_keep_distinct_problem_keys(self):
        second = self.finding | {
            "key": "missing-short-result-check",
            "problem_key": "missing-short-result-check",
            "fingerprint": review_state.fingerprint("missing-short-result-check"),
            "title": "Short result is unchecked",
        }

        result = review_state.record(self.ledger, [self.finding, second], 7, "first-head")

        self.assertEqual(len(result["new"]), 2)
        self.assertEqual(len(self.ledger["findings"]), 2)
        self.assertEqual(self.ledger["findings"][0]["anchor"], self.ledger["findings"][1]["anchor"])

    def test_reconcile_requires_review_before_marking_missing_anchor_fixed(self):
        review_state.record(self.ledger, [self.finding], 7, "first-head")
        with patch.object(review_state, "anchor_present", return_value=False):
            result = review_state.reconcile(self.ledger)

        self.assertEqual([entry["id"] for entry in result["needs_review"]], ["RV-1"])
        self.assertEqual(self.ledger["findings"][0]["status"], review_state.OPEN)

    def test_non_string_tag_returns_ledger_error(self):
        raw = self.finding | {"tag": [], "anchor": "return value"}
        raw.pop("problem_key")
        raw.pop("fingerprint")
        with patch.object(review_state, "_repo_file"):
            with self.assertRaisesRegex(review_state.LedgerError, "`tag`"):
                review_state.parse_finding(raw, 0)

    def test_prior_includes_context_and_confidence(self):
        review_state.record(self.ledger, [self.finding], 7, "first-head")

        finding = review_state.prior(self.ledger)[review_state.OPEN][0]

        self.assertEqual(finding["key"], self.finding["key"])
        self.assertEqual(finding["confidence"], 9)
        self.assertEqual(finding["details"], self.finding["details"])
        self.assertEqual(finding["proposal"], self.finding["proposal"])
        self.assertEqual(finding["anchor"], "return value")


class CleanTreeTests(unittest.TestCase):
    def test_untracked_files_are_included_in_clean_tree_check(self):
        with patch.object(review_state, "_git", return_value="?? source.py") as git:
            with self.assertRaises(review_state.LedgerError):
                review_state._require_clean(allow_dirty=False)

        git.assert_called_once_with("status", "--porcelain", "--untracked-files=normal")


class LedgerLoadingTests(unittest.TestCase):
    def test_findings_container_and_entries_are_validated(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            path = Path(temp_dir) / "ledger.json"
            for findings in ({}, [{}]):
                path.write_text(
                    json.dumps(
                        {"version": 1, "scope": "pr-1", "round": 0, "findings": findings}
                    ),
                    encoding="utf-8",
                )
                with self.subTest(findings=findings), self.assertRaisesRegex(
                    review_state.LedgerError, "not a valid ledger"
                ):
                    review_state.load(path, "pr-1")

            path.write_text(
                json.dumps({"version": 1, "scope": "pr-1", "round": 0, "findings": []}),
                encoding="utf-8",
            )
            self.assertEqual(review_state.load(path, "pr-1")["findings"], [])


class LedgerLockTests(unittest.TestCase):
    def test_same_scope_lock_blocks_a_second_writer(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            path = Path(temp_dir) / "ledger.json"
            attempting = threading.Event()
            entered = threading.Event()

            def writer():
                attempting.set()
                with review_state.locked(path):
                    entered.set()

            with review_state.locked(path):
                thread = threading.Thread(target=writer)
                thread.start()
                self.assertTrue(attempting.wait(timeout=1))
                self.assertFalse(entered.is_set())
            thread.join(timeout=1)

            self.assertTrue(entered.is_set())


if __name__ == "__main__":
    unittest.main()
