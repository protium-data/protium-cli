//! Bidirectional `protium convert` integration tests.
//!
//! Covers:
//! 1. CSV → protium → CSV round-trip
//! 2. JSON (NDJSON) → protium → JSON round-trip
//! 3. Parquet → protium → Parquet round-trip (flat schema)
//! 4. protium → csv with explicit `--from protium --to csv` flags
//! 5. Error: both extensions `.protium` (protium → protium)
//! 6. Error: neither extension `.protium` (csv → csv)
//! 7. Error: `--to avsc` (Avro export not supported)
//! 8. `--from` / `--to` override extension (data.txt with `--from csv`)
//! 9. Parquet with OPTIONAL columns → protium (the loader must produce
//!    `LogicalColumn::Nullable`)

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Write a small CSV fixture (3 columns: id, value, label).
fn write_csv_fixture(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("data.csv");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(f, "id,value,label").unwrap();
    writeln!(f, "1,1.5,alpha").unwrap();
    writeln!(f, "2,2.5,beta").unwrap();
    writeln!(f, "3,3.5,gamma").unwrap();
    path
}

/// Write a small NDJSON fixture (2 columns: id, score).
fn write_ndjson_fixture(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("data.json");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(f, r#"{{"id":1,"score":10}}"#).unwrap();
    writeln!(f, r#"{{"id":2,"score":20}}"#).unwrap();
    writeln!(f, r#"{{"id":3,"score":30}}"#).unwrap();
    path
}

/// Write a small Parquet fixture using the parquet crate directly.
fn write_parquet_fixture(dir: &TempDir) -> PathBuf {
    use parquet::basic::{ConvertedType, Repetition, Type as PqPhysical};
    use parquet::data_type::{ByteArray, ByteArrayType, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::types::Type as PqType;
    use std::sync::Arc;

    let path = dir.path().join("data.parquet");
    let file = fs::File::create(&path).unwrap();

    let id_field = PqType::primitive_type_builder("id", PqPhysical::INT64)
        .with_repetition(Repetition::REQUIRED)
        .with_converted_type(ConvertedType::INT_64)
        .build()
        .unwrap();
    let label_field = PqType::primitive_type_builder("label", PqPhysical::BYTE_ARRAY)
        .with_repetition(Repetition::REQUIRED)
        .with_converted_type(ConvertedType::UTF8)
        .build()
        .unwrap();
    let schema = Arc::new(
        PqType::group_type_builder("schema")
            .with_fields(vec![Arc::new(id_field), Arc::new(label_field)])
            .build()
            .unwrap(),
    );

    let props = Arc::new(WriterProperties::builder().build());
    let mut writer = SerializedFileWriter::new(file, schema, props).unwrap();
    let mut rg = writer.next_row_group().unwrap();

    // Write id column.
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<Int64Type>()
        .write_batch(&[1, 2, 3], None, None)
        .unwrap();
    col.close().unwrap();

    // Write label column.
    let labels: Vec<ByteArray> = vec![
        ByteArray::from("alice".as_bytes()),
        ByteArray::from("bob".as_bytes()),
        ByteArray::from("carol".as_bytes()),
    ];
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<ByteArrayType>()
        .write_batch(&labels, None, None)
        .unwrap();
    col.close().unwrap();

    rg.close().unwrap();
    writer.close().unwrap();
    path
}

// ---------------------------------------------------------------------------
// 1. CSV → protium → CSV round-trip
// ---------------------------------------------------------------------------

#[test]
fn csv_to_protium_to_csv_roundtrip() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");
    let csv_out = dir.path().join("out.csv");

    // Convert CSV → protium.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(protium_path.exists(), ".protium file not created");

    // Convert protium → CSV.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&csv_out)
        .assert()
        .success();
    assert!(csv_out.exists(), "output CSV not created");

    let out_content = fs::read_to_string(&csv_out).unwrap();
    // Header must be present.
    assert!(
        out_content.contains("id"),
        "output CSV missing 'id' column: {out_content}"
    );
    // Values must round-trip.
    assert!(
        out_content.contains("alpha"),
        "output CSV missing 'alpha': {out_content}"
    );
    assert!(
        out_content.contains("beta"),
        "output CSV missing 'beta': {out_content}"
    );
}

// ---------------------------------------------------------------------------
// 2. JSON → protium → JSON round-trip
// ---------------------------------------------------------------------------

#[test]
fn json_to_protium_to_json_roundtrip() {
    let dir = TempDir::new().unwrap();
    let json_in = write_ndjson_fixture(&dir);
    let protium_path = dir.path().join("data.protium");
    let json_out = dir.path().join("out.json");

    // Convert JSON → protium.
    protium_cmd()
        .arg("convert")
        .arg(&json_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    // Convert protium → JSON.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&json_out)
        .assert()
        .success();
    assert!(json_out.exists(), "output JSON not created");

    let out_content = fs::read_to_string(&json_out).unwrap();
    // Should be NDJSON with 3 rows.
    let rows: Vec<serde_json::Value> = out_content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 3, "expected 3 NDJSON rows: {out_content}");
    assert_eq!(rows[0]["id"], serde_json::json!(1));
    assert_eq!(rows[1]["id"], serde_json::json!(2));
}

// ---------------------------------------------------------------------------
// 3. Parquet → protium → Parquet round-trip
// ---------------------------------------------------------------------------

#[test]
fn parquet_to_protium_to_parquet_roundtrip() {
    let dir = TempDir::new().unwrap();
    let pq_in = write_parquet_fixture(&dir);
    let protium_path = dir.path().join("data.protium");
    let pq_out = dir.path().join("out.parquet");

    // Convert Parquet → protium.
    protium_cmd()
        .arg("convert")
        .arg(&pq_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    // Convert protium → Parquet.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&pq_out)
        .assert()
        .success();
    assert!(pq_out.exists(), "output Parquet not created");

    // Verify output Parquet is readable.
    use parquet::file::reader::{FileReader, SerializedFileReader};
    let pq_file = fs::File::open(&pq_out).unwrap();
    let reader = SerializedFileReader::new(pq_file).unwrap();
    assert_eq!(
        reader.metadata().file_metadata().num_rows(),
        3,
        "expected 3 rows in output Parquet"
    );
}

// ---------------------------------------------------------------------------
// 4. protium → csv with explicit --from protium --to csv flags
// ---------------------------------------------------------------------------

#[test]
fn protium_to_csv_explicit_flags() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");
    let csv_out = dir.path().join("out.csv");

    // First convert to .protium.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    // Export with explicit --from protium --to csv.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&csv_out)
        .arg("--from")
        .arg("protium")
        .arg("--to")
        .arg("csv")
        .assert()
        .success();

    let out = fs::read_to_string(&csv_out).unwrap();
    assert!(out.contains("label"), "output CSV missing 'label': {out}");
}

/// As in `for f in *.protium; do protium convert $f -o /dev/stdout --to csv; done >> all.csv`.
#[test]
fn stdout_keeps_what_others_wrote() {
    let dir = TempDir::new().unwrap();
    let csv = write_csv_fixture(&dir);
    let source = dir.path().join("data.protium");
    let convert = |input: &Path, output: &Path| {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("protium"));
        command.arg("convert").arg(input).arg("-o").arg(output);
        command
    };
    assert!(convert(&csv, &source).status().unwrap().success());

    for format in ["csv", "json", "parquet", "avro"] {
        let one = dir.path().join("one").with_extension(format);
        assert!(convert(&source, &one).status().unwrap().success());
        let all = dir.path().join("all").with_extension(format);
        fs::write(&all, "before\n").unwrap();
        let appended = fs::File::options().append(true).open(&all).unwrap();
        for _ in 0..2 {
            let mut export = convert(&source, "/dev/stdout".as_ref());
            export.args(["--to", format]);
            export.stdout(appended.try_clone().unwrap());
            assert!(export.status().unwrap().success());
        }
        let (one, all) = (fs::read(&one).unwrap(), fs::read(&all).unwrap());
        assert!(all.starts_with(b"before\n"), "{format}");
        // Some bytes of Avro files are random, but the size is always the same.
        assert_eq!(all.len(), "before\n".len() + 2 * one.len(), "{format}");
    }
}

/// JSON has no NaN and no infinity, but CSV has them outside of lists, maps and unions.
#[test]
fn a_warning_names_the_columns_that_lose_nan() {
    use protium::schema::encodings::default_encodings;
    use protium::{ColumnData, ColumnSpec, LogicalColumn, LogicalType};

    let floats = |values: [f64; 2]| LogicalColumn::Primitive(ColumnData::F64(values.into()));
    let float = LogicalType::Primitive {
        data_type: protium::DataType::F64,
    };
    let list = LogicalType::List {
        inner: Box::new(float.clone()),
    };
    let lists = |values| LogicalColumn::List {
        offsets: vec![0, 2],
        values: Box::new(floats(values)),
    };
    let columns = [
        ("whole", float.clone(), floats([1.0, 2.0])),
        ("nan", float.clone(), floats([1.0, f64::NAN])),
        ("inf", float, floats([f64::NEG_INFINITY, 2.0])),
        ("list", list.clone(), lists([1.0, 2.0])),
        ("nans", list, lists([1.0, f64::NAN])),
    ];
    // Two rows, but one in the lists.
    let (flat, nested) = columns.split_at(3);
    let dir = TempDir::new().unwrap();
    for (columns, format, warning) in [
        (flat, "json", Some("nan, inf")),
        (flat, "csv", None),
        (flat, "parquet", None),
        (nested, "json", Some("nans")),
        (nested, "csv", Some("nans")),
        (nested, "avro", None),
    ] {
        let specs = columns.iter();
        let specs =
            specs.map(|(name, lt, _)| ColumnSpec::new(*name, lt.clone(), default_encodings(lt)));
        let path = dir.path().join("in.protium");
        let file = fs::File::create(&path).unwrap();
        let schema = protium::Schema::new(specs.collect());
        let registry = protium::CoderRegistry::default();
        let mut writer = protium::ProtiumWriter::new(file, schema, &registry).unwrap();
        for (name, _, column) in columns {
            writer.write_column(name, column.clone()).unwrap();
        }
        writer.finish().unwrap();

        let out = dir.path().join("out").with_extension(format);
        let mut convert = protium_cmd();
        let ran = convert.arg("convert").arg(&path).arg("-o").arg(&out);
        let warning = warning.map_or(String::new(), |names| {
            format!(
                "warning: null instead of NaN and infinity, which JSON does not have: {names}\n"
            )
        });
        let wrote = format!("{warning}wrote '{}'\n", out.display());
        ran.assert().success().stderr(wrote);
    }
}

/// A pipe cannot be read a second time to find other types.
#[test]
fn data_with_a_schema_go_from_a_pipe_to_stdout() {
    let dir = TempDir::new().unwrap();
    let csv = write_csv_fixture(&dir);
    let schema = dir.path().join("schema.json");
    let mut infer = protium_cmd();
    infer.arg("infer-schema").arg(&csv);
    infer.arg("--out").arg(&schema).assert().success();
    let convert = |input: &Path, output: &Path| {
        let mut command = protium_cmd();
        command.arg("convert").arg(input).arg("-o").arg(output);
        command.arg("--schema").arg(&schema);
        command.args(["--from", "csv", "--to", "protium"]);
        command
    };
    let file = dir.path().join("data.protium");
    convert(&csv, &file).assert().success();
    let mut pipe = convert("/dev/stdin".as_ref(), "/dev/stdout".as_ref());

    let piped = pipe.write_stdin(fs::read(&csv).unwrap()).assert().success();
    assert_eq!(piped.get_output().stdout, fs::read(&file).unwrap());
    pipe.write_stdin("id,value,label\n1.25,1,a\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("1.25"));
}

// ---------------------------------------------------------------------------
// 5. Error: both extensions .protium
// ---------------------------------------------------------------------------

#[test]
fn error_both_protium_extensions() {
    let dir = TempDir::new().unwrap();
    // Create a dummy .protium file.
    let protium_in = dir.path().join("in.protium");
    fs::write(&protium_in, b"dummy").unwrap();
    let protium_out = dir.path().join("out.protium");

    protium_cmd()
        .arg("convert")
        .arg(&protium_in)
        .arg("-o")
        .arg(&protium_out)
        .assert()
        .failure()
        .stderr(predicate::str::contains("both").and(predicate::str::contains("nothing to do")));
}

// ---------------------------------------------------------------------------
// 6. Error: neither extension .protium
// ---------------------------------------------------------------------------

#[test]
fn error_neither_protium_extension() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let csv_out = dir.path().join("out.csv");

    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&csv_out)
        .assert()
        .failure()
        .stderr(predicate::str::contains("neither"));
}

// ---------------------------------------------------------------------------
// 7. Error: --to avsc (Avro export not supported)
// ---------------------------------------------------------------------------

#[test]
fn error_to_avsc_not_supported() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");

    // First create a .protium file.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    let avsc_out = dir.path().join("out.avsc");
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&avsc_out)
        .arg("--to")
        .arg("avsc")
        .assert()
        .failure()
        .stderr(predicate::str::contains("avsc").and(predicate::str::contains("avro")));
}

