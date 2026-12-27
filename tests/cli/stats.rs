//! Integration tests for `protium stats`.
//!
//! Uses [`assert_cmd`] to invoke the binary and check stdout / stderr / exit
//! codes.  All tests write deterministic `.protium` files to temporary directories.

use std::collections::HashMap;
use std::fs::File;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use protium::schema::encodings::default_encodings;
use protium::{
    CoderRegistry, CoderSpec, ColumnData, ColumnSpec, DataType, DateUnit, FieldSpec, I256,
    LogicalColumn, LogicalType, ProtiumReader, ProtiumWriter, Schema, TimeUnit, f16, parse_uuid,
};
use serde_json::{Value, json};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Write a 3-column `.protium` file: id (I64), name (Utf8), score (F64).
fn write_3col_protium(dir: &TempDir) -> PathBuf {
    let schema = Schema {
        column_groups: vec![],
        null_values: vec![],
        version: 1,
        columns: vec![
            // I64 → leb128 (NonBlock, I64→I64) → zstd (Block, Bytes→Bytes):
            // leb128 accepts integer types and outputs Bytes, zstd accepts Bytes.
            ColumnSpec::primitive(
                "id",
                DataType::I64,
                vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
            ),
            ColumnSpec::utf8(
                "name",
                vec![
                    CoderSpec::new("delta"),
                    CoderSpec::new("leb128"),
                    CoderSpec::new("zstd"),
                ],
                vec![CoderSpec::new("zstd")],
            ),
            // F64 → gorilla (NonBlock, F64→Bytes) → zstd (Block, Bytes→Bytes).
            ColumnSpec::primitive(
                "score",
                DataType::F64,
                vec![CoderSpec::new("gorilla"), CoderSpec::new("zstd")],
            ),
        ],
    };
    let reg = CoderRegistry::default();
    let path = dir.path().join("three.protium");
    let file = File::create(&path).unwrap();
    let mut w = ProtiumWriter::new(file, schema, &reg).unwrap();
    w.write_column(
        "id",
        LogicalColumn::Primitive(ColumnData::I64(vec![1, 2, 3, 4, 5])),
    )
    .unwrap();
    w.write_column(
        "name",
        LogicalColumn::utf8(["a", "b", "c", "d", "e"]).unwrap(),
    )
    .unwrap();
    w.write_column(
        "score",
        LogicalColumn::Primitive(ColumnData::F64(vec![1.1, 2.2, 3.3, 4.4, 5.5])),
    )
    .unwrap();
    w.finish().unwrap();
    path
}

/// Write a single-column `.protium` file with known I64 values.
fn write_known_i64(dir: &TempDir, name: &str, values: Vec<i64>) -> PathBuf {
    let schema = Schema {
        column_groups: vec![],
        null_values: vec![],
        version: 1,
        columns: vec![ColumnSpec::primitive(
            "data",
            DataType::I64,
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
        )],
    };
    let reg = CoderRegistry::default();
    let path = dir.path().join(name);
    let file = File::create(&path).unwrap();
    let mut w = ProtiumWriter::new(file, schema, &reg).unwrap();
    w.write_column("data", LogicalColumn::Primitive(ColumnData::I64(values)))
        .unwrap();
    w.finish().unwrap();
    path
}

/// Write a single nullable-prim column file.
fn write_nullable_i64(dir: &TempDir, values: Vec<Option<i64>>) -> PathBuf {
    let schema = Schema {
        column_groups: vec![],
        null_values: vec![],
        version: 1,
        columns: vec![ColumnSpec::nullable(
            "val",
            LogicalType::Primitive {
                data_type: DataType::I64,
            },
            vec![
                // present bitmap: U8 → rle (NonBlock, U8→U8) → leb128 (NonBlock, U8→Bytes) → zstd.
                vec![
                    CoderSpec::new("rle"),
                    CoderSpec::new("leb128"),
                    CoderSpec::new("zstd"),
                ],
                // values: I64 → leb128 → zstd.
                vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
            ],
        )],
    };
    let reg = CoderRegistry::default();
    let path = dir.path().join("nullable.protium");
    let file = File::create(&path).unwrap();
    let mut w = ProtiumWriter::new(file, schema, &reg).unwrap();
    let present: Vec<bool> = values.iter().map(|v| v.is_some()).collect();
    let vals: Vec<i64> = values.iter().filter_map(|v| *v).collect();
    w.write_column(
        "val",
        LogicalColumn::Nullable {
            present,
            value: Box::new(LogicalColumn::Primitive(ColumnData::I64(vals))),
        },
    )
    .unwrap();
    w.finish().unwrap();
    path
}

