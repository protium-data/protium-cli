//! Integration tests for `protium sql` CLI subcommand.
//!
//! Uses `assert_cmd` to invoke the `protium` binary and verify stdout / stderr
//! / exit codes for SQL queries over synthetic `.protium` files.

#![cfg(feature = "cli")]

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::{NamedTempFile, TempDir};

use protium::{
    CoderRegistry, CoderSpec, ColumnData, ColumnSpec, DataType, LogicalColumn, LogicalType,
    ProtiumReader, ProtiumWriter, Schema,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Get a `Command` for the `protium` binary.
fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Write a simple `.protium` file with one I64 `id` column and N rows.
/// Returns a `NamedTempFile` whose path is valid for the test's lifetime.
fn write_id_file(rows: u64) -> NamedTempFile {
    let schema = Schema::new(vec![ColumnSpec::primitive(
        "id",
        DataType::I64,
        vec![
            CoderSpec::new("delta"),
            CoderSpec::new("leb128"),
            CoderSpec::new("zstd"),
        ],
    )]);

    let tmp = NamedTempFile::new().expect("tempfile");
    let registry = CoderRegistry::default();
    let mut writer =
        ProtiumWriter::new(tmp.as_file().try_clone().expect("clone"), schema, &registry)
            .expect("writer");

    let ids: Vec<i64> = (0..rows as i64).collect();
    writer
        .write_column("id", LogicalColumn::Primitive(ColumnData::I64(ids)))
        .expect("write id");
    writer.finish().expect("finish");
    tmp
}

/// Write a two-column `.protium` file with `id: I64` and `label: Utf8`.
fn write_labeled_file(rows: u64) -> NamedTempFile {
    let schema = Schema::new(vec![
        ColumnSpec::primitive(
            "id",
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

    let tmp = NamedTempFile::new().expect("tempfile");
    let registry = CoderRegistry::default();
    let mut writer =
        ProtiumWriter::new(tmp.as_file().try_clone().expect("clone"), schema, &registry)
            .expect("writer");

    let ids: Vec<i64> = (0..rows as i64).collect();
    let labels: Vec<String> = (0..rows).map(|i| format!("item_{i}")).collect();

    writer
        .write_column("id", LogicalColumn::Primitive(ColumnData::I64(ids)))
        .expect("write id");
    writer
        .write_column("label", LogicalColumn::utf8(labels).unwrap())
        .expect("write label");
    writer.finish().expect("finish");
    tmp
}

/// Write a nullable I32 `.protium` file with `score: Nullable<I32>`.
fn write_nullable_file(rows: u64) -> NamedTempFile {
    let schema = Schema::new(vec![ColumnSpec::nullable(
        "score",
        LogicalType::Primitive {
            data_type: DataType::I32,
        },
        vec![
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
            vec![
                CoderSpec::new("delta"),
                CoderSpec::new("leb128"),
                CoderSpec::new("zstd"),
            ],
        ],
    )]);

    let tmp = NamedTempFile::new().expect("tempfile");
    let registry = CoderRegistry::default();
    let mut writer =
        ProtiumWriter::new(tmp.as_file().try_clone().expect("clone"), schema, &registry)
            .expect("writer");

    // Alternate present/absent: row 0 non-null, row 1 null, etc.
    let present: Vec<bool> = (0..rows).map(|i| i % 2 == 0).collect();
    let non_null_count = present.iter().filter(|&&b| b).count();
    let values: Vec<i32> = (0..non_null_count as i32).map(|i| i * 10).collect();

    writer
        .write_column(
            "score",
            LogicalColumn::Nullable {
                present,
                value: Box::new(LogicalColumn::Primitive(ColumnData::I32(values))),
            },
        )
        .expect("write score");
    writer.finish().expect("finish");
    tmp
}

/// Copy a `NamedTempFile` to a named path inside `dir` (with the given filename).
/// This is needed so the file stem becomes the table name.
fn copy_to_named(src: &NamedTempFile, dir: &TempDir, filename: &str) -> PathBuf {
    let dest = dir.path().join(filename);
    fs::copy(src.path(), &dest).expect("copy");
    dest
}

// ---------------------------------------------------------------------------
// Test 1 — Basic SELECT count(*): stdout contains the row count
// ---------------------------------------------------------------------------

#[test]
fn sql_count_star_five_rows() {
    let tmp = write_id_file(5);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "data.protium");

    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM data")
        .arg(protium.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("5"));
}

// ---------------------------------------------------------------------------
// Test 2 — Default table naming: stem of filename (without .protium)
// ---------------------------------------------------------------------------

#[test]
fn sql_default_table_name_from_stem() {
    let tmp = write_id_file(3);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "events.protium");

    // Table name should be "events" by default.
    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM events")
        .arg(protium.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("3"));
}

// ---------------------------------------------------------------------------
// Test 3 — Explicit name= override
// ---------------------------------------------------------------------------

#[test]
fn sql_explicit_name_override() {
    let tmp = write_id_file(4);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "data.protium");

    // Override table name to "x".
    let name_arg = format!("x={}", protium.to_str().unwrap());

    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM x")
        .arg(&name_arg)
        .assert()
        .success()
        .stdout(predicate::str::contains("4"));
}

// ---------------------------------------------------------------------------
// Test 4 — Multi-file JOIN
// ---------------------------------------------------------------------------

#[test]
fn sql_multi_file_join() {
    // Write file a: id I64 (0..5)
    let tmp_a = write_id_file(5);
    // Write file b: id I64 + label Utf8
    let tmp_b = write_labeled_file(5);

    let dir = TempDir::new().unwrap();
    let protium_a = copy_to_named(&tmp_a, &dir, "a.protium");
    let protium_b = copy_to_named(&tmp_b, &dir, "b.protium");

    // JOIN on id — should return 5 matched rows.
    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM a JOIN b ON a.id = b.id")
        .arg(protium_a.to_str().unwrap())
        .arg(protium_b.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("5"));
}

// ---------------------------------------------------------------------------
// Test 5 — Error: nonexistent file
// ---------------------------------------------------------------------------

#[test]
fn sql_error_nonexistent_file() {
    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM missing")
        .arg("/nonexistent/absolutely/missing.protium")
        .assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

// ---------------------------------------------------------------------------
// Test 6 — Error: invalid SQL
// ---------------------------------------------------------------------------

#[test]
fn sql_error_invalid_sql() {
    let tmp = write_id_file(3);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "t.protium");

    protium_cmd()
        .arg("sql")
        .arg("THIS IS NOT VALID SQL !!!!")
        .arg(protium.to_str().unwrap())
        .assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

// ---------------------------------------------------------------------------
// Test 7 — Error: duplicate table names
// ---------------------------------------------------------------------------

#[test]
fn sql_error_duplicate_table_names() {
    let tmp = write_id_file(3);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "a.protium");
    let protium_str = protium.to_str().unwrap();

    // Pass the same file twice — both derive table name "a".
    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM a")
        .arg(protium_str)
        .arg(protium_str)
        .assert()
        .failure()
        .stderr(predicate::str::contains("duplicate table name 'a'"));
}

// ---------------------------------------------------------------------------
// Test 8 — SELECT * returns rows and columns
// ---------------------------------------------------------------------------

#[test]
fn sql_select_star() {
    let tmp = write_labeled_file(3);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "rows.protium");

    // Should succeed and print something containing column names or values.
    protium_cmd()
        .arg("sql")
        .arg("SELECT * FROM rows")
        .arg(protium.to_str().unwrap())
        .assert()
        .success()
        // Pretty-printed output has a header line with column names.
        .stdout(predicate::str::contains("id"))
        .stdout(predicate::str::contains("label"));
}

