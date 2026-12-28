"""Regression checks for the command benchmark. No build or network required."""

import copy
import unittest

from refactor_baseline import compare


class Comparison(unittest.TestCase):
    def setUp(self):
        self.before = {
            "writer": "protium 0.1.0",
            "bytes": 100,
            "files": {"parquet": "abc"},
            "checks": {"sql": "3", "schema": "xyz", "typed": "123"},
            "median": {"verify": {"cpu_ms": 100, "peak_bytes": 100}},
        }
        self.after = copy.deepcopy(self.before)

    def test_timing_and_size_alerts_are_advisory(self):
        self.after["median"]["verify"].update(cpu_ms=106, peak_bytes=106)
        self.after["bytes"] = 102
        warnings = compare("table", self.before, self.after)
        self.assertEqual(len(warnings), 3)
        self.assertIn("verify", " ".join(warnings))

    def test_no_alert_at_the_threshold(self):
        self.after["bytes"] = 101
        self.after["median"]["verify"].update(cpu_ms=105, peak_bytes=105)
        self.assertEqual(compare("table", self.before, self.after), [])

    def test_same_writer_must_produce_the_same_bytes(self):
        self.after["files"]["parquet"] = "def"
        with self.assertRaisesRegex(SystemExit, "parquet"):
            compare("table", self.before, self.after, allow_version_change=True)

    def test_new_writer_requires_explicit_opt_in(self):
        self.after.update(writer="protium 0.2.0", files={"parquet": "def"})
        with self.assertRaisesRegex(SystemExit, "writer"):
            compare("table", self.before, self.after)
        self.assertEqual(compare("table", self.before, self.after, allow_version_change=True), [])

    def test_new_writer_still_checks_values_types_and_queries(self):
        self.after["writer"] = "protium 0.2.0"
        for key in ("sql", "schema", "typed"):
            with self.subTest(key=key):
                self.after["checks"] = {**self.before["checks"], key: "changed"}
                with self.assertRaisesRegex(SystemExit, key):
                    compare("table", self.before, self.after, allow_version_change=True)

    def test_missing_measurements_are_errors(self):
        del self.after["median"]["verify"]
        with self.assertRaisesRegex(SystemExit, "verify"):
            compare("table", self.before, self.after)


if __name__ == "__main__":
    unittest.main()
