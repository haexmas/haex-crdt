import sys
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
            "anchor": ["return value"],
            "fingerprint": "abc123",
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
        review_state._resolve(self.ledger, entry, review_state.FIXED, "operator", "fixed")

        result = review_state.record(self.ledger, [self.finding], 7, "second-head")

        self.assertEqual([entry["id"] for entry in result["reopened"]], ["RV-1"])
        self.assertEqual(entry["status"], review_state.OPEN)
        self.assertNotIn("resolution", entry)
        self.assertIsNone(result["reopened"][0]["resolution"])

    def test_prior_includes_context_and_confidence(self):
        review_state.record(self.ledger, [self.finding], 7, "first-head")

        finding = review_state.prior(self.ledger)[review_state.OPEN][0]

        self.assertEqual(finding["confidence"], 9)
        self.assertEqual(finding["details"], self.finding["details"])
        self.assertEqual(finding["proposal"], self.finding["proposal"])
        self.assertEqual(finding["anchor"], "return value")


class CleanTreeTests(unittest.TestCase):
    def test_untracked_files_are_included_in_clean_tree_check(self):
        with patch.object(review_state, "_git", return_value="?? source.py") as git:
            with self.assertRaises(review_state.LedgerError):
                review_state._require_clean(allow_dirty=False)

        git.assert_called_once_with("status", "--porcelain")


if __name__ == "__main__":
    unittest.main()