// ---------------------------------------------------------------------------
// Test 9 — WHERE filter works
// ---------------------------------------------------------------------------

#[test]
fn sql_where_filter() {
    let tmp = write_id_file(10);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "nums.protium");

    // id values 0..10 — rows where id > 7 → ids 8 and 9 → count = 2
    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM nums WHERE id > 7")
        .arg(protium.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("2"));
}

// ---------------------------------------------------------------------------
// Test 10 — Nullable column query
// ---------------------------------------------------------------------------

#[test]
fn sql_nullable_column() {
    // 6 rows: present pattern [true,false,true,false,true,false]
    // → 3 non-null, 3 null.
    let tmp = write_nullable_file(6);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "nullable.protium");

    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM nullable WHERE score IS NOT NULL")
        .arg(protium.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("3"));
}

// ---------------------------------------------------------------------------
// Test 11 — Smoke: hits_1.protium if available (skipped when file is absent)
// ---------------------------------------------------------------------------

#[test]
fn sql_smoke_hits_1() {
    // scripts/fetch-fixtures.sh puts it there.
    let protium_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hits_1.protium");
    if !protium_path.exists() {
        eprintln!("sql_smoke_hits_1: hits_1.protium not found — skipping");
        return;
    }

    use std::time::Instant;
    let t0 = Instant::now();

    protium_cmd()
        .arg("sql")
        .arg("SELECT count(*) FROM hits_1")
        .arg(protium_path.to_str().unwrap())
        .assert()
        .success()
        .stdout(predicate::str::contains("1000000"));

    eprintln!(
        "sql_smoke_hits_1: SELECT count(*) FROM hits_1 took {:.3}s",
        t0.elapsed().as_secs_f64()
    );
}

