#!/usr/bin/env python3
"""Compare the outputs and costs of two builds on the measurement tables."""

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


def measure(program, source, work, runs):
    checks = {"input": digest(source)}
    times = {}

    def sample(name, *args, output=None):
        def once():
            if output is not None:
                output.unlink(missing_ok=True)
            text, cost = run(program, *args)
            if output is not None:
                value = digest(output)
            else:
                value = text.strip()
            if checks.setdefault(name, value) != value:
                sys.exit(f"{source.name}: inconsistent output for {name}")
            return cost

        once()  # Warm up the file cache.
        costs = [once() for _ in range(runs)]
        times[name] = {key: statistics.median(c[key] for c in costs) for key in costs[0]}

    table = work / "table.protium"
    sample("parquet", "convert", source, "-o", table, output=table)
    checks["bytes"] = table.stat().st_size
    run(program, "verify", table)
    catalog = work / "catalog"
    run(program, "convert", source, "-o", work / "external.protium", "--catalog", catalog)
    checks["schema"] = run(program, "catalog", "list", catalog)[0].strip()
    # Change one column of each table from i64 to f64. The values fit exactly.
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

    for extension in ("csv", "json"):
        exported = work / f"table.{extension}"
        run(program, "convert", table, "-o", exported)
        checks[f"export_{extension}"] = digest(exported)
        out = work / f"{extension}.protium"
        sample(extension, "convert", exported, "-o", out, output=out)
        run(program, "verify", out)

    query = 'SELECT count(*) AS n FROM measurements WHERE "Speed" > 1'
    sample("sql", "sql", query, f"measurements={table}")
    return {"checks": checks, "median": times}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--program", type=Path, default=Path("target/release/protium"))
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--compare", type=Path, help="check outputs against an earlier report")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    earlier = json.loads(args.compare.read_text()) if args.compare else None
    report = {"runs": args.runs, "program": digest(args.program), "tables": {}}
    for name in ("dtu-4g", "ucc-4g"):
        with tempfile.TemporaryDirectory() as work:
            table = measure(args.program.resolve(), Path(f"data/{name}.parquet"), Path(work), args.runs)
        report["tables"][name] = table
        if earlier is not None:
            old = earlier["tables"][name]["checks"]
            new = table["checks"]
            for key in old.keys() | new.keys():
                if old.get(key) != new.get(key):
                    sys.exit(f"{name}: {key} changed from {old.get(key)} to {new.get(key)}")
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
