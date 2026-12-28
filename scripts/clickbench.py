#!/usr/bin/env python3
"""Measure the protium command on the ClickBench table: memory, sizes and SQL queries.

Prints the tables "SQL queries" and "Memory and size by rows per stripe" of
the Protium performance report. Times are those of whole commands, with starting the program;
each query runs 10 times. Check the results before printing the median.

Usage:
  python3 scripts/clickbench.py <hits_1.parquet>

Requires: cargo build --release --locked (or PROTIUM_BIN).
Needs no Python packages, 400 MB of disk space for a while, and runs on Linux and macOS.
"""
from collections import Counter
import os
import re
import statistics
import sys
import tempfile

import measure_command

PROTIUM = os.environ.get(
    "PROTIUM_BIN",
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "protium"),
)
RUNS = 10
# Name of the file, options of `convert`.
FILES = [
    ("131072 (default)", []),
    ("10000", ["--stripe-rows", "10000"]),
    ("0 (one stripe)", ["--stripe-rows", "0"]),
    ("131072 --optimize", ["--optimize"]),
]
QUERIES = [
    "SELECT count(*) FROM hits",
    "SELECT max(EventTime), min(EventTime) FROM hits",
    "SELECT WatchID, EventTime FROM hits LIMIT 5",
    "SELECT * FROM hits LIMIT 5",
    "SELECT count(*) FROM hits WHERE EventTime > 9999999999",
    "SELECT count(*) FROM hits WHERE RegionID = 9999999",
    "SELECT count(*) FROM hits WHERE EventTime > 1373893800",
    "SELECT count(*) FROM hits WHERE RegionID = 229",
    "SELECT count(*) FROM hits WHERE URL LIKE '%google%'",
    "SELECT URL, Title FROM hits WHERE WatchID = {one}",
    "SELECT * FROM hits WHERE WatchID = {one}",
    "SELECT RegionID, count(*) AS c FROM hits GROUP BY RegionID ORDER BY c DESC LIMIT 10",
    "SELECT * FROM hits ORDER BY EventTime DESC LIMIT 10",
]


def run(*arguments):
    """Seconds, peak memory in bytes and output of one command."""
    text, cost = measure_command.run(PROTIUM, *arguments)
    return cost["wall_ms"] / 1000, cost["peak_bytes"], text


def sql(query, path):
    return run("sql", query, f"hits={path}")


def table(text):
    # The ClickBench fixture contains numbers and binary values. Arrow prints
    # the latter in hex, so a cell cannot contain a separator or newline.
    header, *rows = [tuple(cell.strip() for cell in line[1:-1].split("|"))
                     for line in text.splitlines() if line.startswith("|")]
    return header, rows


def check_results(query, outputs, reference):
    def mismatch():
        sys.exit(f"ClickBench result mismatch for {query}")

    if " LIMIT " not in query:
        if not outputs[0].strip() or any(text != outputs[0] for text in outputs):
            mismatch()
        return

    # LIMIT can choose any rows, including different rows tied at the cutoff.
    # Check membership and multiplicity against the default layout outside the timer.
    limit = int(query.rsplit(" ", 1)[1])
    samples = [table(text) for text in outputs]
    header = samples[0][0]
    if any(fields != header or len(rows) != limit for fields, rows in samples):
        mismatch()

    if "GROUP BY" in query:
        source = query.split(" ORDER BY ")[0]
        score = "c"
    else:
        column = header.index("WatchID")
        ids = {int(row[column]) for _, rows in samples for row in rows}
        projection = query.split(" LIMIT ")[0].split(" ORDER BY ")[0]
        source = f"{projection} WHERE WatchID IN ({', '.join(map(str, sorted(ids)))})"
        score = "EventTime" if "ORDER BY" in query else None

    fields, valid = table(sql(source, reference)[2])
    if fields != header:
        mismatch()
    available = Counter(valid)
    for _, rows in samples:
        if not Counter(rows) <= available:
            mismatch()

    if score is not None:
        # Compare the ordered scores, not the identities of equal-scoring rows.
        if score == "EventTime":
            fields, valid = table(sql(
                f"SELECT EventTime FROM hits ORDER BY EventTime DESC LIMIT {limit}", reference
            )[2])
        index = fields.index(score)
        expected = sorted((int(row[index]) for row in valid), reverse=True)[:limit]
        column = header.index(score)
        for _, rows in samples:
            if [int(row[column]) for row in rows] != expected:
                mismatch()


def query_times(query, paths):
    outputs = []
    cells = []
    for path in paths:
        outputs.append(sql(query, path)[2])
        times = []
        for _ in range(RUNS):
            seconds, _, text = sql(query, path)
            times.append(seconds)
            outputs.append(text)
        cells.append(statistics.median(times))
    check_results(query, outputs, paths[0])
    return cells


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    source = sys.argv[1]
    with tempfile.TemporaryDirectory(prefix="protium_clickbench_") as work:
        print("| `--stripe-rows` | Peak RSS | Wall-clock | File |")
        print("|---|---:|---:|---:|")
        paths = []
        run("convert", source, "-o", os.path.join(work, "warm-up.protium"))
        for number, (name, options) in enumerate(FILES):
            path = os.path.join(work, f"{number}.protium")
            seconds, memory, _ = run("convert", source, "-o", path, *options)
            size = os.path.getsize(path)
            print(f"| {name} | {memory / 1e9:.2f} GB | {seconds:.1f} s | {size / 1e6:.1f} MB |",
                  flush=True)
            paths.append(path)

        # Without an order, parallel scans choose a different lookup key on each run.
        text = sql("SELECT WatchID FROM hits ORDER BY WatchID LIMIT 1 OFFSET 500000", paths[0])[2]
        one = re.search(r"\| *(-?\d+) *\|", text).group(1)

        print("\nMilliseconds, median of", RUNS, "runs:\n")
        print("| Query | " + " | ".join(name for name, _ in FILES[:3]) + " |")
        print("|---|---:|---:|---:|")
        for query in QUERIES:
            query = query.format(one=one)
            cells = query_times(query, paths[:3])
            print(f"| `{query}` | " + " | ".join(f"{s * 1000:.0f}" for s in cells) + " |",
                  flush=True)


if __name__ == "__main__":
    main()
