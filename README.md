# <img src="https://raw.githubusercontent.com/protium-data/protium/main/website/github-avatar.svg" width="36" height="36" align="top" alt="">&nbsp;Protium CLI

The `protium` program converts, queries and checks columnar files. See the
[command line guide](docs/CLI.md) for all commands and examples.

## Install

With Rust 1.95 or later, install the CLI from crates.io. If you have the 0.1 program,
read the [upgrade instructions](#upgrading-from-01) first.

```bash
cargo install --locked protium-cli
protium --version
```

For Rust 1.88 or later, add `--no-default-features` to install without SQL.

### Upgrading from 0.1

Run `cargo install --list` to see which package installed the `protium` program.
If it lists the program under `protium v0.1.0`, run `cargo uninstall protium` and
then install `protium-cli` as shown above. Your data files stay in place. If another
package owns the program, check its origin before replacing it.

## Build

Cargo fetches fixed revisions of [Protium](https://github.com/protium-data/protium)
and [its DataFusion provider](https://github.com/protium-data/protium-datafusion).
From this directory, with Rust 1.95 or later, run

```bash
cargo build --locked
cargo test --locked --all-features
```

The default build includes SQL. Use `cargo build --locked --no-default-features` to omit SQL.
The program is called `protium` in both builds.

## Example

```console
$ cat events.csv
ts,user_id,event_type,amount
2026-01-01T08:00:00Z,17,view,
2026-01-01T08:00:02Z,42,buy,19.90
2026-01-01T08:00:05Z,17,buy,5.25
2026-01-02T09:30:00Z,8,view,
2026-01-02T09:31:10Z,42,buy,7.00
2026-01-03T07:15:00Z,17,share,
$ protium convert events.csv -o events.protium
wrote 'events.protium'
$ protium sql "SELECT event_type, count(*) AS n, sum(amount) AS total
>     FROM events GROUP BY event_type ORDER BY event_type" events.protium
+------------+---+-------+
| event_type | n | total |
+------------+---+-------+
| buy        | 3 | 32.15 |
| share      | 1 |       |
| view       | 2 |       |
+------------+---+-------+
$ protium convert events.protium -o events.parquet
wrote 'events.parquet'
```

## License

The code is under the [MIT license](LICENSE). The two tables in [data](data/README.md)
are under CC BY 4.0.