#[test]
fn sql_shows_the_columns_of_empty_results() {
    let tmp = write_id_file(10);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "nums.protium");
    for condition in ["id > 100", "id % 20 = 15"] {
        let query = format!("SELECT id AS number FROM nums WHERE {condition}");
        protium_cmd()
            .args(["sql", &query, protium.to_str().unwrap()])
            .assert()
            .success()
            .stdout(predicate::str::contains("| number |"));
    }
}

/// The same with one row and with many, which do not fit into the pipe.
#[test]
fn sql_ends_quietly_when_nobody_reads_its_output() {
    let tmp = write_id_file(20_000);
    let dir = TempDir::new().unwrap();
    let protium = copy_to_named(&tmp, &dir, "nums.protium");
    for query in ["SELECT count(*) FROM nums", "SELECT * FROM nums"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_protium"))
            .args(["sql", query, protium.to_str().unwrap()])
            .stdout(writer)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{query}");
        assert_eq!(out.status.code(), Some(0), "{query}");
    }
}

/// The number that `query` gives, with files in `dir` as tables.
fn number_from(dir: &TempDir, query: &str, files: &[&str]) -> String {
    let mut command = protium_cmd();
    let out = command.current_dir(dir).args(["sql", query]).args(files);
    let out = out.assert().success();
    let out = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let row = out.lines().nth(3).unwrap();
    row.trim_matches(['|', ' ']).to_owned()
}

/// What `query` prints as an error, with files in `dir` as tables.
fn error_from(dir: &TempDir, query: &str, files: &[&str]) -> String {
    let mut command = protium_cmd();
    let out = command.current_dir(dir).args(["sql", query]).args(files);
    let out = out.assert().code(1).stdout("");
    String::from_utf8(out.get_output().stderr.clone()).unwrap()
}

/// Also if SQL would need quotes for it, or take it for a table in a schema.
#[test]
fn sql_table_name_is_the_name_of_the_file() {
    let file = write_id_file(7);
    let dir = TempDir::new().unwrap();
    for name in ["Events", "cdr.sGWRecord", "a.b.c.d", "day-1", "x"] {
        copy_to_named(&file, &dir, &format!("{name}.protium"));
    }
    for (table, argument) in [
        ("Events", "Events.protium"),
        ("\"Events\"", "Events.protium"),
        ("\"cdr.sGWRecord\"", "cdr.sGWRecord.protium"),
        ("\"a.b.c.d\"", "a.b.c.d.protium"),
        ("\"day-1\"", "day-1.protium"),
        ("Cells", "Cells=x.protium"),
        ("\"4G.cells\"", "4G.cells=x.protium"),
        // As in a query.
        ("\"4G.cells\"", "\"4G.cells\"=x.protium"),
        ("\"4G \"\"cells\"\"\"", "\"4G \"\"cells\"\"\"=x.protium"),
    ] {
        let query = format!("SELECT count(*) FROM {table}");
        assert_eq!(number_from(&dir, &query, &[argument]), "7", "{argument}");
    }
}

#[test]
fn sql_tells_table_names_in_capital_letters_apart() {
    let dir = TempDir::new().unwrap();
    copy_to_named(&write_id_file(7), &dir, "seven.protium");
    copy_to_named(&write_id_file(9), &dir, "nine.protium");
    let files = ["Cells=seven.protium", "cells=nine.protium"];
    for (table, rows) in [("Cells", "7"), ("cells", "9")] {
        let query = format!("SELECT count(*) FROM {table}");
        assert_eq!(number_from(&dir, &query, &files), rows, "{table}");
    }
}

#[test]
fn sql_names_both_files_with_the_same_table_name() {
    let file = write_id_file(3);
    let dir = TempDir::new().unwrap();
    for day in ["monday", "tuesday"] {
        fs::create_dir(dir.path().join(day)).unwrap();
        copy_to_named(&file, &dir, &format!("{day}/cells.protium"));
    }
    let files = ["monday/cells.protium", "tuesday/cells.protium"];
    let error = error_from(&dir, "SELECT count(*) FROM cells", &files);
    for part in ["'cells'", files[0], files[1], "name=path"] {
        assert!(error.contains(part), "{part} is missing in {error}");
    }
}

