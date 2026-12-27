//! Integration tests for the `protium catalog` subcommand group and
//! `--catalog` flag on `protium convert` / `protium verify`.
//!
//! # Coverage
//!
//! 1. `convert --catalog` + `verify --catalog`: CSV → catalog-mode .protium round-trip
//! 2. Commands that read a catalog-mode file without its catalog: what they say, and that they create nothing
//! 3. `.protium` → CSV with `--catalog` (export path with resolver)
//! 4. `protium catalog list <DIR>` lists registered hashes (one per line, 64 hex chars)
//! 5. `protium catalog verify <DIR>` clean → "OK: N schema(s)"
//! 6. `protium catalog verify <DIR>` corrupted → non-zero exit, and the names of the files
//! 7. `convert --catalog` with neither side `.protium` → stderr "no effect" warning (command errors as expected)
//! 8. `convert --catalog` that fails leaves the catalog as it was

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use assert_cmd::Command;
use assert_cmd::assert::Assert;
use predicates::prelude::*;
use predicates::str::contains;
use protium::catalog::{Catalog, canonicalize_json, schema_hash};
use protium::{CoderRegistry, CoderSpec, ColumnData, ColumnSpec, DataType, LogicalColumn, Schema};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Commands that read `x.protium`.
const READING_COMMANDS: [&str; 4] = [
    "stats x.protium",
    "verify x.protium",
    "slice x.protium -o out.protium --columns id",
    "convert x.protium -o out.csv",
];

/// Run the program in the directory `dir`, with arguments that have no spaces.
fn run(dir: &TempDir, args: &str) -> Assert {
    let mut command = protium_cmd();
    command.current_dir(dir).args(args.split(' ')).assert()
}

/// The names of the files in the directory `name` of `dir`.
fn files_in(dir: &TempDir, name: &str) -> Vec<String> {
    let files = fs::read_dir(dir.path().join(name)).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.collect();
    names.sort();
    names
}

fn schema_with(column: &str) -> Schema {
    let zstd = vec![CoderSpec::new("zstd")];
    Schema::new(vec![ColumnSpec::primitive(column, DataType::I64, zstd)])
}

/// Write a minimal CSV fixture with 3 columns.
fn write_csv_fixture(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("data.csv");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(f, "id,value,label").unwrap();
    writeln!(f, "1,1.5,alpha").unwrap();
    writeln!(f, "2,2.5,beta").unwrap();
    writeln!(f, "3,3.5,gamma").unwrap();
    path
}

// ---------------------------------------------------------------------------
// 1. convert --catalog (import) + verify --catalog round-trip
// ---------------------------------------------------------------------------

