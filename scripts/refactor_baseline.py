#!/usr/bin/env python3
"""Compare correctness, time and memory on the DTU and UCC measurement tables."""

import argparse
import hashlib
import json
from pathlib import Path
import statistics
import sys
import tempfile

from measure_command import run


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def measure_runs(once, runs):
    """Check a warmup, then keep the measurements behind each median."""
    once()
    samples = [once() for _ in range(runs)]
    median = {key: statistics.median(cost[key] for cost in samples) for key in samples[0]}
    return samples, median


def measure(program, source, work, runs):
    checks = {"input": digest(source)}
    files = {}
    samples = {}
    times = {}

    def sample(name, *args, output=None, check=None):
        def once():
            if output is not None:
                output.unlink(missing_ok=True)
            text, cost = run(program, *args)
            # Output checks and preparation are outside the timed command.
            if check is not None:
                value = check(output)
            elif output is not None:
                value = digest(output)
            else:
                value = text.strip().replace(str(work), "<work>")
            group = files if output and output.suffix == ".protium" else checks
            if group.setdefault(name, value) != value:
                sys.exit(f"{source.name}: inconsistent output for {name}")
            return cost

        samples[name], times[name] = measure_runs(once, runs)

    def values(path):
        exported = work / "values.json"
        exported.unlink(missing_ok=True)
        run(program, "convert", path, "-o", exported)
        return digest(exported)

    def describe(name, path):
        stats = json.loads(run(program, "stats", path, "--json")[0])
        checks[name] = {
            "rows": stats["rows"],
            "columns": [[c["name"], c["type"], c["rows_non_null"]] for c in stats["columns"]],
            "values": values(path),
        }
        return stats

    table = work / "table.protium"
    sample("parquet", "convert", source, "-o", table, output=table)
    stats = describe("parquet", table)
    sample("verify", "verify", table)
    catalog = work / "catalog"
    run(program, "convert", source, "-o", work / "external.protium", "--catalog", catalog)
    checks["schema"] = run(program, "catalog", "list", catalog)[0].strip()

    # Each table has an integer column that fits exactly in double precision.
    schema = json.loads(run(program, "infer-schema", source)[0])
    name = "Speed" if source.stem == "ucc-4g" else "#Sat"
    column = next(c for c in schema["columns"] if c["name"] == name)
    column["logical_type"]["inner"]["data_type"] = "f64"
    column["encodings"][-1] = [{"id": "decimal_float"}]
    target = work / "schema.json"
    target.write_text(json.dumps(schema))
    converted = work / "typed.protium"
    sample("typed", "convert", source, "--strict-schema", "--schema", target,
           "-o", converted, output=converted)
    run(program, "verify", converted)
    describe("typed", converted)

    for extension in ("csv", "json", "parquet"):
        exported = work / f"table.{extension}"
        sample(f"export_{extension}", "convert", table, "-o", exported, output=exported)
        out = work / f"{extension}.protium"
        if extension == "parquet":
            run(program, "convert", exported, "-o", out)
            key = "parquet_roundtrip"
        else:
            key = extension
            sample(key, "convert", exported, "-o", out, output=out)
        run(program, "verify", out)
        describe(key, out)

    # Some original column names are illegal in Avro. Container sync markers
    # are random, so compare decoded values on every export.
    speed = work / "speed.protium"
    run(program, "slice", table, "--columns", "Speed", "-o", speed)
    expected = values(speed)
    avro = work / "speed.avro"
    imported = work / "avro.protium"

    def check_avro(path):
        imported.unlink(missing_ok=True)
        run(program, "convert", path, "-o", imported)
        if values(imported) != expected:
            sys.exit(f"{source.name}: Speed changed during the Avro round trip")
        return expected

    sample("export_avro", "convert", speed, "-o", avro, output=avro, check=check_avro)
    sample("avro", "convert", avro, "-o", imported, output=imported)
    run(program, "verify", imported)
    describe("avro", imported)
    query = 'SELECT count(*) AS n FROM measurements WHERE "Speed" > 1'
    sample("sql", "sql", query, f"measurements={table}")
    return {"writer": stats["written_by"], "bytes": table.stat().st_size,
            "checks": checks, "files": files, "median": times, "samples": samples}


