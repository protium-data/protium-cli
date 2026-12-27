use protium::{CoderRegistry, ProtiumReader, Schema};
use std::io::Cursor;

const ROWS: usize = 3000;

fn combination(row: usize) -> usize {
    let block = row / 3;
    (block * block + block / 7) % 40
}

fn open(bytes: &[u8]) -> ProtiumReader<Cursor<&[u8]>> {
    ProtiumReader::new(Cursor::new(bytes), &CoderRegistry::default()).unwrap()
}

#[test]
fn the_cli_writes_and_shows_groups() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_protium"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            output.status.success(),
            text(&output.stdout) + &text(&output.stderr),
        )
    };
    let mut csv = String::from("operator,cell,power\n");
    for row in 0..ROWS {
        let c = combination(row);
        let power = row * row % 97;
        csv += &format!("op{},{},{power}\n", c % 4, c * 7919 % 100_003);
    }
    std::fs::write(dir.path().join("a.csv"), &csv).unwrap();
    let convert = [
        "convert",
        "a.csv",
        "-o",
        "a.protium",
        "--stripe-rows",
        "1000",
    ];
    let (ok, message) = run(&[&convert[..], &["--group", "operator,cell"]].concat());
    assert!(ok, "{message}");
    let (ok, stats) = run(&["stats", "a.protium"]);
    assert!(
        ok && stats.contains("operator, cell (in 3 of 3 stripes)"),
        "{stats}"
    );
    let (ok, message) = run(&["convert", "a.protium", "-o", "b.csv"]);
    assert!(ok, "{message}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.csv")).unwrap(),
        csv
    );

    // A misspelled name leaves the output alone.
    let before = std::fs::read(dir.path().join("a.protium")).unwrap();
    let (ok, message) = run(&[&convert[..], &["--group", "operator,sell"]].concat());
    assert!(!ok && message.contains("'sell'"), "{message}");
    assert!(std::fs::read(dir.path().join("a.protium")).unwrap() == before);
}

/// Choosing the groups once is enough: they are in the schema, which can be stored and
/// used for other files.
#[test]
fn groups_are_reused_with_the_schema() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_protium"));
        let output = command.current_dir(dir.path()).args(args).output().unwrap();
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{message}");
    };
    // Two files of the same kind with other values.
    for (name, seed) in [("a.csv", 7919), ("b.csv", 104_729)] {
        let mut random: u64 = seed;
        let mut csv = String::from("operator,cell,power,constant\n");
        for row in 0..ROWS {
            random = random * 48_271 % 0x7fff_ffff;
            let c = random % 40;
            let (cell, power) = (c * seed % 100_003, row * row % 97);
            csv += &format!("op{},{cell},{power},1\n", c % 4);
        }
        std::fs::write(dir.path().join(name), csv).unwrap();
    }
    run(&["optimize-schema", "a.csv", "--out", "s.json"]);
    run(&["convert", "a.csv", "-o", "a.protium", "--optimize"]);
    run(&["convert", "b.csv", "-o", "b.protium", "--schema", "s.json"]);
    run(&["convert", "b.protium", "-o", "back.csv"]);
    let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
    assert!(read("back.csv") == read("b.csv"));
    let schema = Schema::from_json(&read("s.json")).unwrap();
    assert_eq!(schema.column_groups, [["operator", "cell"]]);
    for name in ["a.protium", "b.protium"] {
        let bytes = read(name);
        let reader = open(&bytes);
        assert_eq!(*reader.schema(), schema);
        assert_eq!(
            reader.stripe_column_groups(0),
            [(vec!["operator", "cell"], 40)]
        );
    }

    // Other groups, given by hand, replace them.
    run(&[
        "convert",
        "b.csv",
        "-o",
        "c.protium",
        "--schema",
        "s.json",
        "--group",
        "cell,constant",
    ]);
    assert_eq!(
        open(&read("c.protium")).schema().column_groups,
        [["cell", "constant"]]
    );
}
