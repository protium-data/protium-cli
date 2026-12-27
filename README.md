# Protium CLI

The `protium` program converts, queries and checks columnar files. See the
[command line guide](docs/CLI.md) for all commands and examples.

## Build

During the split, keep the `protium`, `protium-datafusion` and `protium-cli` checkouts in the
same parent directory. Cargo uses local paths until the library releases are available.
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
id,city
1,Oslo
2,Paris
$ protium convert events.csv -o events.protium
wrote 'events.protium'
$ protium convert events.protium -o back.csv
wrote 'back.csv'
$ cat back.csv
id,city
1,Oslo
2,Paris
```

## License

The code is under the [MIT license](LICENSE). The two tables in [data](data/README.md)
are under CC BY 4.0.
