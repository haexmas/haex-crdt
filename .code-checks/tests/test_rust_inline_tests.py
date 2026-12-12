import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check  # noqa: E402


class RustInlineTestDetectionTests(unittest.TestCase):
    def test_test_module_example_in_block_comment_is_ignored(self):
        source = b"/* Example: #[cfg(test)] mod tests { } */\nfn production() {}"

        self.assertIsNone(check._INLINE_TESTS[".rs"](source))

    def test_test_module_in_code_is_detected(self):
        source = b"#[cfg(test)]\nmod tests {\n    fn helper() {}\n}"

        self.assertIsNotNone(check._INLINE_TESTS[".rs"](source))


if __name__ == "__main__":
    unittest.main()