/// As in the directories of a table that is split by date.
#[test]
fn sql_opens_paths_with_an_equals_sign() {
    let dir = TempDir::new().unwrap();
    let day = dir.path().join("date=2026-01-01");
    fs::create_dir(&day).unwrap();
    copy_to_named(&write_id_file(6), &dir, "date=2026-01-01/part.protium");
    let absolute = day.join("part.protium");
    for (table, argument) in [
        ("part", "date=2026-01-01/part.protium"),
        ("part", absolute.to_str().unwrap()),
        ("x", "x=date=2026-01-01/part.protium"),
    ] {
        let query = format!("SELECT count(*) FROM {table}");
        assert_eq!(number_from(&dir, &query, &[argument]), "6", "{argument}");
    }
    let error = error_from(&dir, "SELECT 1", &["date=2026-01-01/no.protium"]);
    // How the argument was taken, and why it does not work.
    for part in ["'2026-01-01/no.protium'", "'date'", "No such file"] {
        assert!(error.contains(part), "{part} is missing in {error}");
    }
}

/// The errors of DataFusion repeat the text of their causes.
#[test]
fn sql_prints_the_message_of_an_error_once() {
    let dir = TempDir::new().unwrap();
    copy_to_named(&write_labeled_file(3), &dir, "t.protium");
    fs::write(dir.path().join("text.csv"), "id,label\n1,a\n").unwrap();
    for (query, file, message) in [
        (
            "SELECT ID FROM t",
            "t.protium",
            "No field named \"ID\". Valid fields are",
        ),
        ("SELECT id FROM cells", "t.protium", "cells' not found"),
        (
            "SELECT abc(id) FROM t",
            "t.protium",
            "Invalid function 'abc'",
        ),
        (
            "SELEC id FROM t",
            "t.protium",
            "found: SELEC at Line: 1, Column: 1",
        ),
        (
            "SELECT CAST(label AS INT) FROM t",
            "t.protium",
            "Cannot cast string 'item_",
        ),
        ("SELECT 1/(id - id) FROM t", "t.protium", "Divide by zero"),
        ("SELECT 1", "missing.protium", "No such file or directory"),
        ("SELECT 1", "text.csv", "not a Protium file"),
    ] {
        let error = error_from(&dir, query, &[file]);
        assert_eq!(error.matches(message).count(), 1, "{message} in {error}");
        assert!(!error.contains("ProtiumTableProvider"), "{error}");
        assert!(!error.contains("ParserError"), "{error}");
    }
}

/// A query can read several files.
#[test]
fn sql_names_the_damaged_file() {
    let dir = TempDir::new().unwrap();
    let good = copy_to_named(&write_id_file(5), &dir, "good.protium");
    let mut file = fs::read(&good).unwrap();
    let reader = ProtiumReader::new(Cursor::new(&file), &CoderRegistry::default()).unwrap();
    let (body, ..) = reader.region_sizes();
    file[body as usize] ^= 1;
    fs::write(dir.path().join("bad.protium"), &file).unwrap();
    let query = "SELECT id FROM good UNION ALL SELECT id FROM bad";
    let error = error_from(&dir, query, &["good.protium", "bad.protium"]);
    assert!(error.contains("'bad.protium'"), "{error}");
    assert!(error.contains("CRC32C mismatch"), "{error}");
    assert!(!error.contains("good.protium"), "{error}");
}

/// `sql` has no option for a catalog, so the message says what to do instead.
#[test]
fn sql_explains_files_with_their_schema_in_a_catalog() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("t.csv"), "id,label\n1,a\n2,b\n").unwrap();
    let protium = |args: &str| {
        let mut command = protium_cmd();
        command.current_dir(&dir).args(args.split(' ')).assert()
    };
    protium("convert t.csv -o t.protium --catalog catalog").success();
    let error = error_from(&dir, "SELECT count(*) FROM t", &["t.protium"]);
    for part in [
        "'t.protium'",
        "has its schema in a catalog",
        "protium slice",
        "--catalog",
        "--columns",
    ] {
        assert!(error.contains(part), "{part} is missing in {error}");
    }
    assert!(!error.contains("resolver"), "{error}");

    protium("slice t.protium -o copy.protium --catalog catalog --columns id,label").success();
    let rows = number_from(&dir, "SELECT count(*) FROM copy", &["copy.protium"]);
    assert_eq!(rows, "2");
}
