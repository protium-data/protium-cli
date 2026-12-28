"""Regression checks for the command benchmark. No build or network required."""

import copy
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import clickbench
import refactor_baseline as baseline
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

    def test_summary_includes_median_changes_and_warnings(self):
        self.before["median"]["verify"]["wall_ms"] = 0
        self.after["median"]["verify"].update(wall_ms=1, cpu_ms=106, peak_bytes=95)
        self.after["bytes"] = 101
        before = {"runs": 5, "tables": {"table": self.before}}
        after = {"runs": 5, "tables": {"table": self.after}}
        warnings = compare("table", self.before, self.after)
        result = baseline.summary(before, after, warnings)
        for text in ("table", "verify", "+6.0%", "-5.0%", "+1.0%", "n/a", warnings[0]):
            self.assertIn(text, result)

    def test_measurements_keep_each_sample_and_exclude_warmup(self):
        def sample():
            ms = next(times)
            return {"wall_ms": ms, "cpu_ms": ms * 2, "peak_bytes": 100}

        times = iter([1000, 5, 1, 2])
        samples, median = baseline.measure_runs(sample, 3)
        self.assertEqual([cost["wall_ms"] for cost in samples], [5, 1, 2])
        self.assertEqual(median, {"wall_ms": 2, "cpu_ms": 4, "peak_bytes": 100})

    def test_comparison_requires_matching_runs_and_tables(self):
        with tempfile.TemporaryDirectory() as work:
            earlier = Path(work) / "before.json"
            for runs, tables, message in [(7, ["dtu-4g", "ucc-4g"], "runs"),
                                          (5, ["dtu-4g"], "tables")]:
                earlier.write_text(json.dumps({"runs": runs, "tables": dict.fromkeys(tables)}))
                with (
                    self.subTest(message=message),
                    patch("sys.argv", ["baseline", "--program", __file__, "--compare", str(earlier)]),
                    patch.object(baseline, "measure") as measure,
                    self.assertRaisesRegex(SystemExit, message),
                ):
                    baseline.main()
                measure.assert_not_called()


class ClickBench(unittest.TestCase):
    def test_conflicting_counts_are_not_reported(self):
        def fake_run(command, *args):
            if command == "convert":
                Path(args[2]).touch()
                return 0.1, 100, ""
            query, table = args
            count = 9 if table.endswith("/1.protium") else 12
            return 0.1, 100, f"| count(*) |\n| {count} |\n"

        report = io.StringIO()
        with (
            patch.object(clickbench, "run", fake_run),
            patch.object(clickbench, "QUERIES", ["SELECT count(*) FROM hits"]),
            patch("sys.argv", ["clickbench.py", "sample.parquet"]),
            redirect_stdout(report),
            self.assertRaisesRegex(SystemExit, "count"),
        ):
            clickbench.main()
        self.assertNotIn("100 | 100 | 100", report.getvalue())

    def test_a_single_changed_run_stops_the_report(self):
        values = [(0.01, 100, text) for text in ("12", "12", "9", "12")]
        with (
            patch.object(clickbench, "sql", side_effect=values),
            patch.object(clickbench, "RUNS", 3),
        ):
            with self.assertRaisesRegex(SystemExit, "count"):
                clickbench.query_times("SELECT count(*) FROM hits", ["table"])

    def test_unordered_limit_preserves_rows_and_multiplicity(self):
        query = "SELECT WatchID, EventTime FROM hits LIMIT 5"
        columns = "| WatchID | EventTime |\n"
        rows = [f"| {i} | {i + 1} |\n" for i in range(6)]
        reference = columns + "".join(rows)
        first = columns + "".join(rows[:5])
        other = columns + "".join(reversed(rows[1:]))
        with patch.object(clickbench, "sql", return_value=(0, 0, reference)):
            clickbench.check_results(query, [first, other], "table")
            changed = first.replace("| 4 | 5 |", "| 4 | 6 |")
            for bad in [first + rows[0], columns + rows[0] * 5, changed]:
                with self.subTest(bad=bad), self.assertRaisesRegex(SystemExit, "LIMIT"):
                    clickbench.check_results(query, [first, bad], "table")

    def test_ordered_limit_permits_ties_not_lower_scores(self):
        query = ("SELECT RegionID, count(*) AS c FROM hits GROUP BY RegionID "
                 "ORDER BY c DESC LIMIT 10")
        columns = "| RegionID | c |\n"
        top = "".join(f"| {i} | {20 - i} |\n" for i in range(9))
        first = columns + top + "| 9 | 11 |\n"
        other = columns + top + "| 10 | 11 |\n"
        lower = columns + top + "| 11 | 10 |\n"
        reference = first + "| 10 | 11 |\n| 11 | 10 |\n"
        with patch.object(clickbench, "sql", return_value=(0, 0, reference)):
            clickbench.check_results(query, [first, other], "table")
            with self.assertRaisesRegex(SystemExit, "LIMIT"):
                clickbench.check_results(query, [first, lower], "table")

    def test_top_hits_can_differ_only_at_equal_times(self):
        query = "SELECT * FROM hits ORDER BY EventTime DESC LIMIT 10"
        columns = "| WatchID | EventTime |\n"
        top = "".join(f"| {i} | {20 - i} |\n" for i in range(9))
        first = columns + top + "| 9 | 11 |\n"
        other = columns + top + "| 10 | 11 |\n"
        lower = columns + top + "| 11 | 10 |\n"
        reference = first + "| 10 | 11 |\n| 11 | 10 |\n"
        with patch.object(clickbench, "sql", return_value=(0, 0, reference)):
            clickbench.check_results(query, [first, other], "table")
            with self.assertRaisesRegex(SystemExit, "LIMIT"):
                clickbench.check_results(query, [first, lower], "table")


if __name__ == "__main__":
    unittest.main()
