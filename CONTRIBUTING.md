# Contributing

Follow the [Protium coding style](https://github.com/protium-data/protium/blob/main/STYLE.md).
Run these checks before a change is ready for review.

```bash
cargo tree --locked --all-features --invert protium
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo build --locked --no-default-features
cargo test --locked --all-features
```

If the tree command reports an ambiguous package, check the source and revision of
`protium` in the CLI and the provider. Both must use the same copy. Check the test
dependencies too.

For a bug fix, first add a test that shows the wrong result. Keep the inputs small and check
the returned values. Use plain English for documents and comments.

Keep the program name `protium`. Check the build without SQL as well as the default build.
The examples and options in the [command line guide](docs/CLI.md) are tested against the program.

Build with `cargo build --release --locked` and run `scripts/smoke-test.sh target/release/protium`.

Pull requests and pushes to main run on Linux.
Start CI manually to test on both Linux and Apple Silicon.

## Measuring commands

Use Linux or macOS with Python 3.12 or later. Compare release programs on the same machine
with the same compiler, build flags and CPU set. Run from this directory.

```bash
python3 scripts/test_baseline.py
python3 scripts/refactor_baseline.py --program path/to/old/protium > before.json
python3 scripts/refactor_baseline.py --compare before.json --summary comparison.md > after.json
```

The runner uses both tables in `data/`. It warms up each command once, then reports medians
of five runs including process startup. Set the same `--runs` for both programs.
The JSON includes each timed sample. The optional Markdown summary shows both medians
and their percentage change. The report covers
Parquet, CSV and JSON import and export, a typed conversion, verification and SQL.
Avro uses the Speed column because some other names are invalid in Avro. Container markers
are random, so the script checks the decoded values after every Avro export.

Different query results, schema hashes, values or file hashes fail the comparison.
With `--allow-version-change`, two different writer versions can produce different
Protium bytes. The script still checks decoded results and compares file hashes for
the same writer. It warns when CPU time or peak memory increases by more than 5% or
the Protium file grows by more than 1%. Repeat measurements before drawing conclusions.

The weekly Command benchmarks workflow builds the CLI at `v0.2.0` and the current
branch on the same Linux runner. You can choose another reference when starting the
workflow manually. The job summary shows the comparison. Download `command-benchmarks`
for the samples, both revisions and the machine and compiler details.

For ClickBench, run `python3 scripts/clickbench.py hits_1.parquet` with the million-row
[fixture](https://github.com/protium-data/protium/blob/main/scripts/README.md#fetch-fixturessh).
Set `PROTIUM_BIN` to choose another program. Before printing each timing, the script
checks the answers across all runs and stripe sizes. For `LIMIT`, it checks that the
rows exist and that ordered scores agree, allowing different rows for tied scores.

## Make a release

Update the version in Cargo.toml, Cargo.lock and the changelog together. Pull requests that
change the packaging workflow or scripts test both Linux archives. Run the Release workflow
manually to check those archives and the Apple Silicon archive.
A matching tag such as `v0.2.0` also builds and tests the Intel Mac archive and makes
a draft release. Check its notes, archives and checksums before publishing it.