#[test]
fn convert_and_verify_with_catalog() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");
    fs::create_dir_all(&cat_dir).unwrap();

    let csv = write_csv_fixture(&dir);
    let protium = dir.path().join("out.protium");

    // Convert CSV → .protium with catalog mode.
    protium_cmd()
        .arg("convert")
        .arg(&csv)
        .arg("-o")
        .arg(&protium)
        .arg("--catalog")
        .arg(&cat_dir)
        .assert()
        .success();

    assert!(protium.exists(), ".protium file was not created");

    // The header must flag external-schema / catalog mode (PROTIUM + version byte 1 + flags 0x01).
    let bytes = fs::read(&protium).unwrap();
    assert_eq!(
        &bytes[..9],
        b"PROTIUM\x01\x01",
        "expected catalog-mode header for catalog output, got {:?}",
        &bytes[..9]
    );

    // Verify the file using the catalog resolver.
    protium_cmd()
        .arg("verify")
        .arg(&protium)
        .arg("--catalog")
        .arg(&cat_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// 2. Files in catalog mode without their catalog
// ---------------------------------------------------------------------------

#[test]
fn commands_ask_for_the_catalog_that_a_file_needs() {
    let dir = TempDir::new().unwrap();
    write_csv_fixture(&dir);
    run(&dir, "convert data.csv -o x.protium --catalog catalog").success();
    for command in READING_COMMANDS {
        let message = "has its schema in a catalog; give its directory with --catalog";
        run(&dir, command)
            .code(1)
            .stdout("")
            .stderr(contains("'x.protium'").and(contains(message)))
            .stderr(contains("resolver").not());
        assert!(!dir.path().join("out.csv").exists(), "{command}");
    }
}

#[test]
fn commands_name_a_catalog_that_does_not_have_the_schema() {
    let dir = TempDir::new().unwrap();
    write_csv_fixture(&dir);
    run(&dir, "convert data.csv -o x.protium --catalog catalog").success();
    let schema = files_in(&dir, "catalog").remove(0).replace(".json", "");
    fs::create_dir(dir.path().join("other")).unwrap();
    for command in READING_COMMANDS {
        run(&dir, &format!("{command} --catalog other"))
            .code(1)
            .stdout("")
            .stderr(contains("'x.protium'").and(contains("'other'")))
            .stderr(contains(schema.as_str()))
            .stderr(contains("resolver").not());
    }
}

/// A directory that does not exist is a typing error.
#[test]
fn commands_that_only_read_do_not_create_a_catalog() {
    let dir = TempDir::new().unwrap();
    write_csv_fixture(&dir);
    let commands = ["catalog list catalgo", "catalog verify catalgo"].map(str::to_owned);
    let reading = READING_COMMANDS.map(|command| format!("{command} --catalog catalgo"));
    // Also if the file does not need a catalog.
    for file in [
        "convert data.csv -o x.protium --catalog catalog",
        "convert data.csv -o x.protium",
    ] {
        run(&dir, file).success();
        for command in commands.iter().chain(&reading) {
            run(&dir, command)
                .code(1)
                .stdout("")
                .stderr(contains("'catalgo'").and(contains("No such file or directory")));
            assert!(!dir.path().join("catalgo").exists(), "{command}");
        }
    }
}

// ---------------------------------------------------------------------------
// 3. protium → CSV with --catalog (export with resolver)
// ---------------------------------------------------------------------------

#[test]
fn export_catalog_protium_to_csv() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");

    // Write a catalog-mode file via the API directly (no CLI for write, use library).
    let schema = Schema::new(vec![
        ColumnSpec::primitive(
            "x",
            DataType::I64,
            vec![
                CoderSpec::new("delta"),
                CoderSpec::new("leb128"),
                CoderSpec::new("zstd"),
            ],
        ),
        ColumnSpec::utf8(
            "label",
            vec![
                CoderSpec::new("delta"),
                CoderSpec::new("leb128"),
                CoderSpec::new("zstd"),
            ],
            vec![CoderSpec::new("zstd")],
        ),
    ]);

    let protium_path = dir.path().join("api_written.protium");
    {
        let catalog = Catalog::open(&cat_dir).unwrap();
        let registry = CoderRegistry::default();
        let protium_file = fs::File::create(&protium_path).unwrap();
        let mut w = catalog
            .open_writer(protium_file, schema, &registry)
            .unwrap();
        w.write_column(
            "x",
            LogicalColumn::Primitive(ColumnData::I64(vec![10, 20, 30])),
        )
        .unwrap();
        w.write_column("label", LogicalColumn::utf8(["a", "b", "c"]).unwrap())
            .unwrap();
        w.finish().unwrap();
    }

    // Now export via CLI with --catalog.
    let csv_out = dir.path().join("roundtrip.csv");
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&csv_out)
        .arg("--catalog")
        .arg(&cat_dir)
        .assert()
        .success();

    assert!(csv_out.exists(), "output CSV not created");
    let content = fs::read_to_string(&csv_out).unwrap();
    assert!(
        content.contains("10"),
        "expected value '10' in CSV output: {content}"
    );
    assert!(
        content.contains("label"),
        "expected header 'label' in CSV output: {content}"
    );
}

// ---------------------------------------------------------------------------
// 4. protium catalog list <DIR>
// ---------------------------------------------------------------------------