// ---------------------------------------------------------------------------
// 8. --from / --to override extension
// ---------------------------------------------------------------------------

#[test]
fn flag_overrides_extension() {
    let dir = TempDir::new().unwrap();
    // Write CSV content to a .txt file.
    let txt_path = dir.path().join("data.txt");
    let mut f = fs::File::create(&txt_path).unwrap();
    writeln!(f, "id,value").unwrap();
    writeln!(f, "42,99.9").unwrap();
    let protium_path = dir.path().join("data.protium");

    // Use --from csv to tell protium that data.txt is CSV.
    protium_cmd()
        .arg("convert")
        .arg(&txt_path)
        .arg("-o")
        .arg(&protium_path)
        .arg("--from")
        .arg("csv")
        .arg("--to")
        .arg("protium")
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from .txt input"
    );

    // Verify with verify subcommand.
    protium_cmd()
        .arg("verify")
        .arg(&protium_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// 9. Parquet with OPTIONAL columns
// ---------------------------------------------------------------------------
//
// The production loader (`src/cli/loader.rs::strings_to_logical_column`) must
// produce recursive-shaped `LogicalColumn::Nullable { present, value: Box::new(...) }`
// when the inferred schema is the recursive `Nullable { inner }`. A mismatched
// column shape is rejected by the writer with "logical column shape does not
// match schema". Real-world
// Parquet inputs (e.g. ClickBench's hits_1.parquet) use OPTIONAL columns
// extensively, so this path needs explicit coverage.

#[test]
fn parquet_optional_columns_to_protium() {
    use parquet::basic::{ConvertedType, Repetition, Type as PqPhysical};
    use parquet::data_type::{ByteArray, ByteArrayType, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::types::Type as PqType;
    use std::sync::Arc;

    let dir = TempDir::new().unwrap();
    let parquet_path = dir.path().join("nullable.parquet");

    // Schema: id INT64 OPTIONAL, label UTF8 OPTIONAL.
    let id_field = PqType::primitive_type_builder("id", PqPhysical::INT64)
        .with_repetition(Repetition::OPTIONAL)
        .with_converted_type(ConvertedType::INT_64)
        .build()
        .unwrap();
    let label_field = PqType::primitive_type_builder("label", PqPhysical::BYTE_ARRAY)
        .with_repetition(Repetition::OPTIONAL)
        .with_converted_type(ConvertedType::UTF8)
        .build()
        .unwrap();
    let schema = Arc::new(
        PqType::group_type_builder("schema")
            .with_fields(vec![Arc::new(id_field), Arc::new(label_field)])
            .build()
            .unwrap(),
    );

    let file = fs::File::create(&parquet_path).unwrap();
    let props = Arc::new(WriterProperties::builder().build());
    let mut writer = SerializedFileWriter::new(file, schema, props).unwrap();
    let mut rg = writer.next_row_group().unwrap();

    // id: rows [10, NULL, 30]  →  values [10, 30], def_levels [1, 0, 1]
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<Int64Type>()
        .write_batch(&[10, 30], Some(&[1, 0, 1]), None)
        .unwrap();
    col.close().unwrap();

    // label: rows ["alpha", "beta", NULL]
    let labels: Vec<ByteArray> = vec![
        ByteArray::from("alpha".as_bytes()),
        ByteArray::from("beta".as_bytes()),
    ];
    let mut col = rg.next_column().unwrap().unwrap();
    col.typed::<ByteArrayType>()
        .write_batch(&labels, Some(&[1, 1, 0]), None)
        .unwrap();
    col.close().unwrap();

    rg.close().unwrap();
    writer.close().unwrap();

    // Convert parquet → protium.
    let protium_path = dir.path().join("nullable.protium");
    protium_cmd()
        .arg("convert")
        .arg(&parquet_path)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from nullable parquet"
    );

    // Sanity: verify reads it back end-to-end (CRC + decode).
    protium_cmd()
        .arg("verify")
        .arg(&protium_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// 10. Semicolon-delimited CSV → protium (3 columns, not 1)
// ---------------------------------------------------------------------------

/// Write a small semicolon-separated CSV fixture (3 columns: id, price, name).
fn write_semicolon_csv(dir: &TempDir) -> std::path::PathBuf {
    let path = dir.path().join("euro.csv");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(f, "id;price;name").unwrap();
    writeln!(f, "1;9.99;Widget").unwrap();
    writeln!(f, "2;19.50;Gadget").unwrap();
    writeln!(f, "3;4.00;Donut").unwrap();
    path
}

#[test]
fn semicolon_csv_to_protium_three_columns() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_semicolon_csv(&dir);
    let protium_path = dir.path().join("euro.protium");

    // Without --delimiter, whole-row lands in a single column.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    // The .protium file exists; use stats --json to count columns.
    let no_delim_stats = protium_cmd()
        .arg("stats")
        .arg(&protium_path)
        .arg("--json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let no_delim_json: serde_json::Value =
        serde_json::from_slice(&no_delim_stats).expect("stats --json produced invalid JSON");
    let no_delim_cols = no_delim_json["columns"]
        .as_array()
        .expect("expected 'columns' array")
        .len();
    // Without the delimiter flag, every row is a single field: 1 column.
    assert_eq!(
        no_delim_cols, 1,
        "expected 1 column without --delimiter, got {no_delim_cols}"
    );

    // With --delimiter ';', 3 columns should be produced.
    let protium_path2 = dir.path().join("euro2.protium");
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path2)
        .arg("--delimiter")
        .arg(";")
        .assert()
        .success();

    protium_cmd()
        .arg("verify")
        .arg(&protium_path2)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));

    let stats_out = protium_cmd()
        .arg("stats")
        .arg(&protium_path2)
        .arg("--json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stats_json: serde_json::Value =
        serde_json::from_slice(&stats_out).expect("stats --json produced invalid JSON");
    let col_count = stats_json["columns"]
        .as_array()
        .expect("expected 'columns' array")
        .len();
    assert_eq!(
        col_count, 3,
        "expected 3 columns with --delimiter ';', got {col_count}"
    );
}

// ---------------------------------------------------------------------------
// 11. Round-trip: semicolon CSV → protium → semicolon CSV
// ---------------------------------------------------------------------------

#[test]
fn semicolon_csv_roundtrip() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_semicolon_csv(&dir);
    let protium_path = dir.path().join("euro.protium");
    let csv_out = dir.path().join("euro_out.csv");

    // Import with semicolon delimiter.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .arg("--delimiter")
        .arg(";")
        .assert()
        .success();

    // Export back to CSV with semicolon delimiter.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&csv_out)
        .arg("--delimiter")
        .arg(";")
        .assert()
        .success();

    let content = fs::read_to_string(&csv_out).unwrap();
    // Header and values must survive the round-trip.
    assert!(
        content.contains("id"),
        "round-trip CSV missing 'id' column: {content}"
    );
    assert!(
        content.contains("price"),
        "round-trip CSV missing 'price' column: {content}"
    );
    assert!(
        content.contains("name"),
        "round-trip CSV missing 'name' column: {content}"
    );
    assert!(
        content.contains("Widget"),
        "round-trip CSV missing 'Widget': {content}"
    );
    assert!(
        content.contains("Gadget"),
        "round-trip CSV missing 'Gadget': {content}"
    );
    // Semicolons should appear in the output (delimiter in use).
    assert!(
        content.contains(';'),
        "output CSV should use ';' as delimiter: {content}"
    );
}

