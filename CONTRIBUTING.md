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
On Linux, `python3 scripts/refactor_baseline.py --runs 5 > before.json` measures imports,
a change of column type and SQL on both tables in `data/`. Rebuild after your change
and run the same command with `--compare before.json` and a new output file. A difference
in the files, schema hashes or query results makes the command fail.

## Make a release

Update the version in Cargo.toml, Cargo.lock and the changelog together. Run the Release
workflow manually to check the archives. A tag like `v0.2.0` that matches the version makes
a draft release. Check its notes, archives and checksums before publishing it.