#[test]
fn catalog_list_shows_hashes() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");

    // Register two distinct schemas via the API.
    let catalog = Catalog::open(&cat_dir).unwrap();
    let schema_a = Schema::new(vec![ColumnSpec::primitive(
        "a",
        DataType::I64,
        vec![CoderSpec::new("zstd")],
    )]);
    let schema_b = Schema::new(vec![ColumnSpec::primitive(
        "b",
        DataType::I32,
        vec![CoderSpec::new("zstd")],
    )]);
    let hash_a = catalog.add_schema(&schema_a).unwrap();
    let hash_b = catalog.add_schema(&schema_b).unwrap();

    // Run `protium catalog list`.
    let output = protium_cmd()
        .arg("catalog")
        .arg("list")
        .arg(&cat_dir)
        .assert()
        .success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();

    assert_eq!(
        lines.len(),
        2,
        "expected 2 hash lines, got {}: {stdout}",
        lines.len()
    );

    // Each line must be exactly 64 lowercase hex chars.
    for line in &lines {
        assert_eq!(line.len(), 64, "expected 64-char hash, got: '{line}'");
        assert!(
            line.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()),
            "expected lowercase hex, got: '{line}'"
        );
    }

    // Both registered hashes must appear.
    let expected_a = hash_a.to_hex().to_string();
    let expected_b = hash_b.to_hex().to_string();
    assert!(
        lines.contains(&expected_a.as_str()),
        "hash_a not found in output: {stdout}"
    );
    assert!(
        lines.contains(&expected_b.as_str()),
        "hash_b not found in output: {stdout}"
    );

    // Lines must be sorted lexicographically.
    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(
        lines, sorted,
        "output lines must be sorted lexicographically"
    );
}

// ---------------------------------------------------------------------------
// 5. protium catalog verify <DIR> — clean catalog
// ---------------------------------------------------------------------------

#[test]
fn catalog_verify_clean_succeeds() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");

    // Register two schemas.
    let catalog = Catalog::open(&cat_dir).unwrap();
    catalog
        .add_schema(&Schema::new(vec![ColumnSpec::primitive(
            "a",
            DataType::I64,
            vec![CoderSpec::new("zstd")],
        )]))
        .unwrap();
    catalog
        .add_schema(&Schema::new(vec![ColumnSpec::primitive(
            "b",
            DataType::I32,
            vec![CoderSpec::new("zstd")],
        )]))
        .unwrap();

    protium_cmd()
        .arg("catalog")
        .arg("verify")
        .arg(&cat_dir)
        .assert()
        .success()
        .stdout(
            predicate::str::contains("OK").and(predicate::str::contains("2 schema(s) registered")),
        );
}

// ---------------------------------------------------------------------------
// 6. protium catalog verify <DIR> — corrupted catalog
// ---------------------------------------------------------------------------

#[test]
fn catalog_verify_corrupted_fails() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");

    // Register a schema.
    let catalog = Catalog::open(&cat_dir).unwrap();
    let schema = Schema::new(vec![ColumnSpec::primitive(
        "x",
        DataType::I64,
        vec![CoderSpec::new("zstd")],
    )]);
    let hash = catalog.add_schema(&schema).unwrap();

    // Overwrite the catalog file with different bytes (keeps filename).
    let path = catalog.path_for(&hash);
    fs::write(&path, b"{\"columns\":[]}").unwrap();

    protium_cmd()
        .arg("catalog")
        .arg("verify")
        .arg(&cat_dir)
        .assert()
        .failure()
        .stderr(contains(hash.to_hex().as_str()));
}

#[test]
fn catalog_verify_names_all_files_that_no_reader_can_use() {
    let dir = TempDir::new().unwrap();
    let catalog = Catalog::open(dir.path().join("catalog")).unwrap();
    let good = catalog.add_schema(&schema_with("good")).unwrap();
    // Neither of them looks like a schema.
    for name in ["README.md", "schema.json"] {
        fs::write(dir.path().join("catalog").join(name), "").unwrap();
    }
    run(&dir, "catalog verify catalog")
        .success()
        .stdout(contains("OK: 1 schema(s)"));

    let json = |column: &str| canonicalize_json(&schema_with(column).to_json().unwrap()).unwrap();
    let hash = |column: &str| {
        schema_hash(&schema_with(column))
            .unwrap()
            .to_hex()
            .to_string()
    };
    let not_a_schema = blake3::hash(b"{}").to_hex().to_string();
    let capital_letters = hash("a").to_uppercase();
    let bad = [
        (not_a_schema, b"{}".to_vec()),
        (capital_letters.clone(), json("a")),
        (hash("b"), json("c")),
        (hash("d"), b"not JSON".to_vec()),
    ];
    for (name, content) in &bad {
        fs::write(dir.path().join(format!("catalog/{name}.json")), content).unwrap();
    }
    let not_a_file = hash("e");
    fs::create_dir(dir.path().join(format!("catalog/{not_a_file}.json"))).unwrap();

    let out = run(&dir, "catalog verify catalog").code(1).stdout("");
    let error = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    for name in bad.iter().map(|(name, _)| name).chain([&not_a_file]) {
        assert!(
            error.contains(&format!("{name}.json")),
            "{name} is missing in {error}"
        );
    }
    assert!(!error.contains(good.to_hex().as_str()), "{error}");

    // No reader finds it.
    let listed = run(&dir, "catalog list catalog").success();
    listed.stdout(contains(capital_letters.to_lowercase()).not());
}