// ---------------------------------------------------------------------------
// 12. The comma is the default delimiter
// ---------------------------------------------------------------------------

#[test]
fn comma_is_the_default_delimiter() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");

    // No --delimiter flag.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    protium_cmd()
        .arg("verify")
        .arg(&protium_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));

    let stats_out = protium_cmd()
        .arg("stats")
        .arg(&protium_path)
        .arg("--json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stats_json: serde_json::Value =
        serde_json::from_slice(&stats_out).expect("stats --json produced invalid JSON");
    let col_count = stats_json["columns"]
        .as_array()
        .expect("expected 'columns' array")
        .len();
    // The fixture has 3 columns: id, value, label.
    assert_eq!(
        col_count, 3,
        "expected 3 columns with default comma delimiter, got {col_count}"
    );
}

// ---------------------------------------------------------------------------
// 13. Bad delimiter: multi-char, empty, quote or line break → non-zero exit with clear error
// ---------------------------------------------------------------------------

#[test]
fn bad_delimiter_multichar_fails() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");

    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .arg("--delimiter")
        .arg(";;")
        .assert()
        .failure()
        .stderr(predicate::str::contains("single ASCII character"));
}

#[test]
fn bad_delimiter_empty_fails() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_csv_fixture(&dir);
    let protium_path = dir.path().join("data.protium");

    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .arg("--delimiter")
        .arg("")
        .assert()
        .failure()
        // clap will reject the empty string at the arg level (default_value applies only
        // when the flag is absent; when present with "" clap still parses it)
        .stderr(
            predicate::str::contains("single ASCII character")
                .or(predicate::str::contains("error")),
        );
}