def compare(name, before, after, *, allow_version_change=False):
    """Stop for incorrect results, warn for increases in resource use."""
    warnings = []

    def require_equal(key, old, new):
        if old != new:
            sys.exit(f"{name}: {key} changed from {old} to {new}")

    def alert(key, old, new, percent):
        if new * 100 > old * (100 + percent):
            warnings.append(f"{name}: {key} increased from {old:g} to {new:g} (limit {percent}%)")

    require_equal("checks", sorted(before["checks"]), sorted(after["checks"]))
    require_equal("files", sorted(before["files"]), sorted(after["files"]))
    for key in sorted(before["checks"]):
        require_equal(key, before["checks"].get(key), after["checks"].get(key))
    if not allow_version_change or before["writer"] == after["writer"]:
        require_equal("writer", before["writer"], after["writer"])
        for key in sorted(before["files"]):
            require_equal(key, before["files"].get(key), after["files"].get(key))
    alert("file bytes", before["bytes"], after["bytes"], 1)
    require_equal("commands", sorted(before["median"]), sorted(after["median"]))
    for command, costs in before["median"].items():
        for key in ("cpu_ms", "peak_bytes"):
            alert(f"{command} {key}", costs[key], after["median"][command][key], 5)
    return warnings


def summary(before, after, warnings):
    """Show both medians so that the reader can judge changes in short commands."""
    def change(old, new, unit=1, digits=2):
        delta = f"{(new / old - 1) * 100:+.1f}%" if old else "n/a"
        return f"{old / unit:,.{digits}f} → {new / unit:,.{digits}f} ({delta})"

    lines = [
        "## Command benchmarks", "",
        f"Result checks passed. Each entry compares the reference with the current build "
        f"using the median of {after['runs']} runs after one warmup.", "",
    ]
    if warnings:
        lines.extend(f"- {warning}" for warning in warnings)
        lines.append("")
    for name, table in after["tables"].items():
        old = before["tables"][name]
        lines.extend([
            f"### {name}", "",
            f"The file size in bytes changed from {change(old['bytes'], table['bytes'], digits=0)}.", "",
            "| Command | Wall time (ms) | CPU time (ms) | Peak memory (MiB) |",
            "|---|---:|---:|---:|",
        ])
        for command, costs in table["median"].items():
            earlier = old["median"][command]
            cells = [change(earlier[key], costs[key]) for key in ("wall_ms", "cpu_ms")]
            cells.append(change(earlier["peak_bytes"], costs["peak_bytes"], 1024 ** 2))
            lines.append(f"| `{command}` | " + " | ".join(cells) + " |")
        lines.append("")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--program", type=Path, default=Path("target/release/protium"))
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--compare", type=Path, help="check outputs against an earlier report")
    parser.add_argument("--summary", type=Path, help="write the comparison as Markdown")
    parser.add_argument("--allow-version-change", action="store_true",
                        help="compare decoded results across different writer versions")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    if args.summary and not args.compare:
        parser.error("--summary requires --compare")
    names = ("dtu-4g", "ucc-4g")
    earlier = json.loads(args.compare.read_text()) if args.compare else None
    if earlier is not None:
        if earlier["runs"] != args.runs:
            sys.exit(f"Match the reference with --runs {earlier['runs']}")
        if sorted(earlier["tables"]) != sorted(names):
            sys.exit("The reference and this build must measure the same tables")
    warnings = []
    report = {"runs": args.runs, "program": digest(args.program), "tables": {}}
    for name in names:
        with tempfile.TemporaryDirectory() as work:
            table = measure(args.program.resolve(), Path(f"data/{name}.parquet"), Path(work), args.runs)
        report["tables"][name] = table
        if earlier is not None:
            warnings.extend(compare(name, earlier["tables"][name], table,
                                    allow_version_change=args.allow_version_change))
    for warning in warnings:
        print("Warning:", warning, file=sys.stderr)
    if args.summary:
        args.summary.write_text(summary(earlier, report, warnings), encoding="utf-8")
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
