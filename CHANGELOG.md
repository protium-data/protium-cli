# Changelog

## Unreleased

The SQL command uses the updated DataFusion provider. See the [query guide](docs/CLI.md#queries-with-wrong-results)
for decimal comparisons, windows, joins, grouping and the queries that now report an error.

## 0.2.0 - 2026-12-28

Install `protium-cli` instead of enabling the `cli` feature of the library.
The SQL build needs Rust 1.95 and uses the 0.2.0 provider with DataFusion 56.
Use `--no-default-features` for a build without SQL on Rust 1.88.
See the [migration guide](https://github.com/protium-data/protium/blob/main/RELEASES.md#moving-from-01-to-02).

The `protium` program now builds in this repository. SQL is enabled by default.
The file format and command names are unchanged.