/// These characters have a meaning of their own in CSV files.
#[test]
fn bad_delimiter_quote_or_line_break_fails() {
    let dir = TempDir::new().unwrap();
    let csv = write_csv_fixture(&dir);
    for delimiter in ["\"", "\n", "\r"] {
        protium_cmd()
            .arg("convert")
            .arg(&csv)
            .arg("-o")
            .arg(dir.path().join("data.protium"))
            .args(["--delimiter", delimiter])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "other than a quote or a line break",
            ));
    }
}

// ---------------------------------------------------------------------------
// 14. A null late in the file must not fail convert
// ---------------------------------------------------------------------------
//
// This test generates a CSV with 1050 rows where column `x` is numeric for
// the first 1000 rows and empty at row 1050, then verifies that `protium convert`
// succeeds.

fn write_late_null_csv(dir: &TempDir) -> std::path::PathBuf {
    use std::io::BufWriter;
    let path = dir.path().join("late_null.csv");
    let f = fs::File::create(&path).unwrap();
    let mut w = BufWriter::new(f);
    writeln!(w, "x,y").unwrap();
    // 1049 rows of valid integers.
    for i in 0..1049_u32 {
        writeln!(w, "{},{}", i, i * 2).unwrap();
    }
    // Row 1050: x is empty (null), y is a normal integer.
    writeln!(w, ",2098").unwrap();
    path
}

