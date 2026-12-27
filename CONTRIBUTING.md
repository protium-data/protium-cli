# Contributing

Follow the [Protium coding style](https://github.com/protium-data/protium/blob/main/STYLE.md).
Use the local checkouts described in the [README](README.md). Run these checks before a change
is ready for review.

```bash
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo build --locked --no-default-features
cargo test --locked --all-features
```

For a bug fix, first add a test that shows the wrong result. Keep the inputs small and check
the returned values. Use plain English for documents and comments.

Keep the program name `protium`. Check the build without SQL as well as the default build.
The examples and options in the [command line guide](docs/CLI.md) are tested against the program.