/// Write a 2-stripe `.protium` file.
fn write_two_stripe_protium(dir: &TempDir) -> PathBuf {
    let schema = Schema {
        column_groups: vec![],
        null_values: vec![],
        version: 1,
        columns: vec![ColumnSpec::primitive(
            "x",
            DataType::I64,
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
        )],
    };
    let reg = CoderRegistry::default();
    let path = dir.path().join("stripes.protium");
    let file = File::create(&path).unwrap();
    let mut w = ProtiumWriter::new(file, schema, &reg).unwrap();

    // Stripe 1.
    w.write_column(
        "x",
        LogicalColumn::Primitive(ColumnData::I64(vec![1, 2, 3])),
    )
    .unwrap();
    w.finish_stripe().unwrap();

    // Stripe 2.
    w.write_column("x", LogicalColumn::Primitive(ColumnData::I64(vec![4, 5])))
        .unwrap();
    w.finish().unwrap();
    path
}

// ---------------------------------------------------------------------------
// Test 1 — basic markdown output
// ---------------------------------------------------------------------------

#[test]
fn stats_basic_markdown() {
    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);

    protium_cmd()
        .arg("stats")
        .arg(&protium)
        .assert()
        .success()
        .stdout(predicate::str::contains("id"))
        .stdout(predicate::str::contains("name"))
        .stdout(predicate::str::contains("score"))
        .stdout(predicate::str::contains("Bytes"))
        .stdout(predicate::str::contains("File:"))
        .stdout(predicate::str::contains("Format:"));
}

// ---------------------------------------------------------------------------
// Test 2 — JSON output
// ---------------------------------------------------------------------------

#[test]
fn stats_json_output() {
    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success(), "expected success, got: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout should be valid JSON");
    let cols = parsed["columns"]
        .as_array()
        .expect("columns should be an array");
    assert_eq!(cols.len(), 3, "expected 3 columns");
    // All column names should be present.
    let names: Vec<&str> = cols.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"id"));
    assert!(names.contains(&"name"));
    assert!(names.contains(&"score"));
}

// ---------------------------------------------------------------------------
// Test 3 — --no-values
// ---------------------------------------------------------------------------

#[test]
fn stats_no_values() {
    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--no-values")
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    for col in parsed["columns"].as_array().unwrap() {
        // With --no-values, min/max should be null.
        assert!(
            col["min"].is_null(),
            "expected null min for {}, got {}",
            col["name"],
            col["min"]
        );
        assert!(
            col["max"].is_null(),
            "expected null max for {}, got {}",
            col["name"],
            col["max"]
        );
    }
}

// ---------------------------------------------------------------------------
// Test 3b — --no-values in markdown shows "—" for min/max
// ---------------------------------------------------------------------------

#[test]
fn stats_no_values_markdown_dash() {
    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);

    protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--no-values")
        .assert()
        .success()
        // The em-dash character "—" should appear in the min/max columns.
        .stdout(predicate::str::contains('\u{2014}'));
}

// ---------------------------------------------------------------------------
// Test 4 — min/max correctness on known values
// ---------------------------------------------------------------------------

#[test]
fn stats_min_max_correctness() {
    let dir = TempDir::new().unwrap();
    let values = vec![3i64, 1, 4, 1, 5, 9, 2, 6];
    let protium = write_known_i64(&dir, "known.protium", values);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let col = &parsed["columns"][0];
    assert_eq!(col["min"], serde_json::json!(1), "min should be 1");
    assert_eq!(col["max"], serde_json::json!(9), "max should be 9");
}

// ---------------------------------------------------------------------------
// Test 5 — nullable column: nulls excluded from min/max
// ---------------------------------------------------------------------------