#[test]
fn late_null_convert_succeeds() {
    let dir = TempDir::new().unwrap();
    let csv_in = write_late_null_csv(&dir);
    let protium_path = dir.path().join("late_null.protium");

    // This must succeed: the inferred schema must have Nullable<I64> for column
    // `x` so the loader can handle the empty value at row 1050.
    protium_cmd()
        .arg("convert")
        .arg(&csv_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();

    assert!(protium_path.exists(), ".protium file not created");

    // Verify the .protium file is readable end-to-end.
    protium_cmd()
        .arg("verify")
        .arg(&protium_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// 15. CSV files that number types or a schema cannot take as they are
// ---------------------------------------------------------------------------

#[test]
fn csv_values_survive_as_written() {
    let dir = TempDir::new().unwrap();
    let csv_in = dir.path().join("in.csv");
    let mut rows: String = (0..1_500)
        .map(|i| format!("{i},89430100000012345678,{:03},{i}\n", i % 100))
        .collect();
    rows.push_str("1500,89430100000012345679,007,None\n");
    fs::write(&csv_in, format!(",iccid,mnc,cell\n{rows}")).unwrap();

    let (protium, csv_out) = (dir.path().join("a.protium"), dir.path().join("out.csv"));
    for (from, to) in [(&csv_in, &protium), (&protium, &csv_out)] {
        protium_cmd()
            .arg("convert")
            .arg(from)
            .arg("-o")
            .arg(to)
            .assert()
            .success();
    }
    let out = fs::read_to_string(&csv_out).unwrap().replace("\r\n", "\n");
    assert_eq!(out, format!("col_0,iccid,mnc,cell\n{rows}"));
}

#[test]
fn csv_errors_name_the_reason() {
    let dir = TempDir::new().unwrap();
    let csv_in = dir.path().join("in.csv");
    let run = |command: &str, options: &[&str]| {
        let mut run = protium_cmd();
        run.arg(command).arg(&csv_in).args(options);
        run.current_dir(&dir).assert()
    };
    fs::write(&csv_in, "a,b\n1,2\n").unwrap();
    run("optimize-schema", &["--out", "s.json"]).success();

    fs::write(&csv_in, "a,a,b,x,x\n1,2,3,4,5\n").unwrap();
    run("convert", &["-o", "a.protium"])
        .failure()
        .stderr(predicate::str::contains("duplicate column name"));
    let error = "the first line has the column 'a' more than once";
    for strict in [&[][..], &["--strict-schema"]] {
        run(
            "convert",
            &[&["-o", "a.protium", "--schema", "s.json"], strict].concat(),
        )
        .failure()
        .stderr(predicate::str::contains(error));
    }
    // Columns that the schema does not have can have any names.
    fs::write(&csv_in, "a,b,x,x\n1,2,3,4\n").unwrap();
    run("convert", &["-o", "a.protium", "--schema", "s.json"]).success();
}

/// Such as nulls in a file with one column, where a blank line would not be a row.
#[test]
fn csv_files_with_one_column_keep_all_rows() {
    let dir = TempDir::new().unwrap();
    let convert = |from: &str, to: &str| {
        let args = ["convert", from, "-o", to];
        let output = protium_cmd().current_dir(&dir).args(args).assert();
        output.success();
        fs::read(dir.path().join(to)).unwrap()
    };
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    for (json, csv) in [
        ("1 null 3 null", "a\n1\n\"\"\n3\n\"\"\n"),
        ("null null", "a\n\"\"\n\"\"\n"),
        (r#""x" "" "y" "#, "a\nx\n\"\"\ny\n"),
        (r#"{"b":"x"} {"b":null} null"#, "a.b\nx\n\"\"\n\"\"\n"),
    ] {
        let rows = json.split_whitespace().map(|v| format!("{{\"a\":{v}}}\n"));
        write("in.json", &rows.collect::<String>());
        convert("in.json", "1.protium");
        let exported = convert("1.protium", "1.csv");
        assert_eq!(String::from_utf8(exported).unwrap(), csv);
        convert("1.csv", "2.protium");
        let again = convert("2.protium", "2.csv");
        assert_eq!(String::from_utf8(again).unwrap(), csv);
    }

    // Blank lines have no values, so they do not make the column nullable.
    write("blank.csv", "a\n1\n\n3\n\n");
    write("rows.csv", "a\n1\n3\n");
    let same = convert("blank.csv", "1.protium") == convert("rows.csv", "2.protium");
    assert!(same, "blank lines change the file");
}

/// Such as the texts `Smith, John` without quotes. The values would be in the wrong columns.
#[test]
fn csv_rows_with_more_fields_than_the_header_are_an_error() {
    let dir = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let output = protium_cmd().current_dir(&dir).args(args).output().unwrap();
        let message = String::from_utf8(output.stderr).unwrap();
        (output.status.success(), message)
    };
    fs::write(dir.path().join("good.csv"), "a,b\n1,2,\n3,4,,\n5\n").unwrap();
    fs::write(dir.path().join("bad.csv"), "a,b\n1,2\n3,4,x\n5,6\n").unwrap();
    assert!(run(&["infer-schema", "good.csv", "--out", "s.json"]).0);

    let convert = ["convert", "bad.csv", "-o", "bad.protium"];
    for args in [
        &["infer-schema", "bad.csv"][..],
        &["optimize-schema", "bad.csv"],
        &["optimize-schema", "good.csv", "bad.csv"],
        &["compare", "bad.csv"],
        &convert,
        &[&convert[..], &["--optimize"]].concat(),
        &[&convert[..], &["--schema", "s.json"]].concat(),
        &[&convert[..], &["--schema", "s.json", "--strict-schema"]].concat(),
    ] {
        let (success, message) = run(args);
        assert!(!success, "{args:?}");
        for part in [
            "bad.csv",
            "row 2 has 3 fields, but the first line has 2",
            "quotes",
        ] {
            assert!(message.contains(part), "{args:?}: {message}");
        }
        assert!(!dir.path().join("bad.protium").exists(), "{args:?}");
    }

    // Some programs end every row with a delimiter.
    for schema in [&[][..], &["--schema", "s.json", "--strict-schema"]] {
        let args = ["convert", "good.csv", "-o", "good.protium"];
        let (success, message) = run(&[&args[..], schema].concat());
        assert!(success, "{message}");
        assert!(run(&["convert", "good.protium", "-o", "back.csv"]).0);
        let back = fs::read_to_string(dir.path().join("back.csv")).unwrap();
        assert_eq!(back, "a,b\n1,2\n3,4\n5,\n");
    }
}