// ---------------------------------------------------------------------------
// 7. convert --catalog with neither side .protium → warning on stderr
// ---------------------------------------------------------------------------

#[test]
fn convert_catalog_neither_side_protium_warns() {
    let dir = TempDir::new().unwrap();
    let cat_dir = dir.path().join("catalog");
    fs::create_dir_all(&cat_dir).unwrap();

    // Write a CSV file.
    let csv_in = write_csv_fixture(&dir);
    let csv_out = dir.path().join("out.csv");

    // protium convert csv → csv with --catalog and --to csv.
    // This will fail with "neither .protium" error (expected), but the warning
    // should appear on stderr before the error.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&csv_out)
        .arg("--to")
        .arg("csv")
        .arg("--catalog")
        .arg(&cat_dir)
        .assert()
        .failure()
        .stderr(predicate::str::contains("no effect"));
}

// ---------------------------------------------------------------------------
// 8. convert --catalog that fails
// ---------------------------------------------------------------------------

#[test]
fn a_failed_conversion_leaves_the_catalog_as_it_was() {
    let dir = TempDir::new().unwrap();
    write_csv_fixture(&dir);
    fs::write(dir.path().join("numbers.csv"), "a\n1\n2\n").unwrap();
    fs::write(dir.path().join("texts.csv"), "a\nx\ny\n").unwrap();
    run(&dir, "infer-schema numbers.csv --out s.json").success();
    let failing =
        "convert texts.csv -o x.protium --schema s.json --strict-schema --catalog catalog";

    run(&dir, failing).code(1);
    assert!(!dir.path().join("catalog").exists());

    run(&dir, "convert data.csv -o data.protium --catalog catalog").success();
    let before = files_in(&dir, "catalog");
    run(&dir, failing).code(1);
    assert_eq!(files_in(&dir, "catalog"), before);
}

/// Not only at the end, when a long conversion was for nothing.
#[test]
fn convert_checks_the_catalog_before_it_reads_the_input() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("file"), "").unwrap();
    run(&dir, "convert missing.csv -o x.protium --catalog file")
        .code(1)
        .stderr(contains("'file'").and(contains("missing.csv").not()));
}

/// If the schema that was given does not fit, the file gets another one.
#[test]
fn a_catalog_gets_only_the_schema_that_the_file_has() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("numbers.csv"), "a\n1\n2\n").unwrap();
    fs::write(dir.path().join("texts.csv"), "a\nx\ny\n").unwrap();
    run(&dir, "infer-schema numbers.csv --out s.json").success();
    run(
        &dir,
        "convert texts.csv -o x.protium --schema s.json --catalog catalog",
    )
    .success()
    .stderr(contains("warning"));
    assert_eq!(files_in(&dir, "catalog").len(), 1);
    run(&dir, "verify x.protium --catalog catalog").success();
}

/// Otherwise somebody could see a file that nobody can read.
#[test]
fn a_file_appears_only_if_its_schema_is_in_the_catalog() {
    let dir = TempDir::new().unwrap();
    write_csv_fixture(&dir);
    for catalog in ["data.csv", "data.csv/catalog"] {
        run(
            &dir,
            &format!("convert data.csv -o x.protium --catalog {catalog}"),
        )
        .code(1)
        .stderr(contains(format!("'{catalog}'")));
        assert_eq!(files_in(&dir, "."), ["data.csv"], "{catalog}");
    }
}