#[test]
fn stats_nullable_excludes_nulls() {
    let dir = TempDir::new().unwrap();
    // Values: [1, null, 3, null, 5] → min=1, max=5, rows_non_null=3
    let protium = write_nullable_i64(&dir, vec![Some(1), None, Some(3), None, Some(5)]);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let col = &parsed["columns"][0];
    assert_eq!(col["min"], serde_json::json!(1), "min should be 1");
    assert_eq!(col["max"], serde_json::json!(5), "max should be 5");
    assert_eq!(
        col["rows_non_null"],
        serde_json::json!(3),
        "rows_non_null should be 3"
    );
}

// ---------------------------------------------------------------------------
// Test 6 — all-null column: min/max are null
// ---------------------------------------------------------------------------

#[test]
fn stats_all_null_column() {
    let dir = TempDir::new().unwrap();
    let protium = write_nullable_i64(&dir, vec![None, None, None]);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let col = &parsed["columns"][0];
    assert!(col["min"].is_null(), "all-null: min should be null");
    assert!(col["max"].is_null(), "all-null: max should be null");
}

// ---------------------------------------------------------------------------
// Test 7 — multi-stripe: rows is the sum, bytes span both stripes
// ---------------------------------------------------------------------------

#[test]
fn stats_multi_stripe_rows_and_bytes() {
    let dir = TempDir::new().unwrap();
    let protium = write_two_stripe_protium(&dir);

    let output = protium_cmd()
        .arg("stats")
        .arg(&protium)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    // Total rows should be 3 + 2 = 5.
    assert_eq!(
        parsed["rows"],
        serde_json::json!(5),
        "total rows should be 5"
    );
    assert_eq!(
        parsed["stripes"],
        serde_json::json!(2),
        "stripe count should be 2"
    );

    // The column bytes should be > 0.
    let col_bytes = parsed["columns"][0]["bytes"].as_u64().unwrap();
    assert!(col_bytes > 0, "column bytes should be positive");
}

// ---------------------------------------------------------------------------
// Test 8 — --catalog: smoke test (catalog-mode file readable via catalog)
// ---------------------------------------------------------------------------

#[test]
fn stats_with_catalog() {
    use protium::catalog::Catalog;

    let dir = TempDir::new().unwrap();
    let catalog_dir = dir.path().join("catalog");
    std::fs::create_dir_all(&catalog_dir).unwrap();

    let schema = Schema {
        column_groups: vec![],
        null_values: vec![],
        version: 1,
        columns: vec![ColumnSpec::primitive(
            "x",
            DataType::I64,
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
        )],
    };
    let reg = CoderRegistry::default();

    let catalog = Catalog::open(&catalog_dir).unwrap();
    let protium_path = dir.path().join("catalog_mode.protium");
    let file = File::create(&protium_path).unwrap();
    let mut w = catalog.open_writer(file, schema, &reg).unwrap();
    w.write_column(
        "x",
        LogicalColumn::Primitive(ColumnData::I64(vec![10, 20, 30])),
    )
    .unwrap();
    w.finish().unwrap();

    protium_cmd()
        .arg("stats")
        .arg(&protium_path)
        .arg("--catalog")
        .arg(&catalog_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("x"));
}

// ---------------------------------------------------------------------------
// Test 9 — error: nonexistent file
// ---------------------------------------------------------------------------

#[test]
fn stats_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    protium_cmd()
        .arg("stats")
        .arg(dir.path().join("missing.protium"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

// ---------------------------------------------------------------------------
// Test: region_sizes are positive and sum to file size
// ---------------------------------------------------------------------------

#[test]
fn region_sizes_sum_to_file_size() {
    use protium::ProtiumReader;

    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);
    let file_meta = std::fs::metadata(&protium).unwrap();
    let file_size = file_meta.len();

    let reg = CoderRegistry::default();
    let f = File::open(&protium).unwrap();
    let reader = ProtiumReader::new(f, &reg).unwrap();
    let (h, b, f_size) = reader.region_sizes();
    assert_eq!(
        h + b + f_size,
        file_size,
        "region sizes should sum to file size"
    );
    assert!(h > 0, "header bytes should be positive");
    assert!(b > 0, "body bytes should be positive");
    assert!(f_size > 0, "footer bytes should be positive");
}

// ---------------------------------------------------------------------------
// Test: column_byte_sizes returns correct column count
// ---------------------------------------------------------------------------

#[test]
fn column_byte_sizes_count() {
    use protium::ProtiumReader;

    let dir = TempDir::new().unwrap();
    let protium = write_3col_protium(&dir);

    let reg = CoderRegistry::default();
    let f = File::open(&protium).unwrap();
    let mut reader = ProtiumReader::new(f, &reg).unwrap();
    let sizes = reader.column_byte_sizes().unwrap();
    assert_eq!(sizes.len(), 3, "should return 3 entries");
    assert_eq!(sizes[0].0, "id");
    assert_eq!(sizes[1].0, "name");
    assert_eq!(sizes[2].0, "score");
    for (name, bytes) in &sizes {
        assert!(
            *bytes > 0,
            "column '{name}' should have positive byte count"
        );
    }
}

// ---------------------------------------------------------------------------
// Values and null counts of all types
// ---------------------------------------------------------------------------

/// The name and type of a column, and its values in every stripe.
type Column = (&'static str, LogicalType, Vec<LogicalColumn>);

/// Write a file with the values of `columns`, which have the same number of stripes, and
/// one without statistics.
fn write_both(dir: &TempDir, columns: Vec<Column>) -> [PathBuf; 2] {
    let specs = columns
        .iter()
        .map(|(name, lt, _)| ColumnSpec::new(*name, lt.clone(), default_encodings(lt)));
    let schema = Schema::new(specs.collect());
    [true, false].map(|statistics| {
        let path = dir.path().join(format!("statistics_{statistics}.protium"));
        let file = File::create(&path).unwrap();
        let writer = ProtiumWriter::new(file, schema.clone(), &CoderRegistry::default());
        let mut writer = writer.unwrap();
        if !statistics {
            writer = writer.with_stats_disabled();
        }
        for stripe in 0..columns[0].2.len() {
            if stripe > 0 {
                writer.finish_stripe().unwrap();
            }
            for (name, _, values) in &columns {
                writer.write_column(name, values[stripe].clone()).unwrap();
            }
        }
        writer.finish().unwrap();
        path
    })
}

/// The columns that `stats --json` prints, by name.
fn json_columns(file: &Path, options: &[&str]) -> HashMap<String, Value> {
    let mut command = protium_cmd();
    let out = command.args(["stats", "--json"]).args(options).arg(file);
    let out = out.assert().success();
    let parsed: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let columns = parsed["columns"].as_array().unwrap().iter();
    columns
        .map(|c| (c["name"].as_str().unwrap().to_owned(), c.clone()))
        .collect()
}

/// The cells for the smallest and the largest value in the row of the table for `column`.
fn table_values(file: &Path, column: &str) -> [String; 2] {
    let out = protium_cmd().arg("stats").arg(file).assert().success();
    let out = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let mut rows = out.lines().map(|line| line.split('|').map(str::trim));
    let row = rows.find(|row| row.clone().nth(1) == Some(column)).unwrap();
    let cells: Vec<_> = row.collect();
    [cells[5].to_owned(), cells[6].to_owned()]
}

fn primitive(data_type: DataType) -> LogicalType {
    LogicalType::Primitive { data_type }
}

fn nullable(inner: LogicalType) -> LogicalType {
    LogicalType::Nullable {
        inner: Box::new(inner),
    }
}

fn i64s(values: impl Into<Vec<i64>>) -> LogicalColumn {
    LogicalColumn::Primitive(ColumnData::I64(values.into()))
}

/// A column of `rows` rows, where only those in `value` are not null.
fn with_nulls(rows: usize, value: LogicalColumn) -> LogicalColumn {
    LogicalColumn::Nullable {
        present: (0..rows).map(|row| row < value.row_count()).collect(),
        value: Box::new(value),
    }
}

/// Above 2^53, a float does not have every integer.
#[test]
fn stats_shows_large_integers_exactly() {
    let dir = TempDir::new().unwrap();
    let u64s = |values: [u64; 2]| LogicalColumn::Primitive(ColumnData::U64(values.into()));
    let nanos = [1_767_225_600_000_000_001, 1_767_225_600_123_456_789];
    let days = [-(1 << 53) - 1, (1 << 53) + 1];
    let columns: Vec<(Column, [Value; 2])> = vec![
        (
            (
                "u64",
                primitive(DataType::U64),
                vec![u64s([(1 << 53) + 1, u64::MAX])],
            ),
            [json!((1u64 << 53) + 1), json!(u64::MAX)],
        ),
        (
            (
                "i64",
                nullable(primitive(DataType::I64)),
                vec![
                    with_nulls(2, i64s([i64::MIN + 1])),
                    with_nulls(2, i64s([i64::MAX])),
                ],
            ),
            [json!(i64::MIN + 1), json!(i64::MAX)],
        ),
        (
            (
                "datetime",
                LogicalType::Datetime {
                    unit: TimeUnit::Nanos,
                    timezone: None,
                },
                vec![LogicalColumn::Datetime {
                    values: nanos.into(),
                }],
            ),
            nanos.map(Value::from),
        ),
        (
            (
                "date",
                LogicalType::Date {
                    unit: DateUnit::Millis,
                },
                vec![LogicalColumn::Date64 {
                    values: days.into(),
                }],
            ),
            days.map(Value::from),
        ),
        (
            (
                "duration",
                LogicalType::Duration {
                    unit: TimeUnit::Nanos,
                },
                vec![LogicalColumn::Duration {
                    values: days.into(),
                }],
            ),
            days.map(Value::from),
        ),
    ];
    for ((name, lt, stripes), [min, max]) in columns {
        for file in write_both(&dir, vec![(name, lt, stripes)]) {
            let shown = &json_columns(&file, &[])[name];
            assert_eq!((&shown["min"], &shown["max"]), (&min, &max), "{file:?}");
            let expected = [min.to_string(), max.to_string()];
            assert_eq!(table_values(&file, name), expected, "{file:?}");
        }
    }
}

/// The largest `i64` is one less than 2^63.
#[test]
fn stats_shows_a_float_as_an_integer_only_if_it_fits() {
    let dir = TempDir::new().unwrap();
    let limit = 2f64.powi(63);
    let values = LogicalColumn::Primitive(ColumnData::F64(vec![-0.5, 3.0, limit]));
    let column = ("x", primitive(DataType::F64), vec![values]);
    for file in write_both(&dir, vec![column]) {
        assert_eq!(table_values(&file, "x"), ["-0.5", &limit.to_string()]);
        assert_eq!(json_columns(&file, &[])["x"]["max"], json!(limit));
    }
}

/// As a float with 64 bits, 0.1 with 32 bits is 0.10000000149011612.
#[test]
fn stats_shows_the_digits_of_short_floats() {
    let dir = TempDir::new().unwrap();
    let values = LogicalColumn::Primitive(ColumnData::F32(vec![0.1, 3.4e38, 1e-45]));
    let column = ("x", primitive(DataType::F32), vec![values]);
    for file in write_both(&dir, vec![column]) {
        assert_eq!(table_values(&file, "x")[1], 3.4e38_f64.to_string());
        assert_eq!(json_columns(&file, &[])["x"]["min"], json!(1e-45));
    }
    let values = LogicalColumn::Primitive(ColumnData::F16(vec![f16::from_f32(0.1)]));
    let column = ("x", primitive(DataType::F16), vec![values]);
    for file in write_both(&dir, vec![column]) {
        assert_eq!(json_columns(&file, &[])["x"]["min"], json!(0.099975586));
    }
}

/// The smallest value is in the last stripe, and the largest one in the first.
#[test]
fn stats_compares_the_values_of_all_stripes() {
    let dir = TempDir::new().unwrap();
    let id = |text: &str| parse_uuid(text).unwrap();
    let uuids = [
        "ffffffff-0000-4000-8000-000000000000",
        "00000000-0000-4000-8000-000000000001",
    ];
    let columns: Vec<(Column, [&str; 2])> = vec![
        (
            (
                "bool",
                LogicalType::Bool,
                vec![
                    LogicalColumn::Bool(vec![true]),
                    LogicalColumn::Bool(vec![false]),
                ],
            ),
            ["false", "true"],
        ),
        (
            (
                "f16",
                primitive(DataType::F16),
                [1.5, -2.5]
                    .map(|x| LogicalColumn::Primitive(ColumnData::F16(vec![f16::from_f32(x)])))
                    .into(),
            ),
            ["-2.5", "1.5"],
        ),
        (
            (
                "decimal",
                LogicalType::Decimal128 {
                    precision: 30,
                    scale: 2,
                },
                [1 << 70, -5]
                    .map(|x| LogicalColumn::Decimal128 { values: vec![x] })
                    .into(),
            ),
            ["-0.05", "11805916207174113034.24"],
        ),
        (
            (
                "wide",
                LogicalType::Decimal256 {
                    precision: 60,
                    scale: 1,
                },
                [100, 25]
                    .map(|x| LogicalColumn::Decimal256 {
                        values: vec![I256::from(x)],
                    })
                    .into(),
            ),
            ["2.5", "10.0"],
        ),
        (
            (
                "time",
                LogicalType::Time {
                    unit: TimeUnit::Seconds,
                },
                [86_399, 0]
                    .map(|x| LogicalColumn::Time { values: vec![x] })
                    .into(),
            ),
            ["0", "86399"],
        ),
        (
            (
                "uuid",
                LogicalType::Uuid,
                uuids.map(|text| LogicalColumn::Uuid(vec![id(text)])).into(),
            ),
            [uuids[1], uuids[0]],
        ),
        (
            (
                "text",
                LogicalType::Dictionary {
                    inner: Box::new(LogicalType::Utf8),
                },
                ["z", "a"]
                    .map(|text| LogicalColumn::dict_encode_utf8([text]).unwrap())
                    .into(),
            ),
            ["a", "z"],
        ),
        (
            (
                "bytes",
                LogicalType::Binary,
                [[255u8, 0], [0, 16]]
                    .map(|bytes| LogicalColumn::binary([bytes]).unwrap())
                    .into(),
            ),
            ["<hex:0010>", "<hex:ff00>"],
        ),
    ];
    for ((name, lt, stripes), expected) in columns {
        for file in write_both(&dir, vec![(name, lt, stripes)]) {
            assert_eq!(table_values(&file, name), expected, "{file:?}");
        }
    }
}

/// Wherever byte 64 of a text is, in the middle of a character or not.
#[test]
fn stats_shortens_texts_between_two_characters() {
    let dir = TempDir::new().unwrap();
    for (text, shown) in [
        ("a".repeat(64), "a".repeat(64)),
        ("a".repeat(65), "a".repeat(64) + "..."),
        ("в".repeat(33), "в".repeat(32) + "..."),
        (
            "x".to_owned() + &"в".repeat(32),
            "x".to_owned() + &"в".repeat(31) + "...",
        ),
        ("数据".repeat(60), "数据".repeat(10) + "数..."),
        ("😀".repeat(100), "😀".repeat(16) + "..."),
    ] {
        let values = LogicalColumn::utf8([&text]).unwrap();
        for file in write_both(&dir, vec![("text", LogicalType::Utf8, vec![values])]) {
            assert_eq!(table_values(&file, "text"), [shown.clone(), shown.clone()]);
        }
    }
}

/// A line break or a bar would break the table, and a terminal would obey other control
/// characters.
#[test]
fn stats_shows_control_characters_and_bars_as_escapes() {
    let dir = TempDir::new().unwrap();
    let texts = ["\tfirst\nline|\u{1b}[31m", "数据 é \\ \""];
    let values = LogicalColumn::utf8(texts).unwrap();
    for file in write_both(&dir, vec![("a|b\n", LogicalType::Utf8, vec![values])]) {
        let out = protium_cmd().arg("stats").arg(&file).assert().success();
        let out = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        let [header, dashes, row] = out.lines().skip(12).collect::<Vec<_>>()[..] else {
            panic!("{out}");
        };
        assert!(header.starts_with("| Column | Type |"), "{header}");
        assert!(dashes.starts_with("|--------|------|"), "{dashes}");
        assert!(row.starts_with(r"| a\|b\n | Utf8 |"), "{row}");
        let values = r#"| \tfirst\nline\|\u{1b}[31m | 数据 é \ " |"#;
        assert!(row.ends_with(values), "{row}");
        assert_eq!(header.chars().count(), row.chars().count());
        assert_eq!(json_columns(&file, &[])["a|b\n"]["min"], texts[0]);
    }
}

/// Groups come before the table, with the names of their columns.
#[test]
fn stats_shows_the_names_in_groups_like_those_in_the_table() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("group.protium");
    let names = ["cell\n\u{1b}[31m", "a|b"];
    let encodings = default_encodings(&LogicalType::Utf8);
    let columns = names.map(|name| ColumnSpec::new(name, LogicalType::Utf8, encodings.clone()));
    let group = names.map(str::to_owned).into();
    let schema = Schema::new(columns.into()).with_column_groups(vec![group]);
    let file = File::create(&path).unwrap();
    let mut writer = ProtiumWriter::new(file, schema, &CoderRegistry::default()).unwrap();
    for name in names {
        let texts = (0..1000).map(|row| format!("{name} {}", row * row % 37));
        let texts = LogicalColumn::utf8(texts).unwrap();
        writer.write_column(name, texts).unwrap();
    }
    writer.finish().unwrap();

    let group = r"Group:    cell\n\u{1b}[31m, a\|b (in 1 of 1 stripes)";
    let out = protium_cmd().arg("stats").arg(&path).assert().success();
    out.stdout(predicate::str::contains(group));
}

/// Columns whose values have several parts, some of them with nulls inside, and how many of
/// their 3 rows are not null.
fn nested_columns() -> Vec<(Column, u64)> {
    let field = |name: &str, lt: LogicalType| {
        let encodings = default_encodings(&lt);
        FieldSpec::new(name, lt, encodings)
    };
    let struct_type = LogicalType::Struct {
        fields: vec![
            field("uplink", primitive(DataType::I64)),
            field("downlink", nullable(primitive(DataType::I64))),
        ],
    };
    let of_rows = |rows: i64| LogicalColumn::Struct {
        fields: vec![
            ("uplink".into(), i64s((0..rows).collect::<Vec<_>>())),
            ("downlink".into(), with_nulls(rows as usize, i64s([90_000]))),
        ],
    };
    let list_type = LogicalType::List {
        inner: Box::new(nullable(primitive(DataType::I64))),
    };
    let map_type = LogicalType::Map {
        key: Box::new(LogicalType::Utf8),
        value: Box::new(primitive(DataType::I64)),
    };
    let union_type = LogicalType::Union {
        variants: vec![
            ("ipv4".into(), LogicalType::Binary),
            ("name".into(), LogicalType::Utf8),
        ],
    };
    vec![
        (("struct", struct_type.clone(), vec![of_rows(3)]), 3),
        (
            (
                "dictionary_of_structs",
                LogicalType::Dictionary {
                    inner: Box::new(struct_type.clone()),
                },
                vec![LogicalColumn::Dictionary {
                    dictionary: Box::new(of_rows(2)),
                    indices: vec![1, 0, 1],
                }],
            ),
            3,
        ),
        (
            (
                "nullable_struct",
                nullable(struct_type),
                vec![with_nulls(3, of_rows(2))],
            ),
            2,
        ),
        (
            (
                "list",
                list_type,
                vec![LogicalColumn::List {
                    offsets: vec![0, 4, 4, 9],
                    values: Box::new(with_nulls(9, i64s([7]))),
                }],
            ),
            3,
        ),
        (
            (
                "map",
                map_type,
                vec![LogicalColumn::Map {
                    offsets: vec![0, 1, 1, 2],
                    keys: Box::new(LogicalColumn::utf8(["a", "b"]).unwrap()),
                    values: Box::new(i64s([1, 2])),
                }],
            ),
            3,
        ),
        (
            (
                "nullable_union",
                nullable(union_type),
                vec![with_nulls(
                    3,
                    LogicalColumn::Union {
                        tags: vec![0, 1],
                        variants: vec![
                            (
                                "ipv4".into(),
                                LogicalColumn::binary([[10u8, 0, 0, 1]]).unwrap(),
                            ),
                            (
                                "name".into(),
                                LogicalColumn::utf8(["host.example"]).unwrap(),
                            ),
                        ],
                    },
                )],
            ),
            2,
        ),
    ]
}

/// The values of their first part are not those of the column.
#[test]
fn stats_shows_no_smallest_and_largest_value_of_nested_columns() {
    let dir = TempDir::new().unwrap();
    let columns: Vec<Column> = nested_columns().into_iter().map(|(c, _)| c).collect();
    let names: Vec<_> = columns.iter().map(|(name, ..)| *name).collect();
    for file in write_both(&dir, columns) {
        let shown = json_columns(&file, &[]);
        for name in &names {
            let values = (&shown[*name]["min"], &shown[*name]["max"]);
            assert_eq!(values, (&Value::Null, &Value::Null), "{name} in {file:?}");
            assert_eq!(table_values(&file, name), ["—", "—"], "{name} in {file:?}");
        }
    }
}

/// With and without `--no-values`, in files with and without statistics.
#[test]
fn stats_counts_the_rows_that_are_not_null() {
    let dir = TempDir::new().unwrap();
    let texts = LogicalColumn::utf8(["a"]).unwrap();
    let mut columns = nested_columns();
    columns.extend([
        (("ints", primitive(DataType::I64), vec![i64s([1, 2, 3])]), 3),
        (
            (
                "nullable_ints",
                nullable(primitive(DataType::I64)),
                vec![with_nulls(3, i64s([1, 2]))],
            ),
            2,
        ),
        (
            (
                "only_nulls",
                nullable(primitive(DataType::I64)),
                vec![with_nulls(3, i64s([]))],
            ),
            0,
        ),
        (
            (
                "texts",
                nullable(LogicalType::Utf8),
                vec![with_nulls(3, texts)],
            ),
            1,
        ),
    ]);
    // The same rows in two stripes.
    let two_stripes = |((name, lt, mut stripes), rows): (Column, u64)| {
        stripes.extend_from_within(..);
        ((name, lt, stripes), 2 * rows)
    };
    let columns = columns.into_iter().map(two_stripes);
    let (columns, rows): (Vec<_>, Vec<_>) = columns.unzip();
    let names: Vec<_> = columns.iter().map(|(name, ..)| *name).collect();
    for file in write_both(&dir, columns) {
        for options in [&[][..], &["--no-values"]] {
            let shown = json_columns(&file, options);
            for (name, rows) in names.iter().zip(&rows) {
                let shown = &shown[*name];
                let what = format!("{name} in {file:?} with {options:?}");
                assert_eq!(shown["rows_non_null"], json!(rows), "{what}");
                assert_eq!(shown["rows_total"], json!(6), "{what}");
            }
        }
    }
}

/// The table does not show how many rows are not null, so nothing is read to count them.
#[test]
fn stats_without_values_reads_no_data() {
    let dir = TempDir::new().unwrap();
    let values = vec![with_nulls(9, i64s([1, 2, 3]))];
    let column = ("x", nullable(primitive(DataType::I64)), values);
    let [_, file] = write_both(&dir, vec![column]);
    let reader = ProtiumReader::new(File::open(&file).unwrap(), &CoderRegistry::default());
    let (header, body, _) = reader.unwrap().region_sizes();
    let mut bytes = std::fs::read(&file).unwrap();
    for byte in &mut bytes[header as usize..(header + body) as usize] {
        *byte ^= 1;
    }
    std::fs::write(&file, bytes).unwrap();
    for (options, warns) in [
        (&["--no-values"][..], false),
        (&[], true),
        (&["--no-values", "--json"], true),
    ] {
        let mut command = protium_cmd();
        let out = command.arg("stats").args(options).arg(&file).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{options:?}");
        assert_eq!(out.stderr.is_empty(), !warns, "{options:?}");
    }
}

/// Wherever the metadata is damaged. Damage in what `stats` does not need is no error.
#[test]
fn stats_names_the_damaged_file() {
    let dir = TempDir::new().unwrap();
    let column = ("id", primitive(DataType::I64), vec![i64s([1, 2])]);
    let [path, _] = write_both(&dir, vec![column]);
    let file = std::fs::read(&path).unwrap();
    let reader = ProtiumReader::new(Cursor::new(&file), &CoderRegistry::default()).unwrap();
    let (header, body, _) = reader.region_sizes();
    let name = path.to_str().unwrap();
    let mut errors = 0;
    for at in (header + body) as usize..file.len() {
        let mut changed = file.clone();
        changed[at] ^= 1;
        std::fs::write(&path, changed).unwrap();
        let out = protium_cmd().arg("stats").arg(&path).output().unwrap();
        if !out.status.success() {
            let error = String::from_utf8(out.stderr).unwrap();
            assert!(error.contains(name), "byte {at}: {error}");
            errors += 1;
        }
    }
    assert!(errors > 0);
}
