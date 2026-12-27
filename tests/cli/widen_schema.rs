//! `convert --schema` with data that does not fit the schema.

use std::path::Path;
use std::process::{Command, Output};

use protium::schema::encodings::default_encodings;
use protium::{
    CoderRegistry, ColumnSpec, DataType, DateUnit, FieldSpec, LogicalType, ProtiumReader, Schema,
    TimeUnit,
};
use tempfile::TempDir;

fn protium(dir: &TempDir, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_protium"));
    command.current_dir(dir.path()).args(args).output().unwrap()
}

/// Run a command that must succeed, and return what it prints.
fn ok(dir: &TempDir, args: &[&str]) -> String {
    let output = protium(dir, args);
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{args:?}: {message}");
    message
}

fn fails(dir: &TempDir, args: &[&str]) -> String {
    let output = protium(dir, args);
    assert!(!output.status.success(), "{args:?}");
    String::from_utf8(output.stderr).unwrap()
}

fn write(dir: &TempDir, name: &str, text: &str) {
    std::fs::write(dir.path().join(name), text).unwrap();
}

fn read(dir: &TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).unwrap()
}

fn schema(path: &Path) -> Schema {
    let file = std::fs::File::open(path).unwrap();
    let reader = ProtiumReader::new(file, &CoderRegistry::default()).unwrap();
    reader.schema().clone()
}

fn primitive(data_type: DataType) -> LogicalType {
    LogicalType::Primitive { data_type }
}

fn nullable(inner: LogicalType) -> LogicalType {
    LogicalType::Nullable {
        inner: Box::new(inner),
    }
}

/// Convert `data` with the schema of `sample`. Returns the type of the column `a`, the
/// data that comes back, and the warnings.
fn reuse(extension: &str, sample: &str, data: &str) -> (LogicalType, String, String) {
    let dir = TempDir::new().unwrap();
    let [sample_file, data_file, back] =
        ["sample", "data", "back"].map(|name| format!("{name}.{extension}"));
    write(&dir, &sample_file, sample);
    write(&dir, &data_file, data);
    ok(&dir, &["infer-schema", &sample_file, "--out", "s.json"]);
    let convert = [
        "convert",
        &data_file,
        "-o",
        "x.protium",
        "--schema",
        "s.json",
    ];
    let message = ok(&dir, &convert);
    ok(&dir, &["convert", "x.protium", "-o", &back]);
    let lt = schema(&dir.path().join("x.protium")).columns[0]
        .logical_type
        .clone();
    let strict = protium(&dir, &[&convert[..], &["--strict-schema"]].concat());
    let warned = message.contains("warning");
    assert_eq!(strict.status.success(), !warned, "{data:?}: {message}");
    (lt, read(&dir, &back), message)
}

/// A type in the schema, a value in JSON, and what comes back for it. `None` if the value
/// does not fit the type.
type Case<'a> = (LogicalType, &'a str, Option<&'a str>);

/// Convert a file that has one row, with a column for each of `cases`.
///
/// Values that do not fit must come back with the same text, with a warning, and must be an
/// error with `--strict-schema`. Returns the warnings.
fn check_values(extension: &str, cases: &[Case]) -> String {
    let dir = TempDir::new().unwrap();
    let csv = extension == "csv";
    let row = |values: Vec<&str>| {
        let names = (0..values.len()).map(|i| format!("c{i}"));
        if csv {
            let values = values.iter().map(|v| v.trim_matches('"'));
            let (names, values): (Vec<_>, Vec<_>) = names.zip(values).unzip();
            return format!("{}\n{}\n", names.join(","), values.join(","));
        }
        let fields = names.zip(values).map(|(name, v)| format!("\"{name}\":{v}"));
        format!("{{{}}}\n", fields.collect::<Vec<_>>().join(","))
    };
    let input = row(cases.iter().map(|(_, value, _)| *value).collect());
    let want = cases.iter().map(|(_, value, want)| want.unwrap_or(value));
    let want = row(want.collect());

    let file = format!("in.{extension}");
    if csv || extension == "json" {
        write(&dir, &file, &input);
    } else {
        write(&dir, "in.json", &input);
        ok(&dir, &["convert", "in.json", "-o", "in.protium"]);
        ok(&dir, &["convert", "in.protium", "-o", &file]);
    }
    let write_schema = |columns: std::ops::Range<usize>| {
        let columns = columns.map(|i| {
            let lt = &cases[i].0;
            ColumnSpec::new(format!("c{i}"), lt.clone(), default_encodings(lt))
        });
        let json = Schema::new(columns.collect()).to_json().unwrap();
        std::fs::write(dir.path().join("s.json"), json).unwrap();
    };

    write_schema(0..cases.len());
    let convert = ["convert", &file, "-o", "x.protium", "--schema", "s.json"];
    let warnings = ok(&dir, &convert);
    let back = if csv { "back.csv" } else { "back.json" };
    ok(&dir, &["convert", "x.protium", "-o", back]);
    let texts = |file: &str| file.replace('"', "");
    let got = read(&dir, back);
    assert_eq!(texts(&got), texts(&want), "{extension}: {warnings}");
    if extension == "json" {
        write(&dir, &file, &format!("[{input}]"));
        assert_eq!(ok(&dir, &convert), warnings, "array");
        ok(&dir, &["convert", "x.protium", "-o", back]);
        assert_eq!(read(&dir, back), got, "array");
        write(&dir, &file, &input);
    }

    for (i, (lt, value, want)) in cases.iter().enumerate() {
        let case = format!("{extension}: {value} as {lt:?}");
        let names = [format!("warning: 'c{i}'"), format!("warning: 'c{i}.")];
        let warned = names.iter().any(|name| warnings.contains(name));
        assert_eq!(warned, want.is_none(), "{case}: {warnings}");
        if want.is_none() {
            write_schema(i..i + 1);
            let error = fails(&dir, &[&convert[..], &["--strict-schema"]].concat());
            for part in [format!("'c{i}' does not fit"), format!("row 1 has {value}")] {
                assert!(texts(&error).contains(&texts(&part)), "{case}: {error}");
            }
        }
    }
    warnings
}

/// Like [`check_values`], for the values in a list in an object.
fn check_nested_values(extension: &str, cases: &[Case]) {
    let nested = |value: &str| format!("{{\"x\":[{value}]}}");
    let values: Vec<_> = cases
        .iter()
        .map(|(_, value, want)| (nested(value), want.map(nested)))
        .collect();
    let cases = cases.iter().zip(&values).map(|((lt, ..), (value, want))| {
        let list = LogicalType::List {
            inner: Box::new(lt.clone()),
        };
        let field = FieldSpec::new("x", list.clone(), default_encodings(&list));
        let lt = LogicalType::Struct {
            fields: vec![field],
        };
        (lt, value.as_str(), want.as_deref())
    });
    check_values(extension, &cases.collect::<Vec<_>>());
}

#[test]
fn csv_columns_get_a_type_that_all_values_fit() {
    let (int, float) = (primitive(DataType::I64), primitive(DataType::F64));
    let text = LogicalType::Utf8;
    for (sample, value, want, back) in [
        ("1", "2", int.clone(), "2"),
        ("1", "", nullable(int.clone()), ""),
        ("1", "1.5", float.clone(), "1.5"),
        ("1", "-", text.clone(), "-"),
        ("1.5", "2", float.clone(), "2"),
        ("1.5", "", nullable(float.clone()), ""),
        // A number type would change these.
        ("1", "007", text.clone(), "007"),
        ("1", "+5", text.clone(), "+5"),
        (
            "1",
            "9223372036854775808",
            text.clone(),
            "9223372036854775808",
        ),
        ("1.5", "-0", text.clone(), "-0"),
        ("1.5", "9007199254740993", text.clone(), "9007199254740993"),
        ("x", "2", text.clone(), "2"),
    ] {
        let data = format!("a,b\n{sample},1\n{sample},1\n{value},1\n");
        let (lt, got, message) = reuse("csv", &format!("a,b\n{sample},1\n"), &data);
        assert_eq!(lt, want, "{sample} {value}: {message}");
        let want = format!("a,b\n{sample},1\n{sample},1\n{back},1\n");
        assert_eq!(got, want, "{sample} {value}");
        if message.contains("warning") {
            assert!(message.contains("'a' is stored as"), "{message}");
            let reason = format!("row 3 has {value:?}");
            assert!(message.contains(&reason), "{message}");
            assert!(!message.contains("'b'"), "{message}");
        }
    }
}

#[test]
fn json_columns_get_a_type_that_all_values_fit() {
    for (sample, value) in [
        ("1", "null"),
        ("1", "1.5"),
        ("1", "true"),
        ("1", "18446744073709551615"),
        ("1.5", "9007199254740993"),
        ("true", "1"),
        ("1", "[1,2]"),
        ("[1]", "[1.5,null,2.5]"),
        ("[1]", "null"),
        (r#"{"x":1}"#, "null"),
        (r#"{"x":1}"#, r#"{"x":1.5}"#),
        (r#"{"x":1}"#, "3"),
        (r#"[{"x":1}]"#, r#"[{"x":"y"},{"x":"z"}]"#),
    ] {
        let sample = format!("{{\"a\":{sample},\"b\":1}}\n");
        let data = format!("{{\"a\":{value},\"b\":1}}\n");
        let (_, got, message) = reuse("json", &sample, &data);
        assert_eq!(got, data, "{message}");
        assert!(message.contains("warning: 'a"), "{message}");
    }

    let sample = "{\"a\":{\"x\":1,\"y\":1}}\n";
    let (_, _, message) = reuse("json", sample, "{\"a\":{\"x\":1.5,\"y\":1}}\n");
    let want = "'a.x' is stored as F64 instead of I64: row 1 has {\"x\":1.5,\"y\":1}";
    assert!(message.contains(want), "{message}");
}

/// Objects without fields do not tell which ones they can have.
#[test]
fn empty_objects_keep_the_fields_of_the_schema() {
    let field = |name: &str, lt: LogicalType| {
        let encodings = default_encodings(&lt);
        FieldSpec::new(name, lt, encodings)
    };
    let i64 = || primitive(DataType::I64);
    let (lt, got, message) = reuse("json", r#"{"a":{"x":1,"y":2}}"#, r#"{"a":{}}"#);
    let fields = vec![field("x", nullable(i64())), field("y", nullable(i64()))];
    assert_eq!(lt, LogicalType::Struct { fields }, "{message}");
    assert_eq!(got, "{\"a\":{\"x\":null,\"y\":null}}\n");

    // The other way round, new fields are kept.
    for data in [r#"{"x":"1","y":"2"}"#, r#"{"x":{"z":1.5}}"#] {
        let data = format!("{{\"a\":{data}}}\n{{\"a\":{{}}}}\n");
        let (_, got, message) = reuse("json", r#"{"a":{}}"#, &data);
        assert_eq!(got, data, "{message}");
    }
}

/// What a sample cannot show is taken from the schema, where it fits.
#[test]
fn other_fields_keep_their_types() {
    let dir = TempDir::new().unwrap();
    let field = |name: &str, lt: LogicalType| {
        let encodings = default_encodings(&lt);
        FieldSpec::new(name, lt, encodings)
    };
    let time = LogicalType::Datetime {
        unit: TimeUnit::Seconds,
        timezone: Some("UTC".into()),
    };
    let fields = vec![field("t", time), field("x", primitive(DataType::I64))];
    let lt = LogicalType::Struct { fields };
    let schema = Schema::new(vec![ColumnSpec::new("a", lt, vec![])]);
    write(
        &dir,
        "s.json",
        std::str::from_utf8(&schema.to_json().unwrap()).unwrap(),
    );
    write(
        &dir,
        "d.json",
        "{\"a\":{\"t\":\"2026-12-23T10:00:00Z\",\"x\":0.5}}\n",
    );
    let message = ok(
        &dir,
        &["convert", "d.json", "-o", "x.protium", "--schema", "s.json"],
    );
    assert!(
        message.contains("'a.x' is stored as F64 instead of I64"),
        "{message}"
    );
    assert!(!message.contains("a.t"), "{message}");

    // Objects that are all empty fit any map.
    let map = LogicalType::Map {
        key: Box::new(LogicalType::Utf8),
        value: Box::new(primitive(DataType::I64)),
    };
    let fields = vec![
        field("m", map.clone()),
        field("x", primitive(DataType::I64)),
    ];
    let lt = LogicalType::Struct { fields };
    let json = Schema::new(vec![ColumnSpec::new("a", lt, vec![])]).to_json();
    std::fs::write(dir.path().join("s.json"), json.unwrap()).unwrap();
    write(&dir, "d.json", "{\"a\":{\"m\":{},\"x\":0.5}}\n");
    let args = ["convert", "d.json", "-o", "x.protium", "--schema", "s.json"];
    let message = ok(&dir, &args);
    assert!(!message.contains("a.m"), "{message}");
    let stored = self::schema(&dir.path().join("x.protium"));
    let fields = vec![field("m", map), field("x", primitive(DataType::F64))];
    let want = LogicalType::Struct { fields };
    assert_eq!(stored.columns[0].logical_type, want);
    ok(&dir, &["convert", "x.protium", "-o", "back.json"]);
    assert_eq!(read(&dir, "back.json"), read(&dir, "d.json"));
}

#[test]
fn a_strict_schema_is_a_contract() {
    let dir = TempDir::new().unwrap();
    write(&dir, "sample.csv", "a,b\n1,x\n");
    ok(&dir, &["infer-schema", "sample.csv", "--out", "s.json"]);
    let rows: String = (1..=2500).map(|i| format!("{i},x\n")).collect();
    write(&dir, "good.csv", &format!("a,b\n{rows}"));
    write(&dir, "bad.csv", &format!("a,b\n{rows}-,x\n"));
    write(&dir, "more.csv", "a,b,c\n1,x,2\n");
    write(&dir, "less.csv", "b\nx\n");
    let convert = |input: &str, stripes: &'static str| {
        [
            "convert",
            input,
            "-o",
            "x.protium",
            "--schema",
            "s.json",
            "--stripe-rows",
            stripes,
        ]
        .map(str::to_owned)
    };
    let strict = |input: &str, stripes| {
        let args = convert(input, stripes);
        let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
        args.push("--strict-schema");
        protium(&dir, &args)
    };
    assert!(strict("good.csv", "1000").status.success());
    let before = std::fs::read(dir.path().join("x.protium")).unwrap();
    for (input, stripes, want) in [
        (
            "bad.csv",
            "0",
            "column 'a' does not fit its type I64: row 2501 has \"-\"",
        ),
        (
            "bad.csv",
            "1000",
            "column 'a' does not fit its type I64: row 2501 has \"-\"",
        ),
        ("more.csv", "0", "columns that the schema does not have: c"),
        (
            "less.csv",
            "0",
            "column 'a' does not fit its type I64: the input does not have it",
        ),
    ] {
        let output = strict(input, stripes);
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(
            !output.status.success() && message.contains(want),
            "{message}"
        );
        // The file from before is still there.
        assert_eq!(std::fs::read(dir.path().join("x.protium")).unwrap(), before);
    }

    // Without the flag, the same files are converted.
    for (input, stripes, want) in [
        (
            "bad.csv",
            "1000",
            "'a' is stored as Utf8 instead of I64: row 2501 has \"-\"",
        ),
        (
            "more.csv",
            "0",
            "left out, because the schema does not have them: c",
        ),
        (
            "less.csv",
            "0",
            "'a' is stored as Nullable<I64> instead of I64: the input does not have it",
        ),
    ] {
        let args = convert(input, stripes);
        let message = ok(&dir, &args.each_ref().map(String::as_str));
        assert!(message.contains(want), "{message}");
    }

    let message = fails(
        &dir,
        &["convert", "good.csv", "-o", "y.protium", "--strict-schema"],
    );
    assert!(message.contains("--schema"), "{message}");
}

/// Only one of them could be the column of the schema.
#[test]
fn csv_columns_with_the_same_name_are_an_error() {
    let dir = TempDir::new().unwrap();
    write(&dir, "d.csv", "a,b,a\n1,2,3\n");
    let convert = ["convert", "d.csv", "-o", "x.protium", "--schema", "s.json"];
    write(&dir, "ab.csv", "a,b\n1,2\n");
    ok(&dir, &["infer-schema", "ab.csv", "--out", "s.json"]);
    for strict in [&[][..], &["--strict-schema"]] {
        let message = fails(&dir, &[&convert[..], strict].concat());
        assert!(message.contains("'d.csv'"), "{message}");
        assert!(message.contains("column 'a' more than once"), "{message}");
    }

    write(&dir, "b.csv", "b\n2\n");
    ok(&dir, &["infer-schema", "b.csv", "--out", "s.json"]);
    let message = ok(&dir, &convert);
    assert!(message.contains("does not have them: a, a"), "{message}");
}

/// Numbers of different kinds in one JSON field, without a schema.
#[test]
fn json_numbers_do_not_change() {
    let dir = TempDir::new().unwrap();
    for (values, want) in [
        (["true", "1"], [r#"{"bool":true}"#, r#"{"int":1}"#]),
        (
            ["9007199254740993", "1.5"],
            [r#"{"int":9007199254740993}"#, r#"{"float":1.5}"#],
        ),
        (["1.5", "\"x\""], [r#"{"float":1.5}"#, r#"{"string":"x"}"#]),
        (["18446744073709551615", "1"], ["18446744073709551615", "1"]),
        (["2", "1.5"], ["2.0", "1.5"]),
        // Too large for 64 bits.
        (
            ["89860012345678901234", "89860012345678901235"],
            ["\"89860012345678901234\"", "\"89860012345678901235\""],
        ),
        (
            ["89860012345678901234", "89860012345678900000"],
            ["\"89860012345678901234\"", "\"89860012345678900000\""],
        ),
        (
            ["-89860012345678901234", "1"],
            [r#"{"string":"-89860012345678901234"}"#, r#"{"int":1}"#],
        ),
        (
            ["89860012345678901234", "1.5"],
            [r#"{"string":"89860012345678901234"}"#, r#"{"float":1.5}"#],
        ),
        (
            [r#"{"b":[-89860012345678901234],"c":"\" 89860012345678901234 \\"}"#; 2],
            [r#"{"b":["-89860012345678901234"],"c":"\" 89860012345678901234 \\"}"#; 2],
        ),
        // A float has all of the digits.
        (["100000000000000000000", "1e300"], ["1e+20", "1e+300"]),
    ] {
        let lines = |values: [&str; 2]| values.map(|v| format!("{{\"a\":{v}}}\n")).concat();
        write(&dir, "d.json", &lines(values));
        ok(&dir, &["convert", "d.json", "-o", "x.protium"]);
        ok(&dir, &["convert", "x.protium", "-o", "back.json"]);
        assert_eq!(read(&dir, "back.json"), lines(want));
    }
    // With all three kinds of numbers and text.
    write(&dir, "d.json", "{\"a\":1}\n{\"a\":1.5}\n{\"a\":\"x\"}\n");
    ok(&dir, &["optimize-schema", "d.json", "--out", "s.json"]);
    ok(
        &dir,
        &[
            "convert",
            "d.json",
            "-o",
            "x.protium",
            "--schema",
            "s.json",
            "--strict-schema",
        ],
    );
}

/// Only the columns that do not fit change. The others keep what was chosen for them.
#[test]
fn encodings_and_groups_stay() {
    let dir = TempDir::new().unwrap();
    let table = |last: &str| {
        let mut random: u64 = 1;
        let mut csv = String::from("operator,cell,power\n");
        for _ in 0..3000 {
            random = random * 48_271 % 0x7fff_ffff;
            let c = random % 40;
            csv += &format!("op{},{},{}\n", c % 4, c * 7919, random % 97);
        }
        csv + last
    };
    write(&dir, "sample.csv", &table(""));
    ok(&dir, &["optimize-schema", "sample.csv", "--out", "s.json"]);
    let chosen = Schema::from_json(read(&dir, "s.json").as_bytes()).unwrap();
    assert_eq!(chosen.column_groups, [["operator", "cell"]]);
    let convert = |last: &str| {
        write(&dir, "d.csv", &table(last));
        ok(
            &dir,
            &["convert", "d.csv", "-o", "x.protium", "--schema", "s.json"],
        );
        ok(&dir, &["convert", "x.protium", "-o", "back.csv"]);
        assert!(read(&dir, "back.csv") == read(&dir, "d.csv"));
        schema(&dir.path().join("x.protium"))
    };
    assert_eq!(convert(""), chosen);

    let wider = convert("op1,5,\n");
    assert_eq!(wider.columns[..2], chosen.columns[..2]);
    assert_eq!(wider.column_groups, chosen.column_groups);
    let (power, before) = (&wider.columns[2], &chosen.columns[2]);
    assert_eq!(power.logical_type, nullable(before.logical_type.clone()));
    assert_eq!(power.encodings[1..], before.encodings[..]);

    let wider = convert("op1,new cell,5\n");
    assert_eq!(wider.columns[1].logical_type, LogicalType::Utf8);
    assert_eq!(wider.columns[2], chosen.columns[2]);
    assert_eq!(wider.column_groups, chosen.column_groups);
}

/// Days that do not exist, for example, must not become other days.
#[test]
fn dates_and_times_must_exist() {
    let date = LogicalType::Date {
        unit: DateUnit::Days,
    };
    let date_ms = LogicalType::Date {
        unit: DateUnit::Millis,
    };
    let datetime = LogicalType::Datetime {
        unit: TimeUnit::Millis,
        timezone: Some("UTC".into()),
    };
    let local = LogicalType::Datetime {
        unit: TimeUnit::Seconds,
        timezone: None,
    };
    let time = LogicalType::Time {
        unit: TimeUnit::Seconds,
    };
    let duration = LogicalType::Duration {
        unit: TimeUnit::Seconds,
    };
    let cases = [
        (&date, "\"2024-02-29\"", Some("\"2024-02-29\"")),
        (&date, "\"2024-02-31\"", None),
        (&date, "\"2023-02-29\"", None),
        (&date_ms, "\"2024-04-30\"", Some("\"2024-04-30\"")),
        (&date_ms, "\"2024-04-31\"", None),
        // Text and JSON numbers are not days since 1970, and even less these.
        (&date, "20240501", None),
        (&date, "\"20240501\"", None),
        (&date, "19844", None),
        (&date_ms, "1714521600000", None),
        // The year 24.
        (&date, "\"24-05-01\"", None),
        (
            &datetime,
            "\"2024-02-29T12:00:00Z\"",
            Some("\"2024-02-29T12:00:00Z\""),
        ),
        (
            &datetime,
            "\"2024-02-29T12:00:00\"",
            Some("\"2024-02-29T12:00:00Z\""),
        ),
        (
            &local,
            "\"2024-02-29T12:00:00Z\"",
            Some("\"2024-02-29T12:00:00\""),
        ),
        (&datetime, "\"2024-02-30T12:00:00Z\"", None),
        // A leap second. There is no number for it.
        (&datetime, "\"2016-12-31T23:59:60Z\"", None),
        (&datetime, "1714521600000", Some("\"2024-05-01T00:00:00Z\"")),
        (&time, "\"23:59:59\"", Some("\"23:59:59\"")),
        (&time, "\"24:00:00\"", None),
        (&time, "\"25:00:00\"", None),
        (&time, "\"23:59:60\"", None),
        (&time, "3723", Some("\"01:02:03\"")),
        (&time, "86400", None),
        (&time, "-1", None),
        (&duration, "\"-25:00:00\"", Some("\"-25:00:00\"")),
        (&duration, "\"00:00:60\"", None),
        (&duration, "86400", Some("\"24:00:00\"")),
        (&duration, "\"-0\"", Some("\"00:00:00\"")),
    ];
    let cases = cases.map(|(lt, value, want)| (lt.clone(), value, want));
    check_values("csv", &cases);
    check_values("json", &cases);
    check_nested_values("json", &cases);
}

#[test]
fn decimals_have_at_most_the_digits_of_their_type() {
    let decimal = |precision, scale| LogicalType::Decimal128 { precision, scale };
    let wide = |precision, scale| LogicalType::Decimal256 { precision, scale };
    let cases = [
        (decimal(5, 2), "123.45", Some("123.45")),
        (decimal(5, 2), "-999.99", Some("-999.99")),
        (decimal(5, 2), "1000", None),
        (decimal(5, 2), "1000.25", None),
        (decimal(5, 2), "\"-1234567.25\"", None),
        (wide(5, 2), "999.99", Some("999.99")),
        (wide(5, 2), "1000", None),
        // More digits than a float has.
        (decimal(18, 2), "\"12345678901234567.89\"", None),
        // An identifier, as in columns of integers.
        (decimal(5, 2), "\"007\"", None),
        (decimal(5, 2), "\"+5\"", None),
        // Spaces are not a part of it, as in columns of dates.
        (decimal(5, 2), "\" 5\"", Some("5.00")),
        (decimal(5, 2), "\"1.50 \"", Some("1.50")),
        // The same number as 0.
        (decimal(5, 2), "-0", Some("0.00")),
    ];
    for extension in ["csv", "json", "parquet", "avro"] {
        let warnings = check_values(extension, &cases);
        let wider = "'c3' is stored as Decimal128(38,2) instead of Decimal128(5,2)";
        assert!(warnings.contains(wider), "{extension}: {warnings}");
    }
    check_nested_values("json", &cases);
}

/// The types of a file with a decimal, `from`, and a schema, `to`.
#[test]
fn decimals_of_typed_files_fit_or_stay() {
    let dir = TempDir::new().unwrap();
    let decimal = |precision, scale| LogicalType::Decimal128 { precision, scale };
    let wide = |precision, scale| LogicalType::Decimal256 { precision, scale };
    let float = primitive(DataType::F64);
    let write_schema = |lt: &LogicalType| {
        let column = ColumnSpec::new("a", lt.clone(), default_encodings(lt));
        let json = Schema::new(vec![column]).to_json().unwrap();
        std::fs::write(dir.path().join("s.json"), json).unwrap();
    };
    for (from, value, to, fits) in [
        (decimal(9, 2), "999.99", decimal(5, 2), true),
        (decimal(9, 2), "1000.00", decimal(5, 2), false),
        (decimal(9, 2), "1000.00", decimal(6, 2), true),
        (decimal(5, 2), "999.99", decimal(9, 2), true),
        (decimal(5, 2), "999.90", decimal(4, 1), true),
        (decimal(5, 2), "999.99", decimal(5, 1), false),
        (decimal(5, 2), "999.99", decimal(5, 3), false),
        (
            nullable(decimal(9, 2)),
            "1000.00",
            nullable(decimal(5, 2)),
            false,
        ),
        // Floats must have all digits of whole numbers.
        (decimal(38, 0), "9007199254740992", float.clone(), true),
        (decimal(38, 0), "9007199254740993", float.clone(), false),
        (wide(76, 0), "-9007199254740993", float.clone(), false),
        (decimal(38, 0), "100000000000000000000", float.clone(), true),
        (
            decimal(38, 0),
            "100000000000000000001",
            float.clone(),
            false,
        ),
        (decimal(38, 2), "9007199254740993.25", float.clone(), true),
    ] {
        let case = format!("{value} from {from:?} to {to:?}");
        write_schema(&from);
        write(&dir, "in.json", &format!("{{\"a\":\"{value}\"}}\n"));
        let schema_option = ["--schema", "s.json", "--strict-schema"];
        let args = ["convert", "in.json", "-o", "in.protium"];
        ok(&dir, &[&args[..], &schema_option].concat());
        write_schema(&to);
        for file in ["in.parquet", "in.avro"] {
            ok(&dir, &["convert", "in.protium", "-o", file]);
            let args = ["convert", file, "-o", "x.protium"];
            let strict = protium(&dir, &[&args[..], &schema_option].concat());
            let error = String::from_utf8(strict.stderr).unwrap();
            assert_eq!(strict.status.success(), fits, "{file} {case}: {error}");
            let reason = format!("row 1 has {value}");
            assert_eq!(error.contains(&reason), !fits, "{file} {case}: {error}");

            ok(&dir, &[&args[..], &schema_option[..2]].concat());
            let stored = schema(&dir.path().join("x.protium"));
            let want = if fits { &to } else { &from };
            assert_eq!(stored.columns[0].logical_type, *want, "{file} {case}");
        }
    }
}

/// They become neither infinite nor 0.
#[test]
fn numbers_must_be_in_the_range_of_their_type() {
    let cases = [
        (primitive(DataType::F64), "\"1e400\"", None),
        (primitive(DataType::F64), "\"-1e400\"", None),
        (primitive(DataType::F64), "\"1e-400\"", None),
        (primitive(DataType::F32), "\"1e400\"", None),
        (primitive(DataType::F32), "\"1e39\"", None),
        (primitive(DataType::F32), "\"1e-46\"", None),
    ];
    let underflow = [
        (primitive(DataType::F64), "1e-500", None),
        (primitive(DataType::F64), "-2.1E-500", None),
        (primitive(DataType::F64), "0e-500", Some("0.0")),
    ];
    check_values("json", &underflow);
    check_nested_values("json", &underflow);
    check_values("csv", &cases[..4]);
    check_values("json", &cases);
    check_nested_values("json", &cases);
    check_values("parquet", &cases);
    check_values(
        "csv",
        &[(primitive(DataType::F64), "\"-inf\"", Some("-inf"))],
    );
}

/// As exported files have them.
#[test]
fn floats_can_be_whole_numbers_beyond_64_bits() {
    let large = "100000000000000000000";
    let float = |value, want| (primitive(DataType::F64), value, want);
    let cases = [
        float("\"100000000000000000000\"", Some(large)),
        float("\"100000000000000000001\"", None),
        float("\"+100000000000000000000\"", None),
        float("\"9223372036854775807\"", None),
        (primitive(DataType::F32), "\"100000000000000000000\"", None),
    ];
    check_values("csv", &cases);
}

#[test]
fn json_integers_that_are_too_large_for_64_bits_keep_their_digits() {
    let decimal = LogicalType::Decimal128 {
        precision: 38,
        scale: 0,
    };
    let large = "89860012345678901234";
    let float = "100000000000000000000";
    let cases = [
        (LogicalType::Utf8, large, Some(large)),
        (LogicalType::Utf8, float, Some(float)),
        (LogicalType::Utf8, "1e300", Some("1e+300")),
        (decimal, large, Some(large)),
        (primitive(DataType::I64), large, None),
        (primitive(DataType::F64), large, None),
        // A float has all of its digits.
        (primitive(DataType::F64), float, Some("1e+20")),
    ];
    check_values("json", &cases);
    check_nested_values("json", &cases);
}

/// Decimals have more digits than floats, which JSON numbers are elsewhere.
#[test]
fn json_numbers_keep_their_digits_in_decimal_columns() {
    let decimal = |precision, scale| LogicalType::Decimal128 { precision, scale };
    let wide = LogicalType::Decimal256 {
        precision: 76,
        scale: 2,
    };
    let float = primitive(DataType::F64);
    let union = |name: &str, lt| LogicalType::Union {
        variants: vec![("int".into(), primitive(DataType::I64)), (name.into(), lt)],
    };
    let list = |inner| LogicalType::List {
        inner: Box::new(inner),
    };
    let object = |fields: &[(&str, &LogicalType)]| LogicalType::Struct {
        fields: fields
            .iter()
            .map(|(name, lt)| FieldSpec::new(*name, (*lt).clone(), default_encodings(lt)))
            .collect(),
    };
    let long = decimal(38, 20);
    let map = LogicalType::Map {
        key: Box::new(LogicalType::Utf8),
        value: Box::new(nullable(long.clone())),
    };
    let fields = object(&[
        ("d", &long),
        ("f", &float),
        ("l", &list(long.clone())),
        ("m", &map),
        ("n", &union("float", float.clone())),
        ("u", &union("o", object(&[("d", &long)]))),
    ]);

    let digits = "0.12345678901234567891";
    let rounded = "0.12345678901234568";
    let variant = format!("{{\"float\":{rounded}}}");
    let nested = |float: &str, n: &str, u: &str| {
        format!(
            "{{\"d\":{digits},\"f\":{float},\"l\":[{digits}],\"m\":{{\"k\":{digits}}},\
             \"n\":{n},\"u\":{u}}}"
        )
    };
    let u = format!("{{\"d\":{digits}}}");
    let value = nested(digits, digits, &u);
    let want = nested(rounded, &variant, &format!("{{\"o\":{u}}}"));
    let mut cases = vec![
        (long.clone(), digits, Some(digits)),
        (nullable(long), digits, Some(digits)),
        (float.clone(), digits, Some(rounded)),
        (union("float", float), digits, Some(&variant)),
        (fields, &value, Some(&want)),
    ];
    for (lt, value) in [
        (wide, "-12345678901234567.25"),
        (decimal(38, 15), "48.208174000000003"),
        // The nearest float ends with 1.25, and is printed with 1.2.
        (decimal(38, 1), "604356472508551.3"),
    ] {
        cases.push((lt, value, Some(value)));
    }
    let exponent = "1234567890.12345678901e11";
    cases.push((decimal(38, 0), exponent, Some("123456789012345678901")));
    check_nested_values("json", &cases);

    cases.push((decimal(5, 2), "12345678901234567.25", None));
    cases.push((decimal(5, 2), "1e-7", None));
    let warnings = check_values("json", &cases);
    let wider = "is stored as Decimal128(38,2) instead of Decimal128(5,2)";
    assert!(warnings.contains(wider), "{warnings}");
}

/// As in exported files.
#[test]
fn bytes_are_hexadecimal_digits_in_text_files() {
    let bytes = LogicalType::Binary;
    let cases = [
        (bytes.clone(), "\"00ff\"", Some("00ff")),
        (bytes.clone(), "\"00FF\"", Some("00ff")),
        (bytes.clone(), "\"abc\"", None),
        (bytes.clone(), "\"xyz!\"", None),
        (bytes.clone(), "\"+f\"", None),
        (bytes.clone(), "\"aéb\"", None),
    ];
    check_values("csv", &cases);
    check_values("json", &cases);
    check_nested_values("json", &cases);

    // The texts of files with types have the bytes themselves, and numbers have none.
    let cases = [
        (bytes.clone(), "\"00ff\"", Some("30306666")),
        (bytes.clone(), "12", None),
        (bytes, "true", None),
    ];
    check_values("parquet", &cases);
    check_values("avro", &cases);
}

/// Files that say which types they have can have dates as numbers of days, or of
/// milliseconds.
#[test]
fn whole_numbers_of_typed_files_can_be_dates() {
    let date = LogicalType::Date {
        unit: DateUnit::Days,
    };
    let date_ms = LogicalType::Date {
        unit: DateUnit::Millis,
    };
    let time = LogicalType::Time {
        unit: TimeUnit::Seconds,
    };
    let cases = [
        (&date, "19844", Some("\"2024-05-01\"")),
        (&date, "19844.0", Some("\"2024-05-01\"")),
        (&date, "-719528", Some("\"0000-01-01\"")),
        (&date, "-719529", None),
        (&date, "2932896", Some("\"9999-12-31\"")),
        (&date, "2932897", None),
        // Not a number of days.
        (&date, "20240501", None),
        (&date_ms, "1714521600000", Some("\"2024-05-01\"")),
        (&date_ms, "1714521600001", None),
        (&date_ms, "253402300800000", None),
        // Text is text, also in these files.
        (&date, "\"2024-05-01\"", Some("\"2024-05-01\"")),
        (&date, "\"2024-02-31\"", None),
        (&date, "\"19844\"", None),
        (&time, "86399", Some("\"23:59:59\"")),
        (&time, "86400", None),
        (&time, "-1", None),
        (&time, "-0.0", Some("\"00:00:00\"")),
    ];
    let cases = cases.map(|(lt, value, want)| (lt.clone(), value, want));
    for extension in ["parquet", "avro"] {
        check_values(extension, &cases);
        check_nested_values(extension, &cases);
    }
}

/// Parquet files have times as numbers of a unit, which must not end up as text.
#[test]
fn times_keep_their_meaning() {
    let dir = TempDir::new().unwrap();
    let time = |unit| LogicalType::Datetime {
        unit,
        timezone: Some("UTC".into()),
    };
    let date = LogicalType::Date {
        unit: DateUnit::Days,
    };
    let day = "\"2026-12-24\"";
    let instant = "\"2026-12-24T10:00:00.250Z\"";
    let (ms, us, s) = (TimeUnit::Millis, TimeUnit::Micros, TimeUnit::Seconds);
    for (from, value, to, fits) in [
        (date, day, LogicalType::Utf8, false),
        (time(ms), instant, LogicalType::Utf8, false),
        (
            time(ms),
            instant,
            LogicalType::Datetime {
                unit: ms,
                timezone: None,
            },
            false,
        ),
        (
            time(ms),
            instant,
            LogicalType::Datetime {
                unit: us,
                timezone: None,
            },
            false,
        ),
        (time(ms), instant, time(us), true),
        (time(us), instant, time(ms), true),
        (time(ms), instant, time(s), false),
    ] {
        for (name, lt) in [("from.json", &from), ("to.json", &to)] {
            let column = ColumnSpec::new("a", lt.clone(), default_encodings(lt));
            let json = Schema::new(vec![column]).to_json().unwrap();
            write(&dir, name, std::str::from_utf8(&json).unwrap());
        }
        write(&dir, "d.json", &format!("{{\"a\":{value}}}\n"));
        ok(
            &dir,
            &[
                "convert",
                "d.json",
                "-o",
                "d.protium",
                "--schema",
                "from.json",
            ],
        );
        ok(&dir, &["convert", "d.protium", "-o", "d.parquet"]);
        let message = ok(
            &dir,
            &[
                "convert",
                "d.parquet",
                "-o",
                "x.protium",
                "--schema",
                "to.json",
            ],
        );
        assert_eq!(
            message.contains("warning"),
            !fits,
            "{from:?} {to:?}: {message}"
        );
        let stored = schema(&dir.path().join("x.protium")).columns[0]
            .logical_type
            .clone();
        assert_eq!(stored, if fits { to } else { from });
        ok(&dir, &["convert", "x.protium", "-o", "back.json"]);
        let back = read(&dir, "back.json").replace("250000", "250");
        assert_eq!(back, read(&dir, "d.json"));
    }
}

#[test]
fn typed_floats_keep_their_value_when_widened_or_converted_to_integers() {
    use protium::{ColumnData, LogicalColumn};
    let dir = TempDir::new().unwrap();
    let spec = |ty| {
        let lt = primitive(ty);
        let schema = Schema::new(vec![ColumnSpec::new(
            "x",
            lt.clone(),
            default_encodings(&lt),
        )]);
        std::fs::write(dir.path().join("s.json"), schema.to_json().unwrap()).unwrap();
    };
    spec(DataType::F32);
    write(&dir, "d.csv", "x\n10000001024\n-1677721728\n");
    ok(
        &dir,
        &[
            "convert",
            "d.csv",
            "-o",
            "d.protium",
            "--schema",
            "s.json",
            "--strict-schema",
        ],
    );
    for file in ["d.parquet", "d.avro"] {
        ok(&dir, &["convert", "d.protium", "-o", file]);
        for (ty, expected) in [
            (
                DataType::F64,
                ColumnData::F64(vec![10000001024.0, -1677721728.0]),
            ),
            (
                DataType::I64,
                ColumnData::I64(vec![10000001024, -1677721728]),
            ),
        ] {
            spec(ty);
            ok(
                &dir,
                &[
                    "convert",
                    file,
                    "-o",
                    "x.protium",
                    "--schema",
                    "s.json",
                    "--strict-schema",
                ],
            );
            let data = std::fs::File::open(dir.path().join("x.protium")).unwrap();
            let mut reader = ProtiumReader::new(data, &CoderRegistry::default()).unwrap();
            assert_eq!(
                reader.read_column("x").unwrap(),
                LogicalColumn::Primitive(expected)
            );
        }
    }
}

#[test]
fn signed_integer_limits_convert_to_float_only_when_exact() {
    let dir = TempDir::new().unwrap();
    let schema_for = |name, data_type| {
        let lt = primitive(data_type);
        let spec = ColumnSpec::new("n", lt.clone(), default_encodings(&lt));
        std::fs::write(
            dir.path().join(name),
            Schema::new(vec![spec]).to_json().unwrap(),
        )
        .unwrap();
    };
    schema_for("int.json", DataType::I64);
    schema_for("float.json", DataType::F64);
    for (n, fits) in [(i64::MIN, true), (i64::MIN + 1, false), (i64::MAX, false)] {
        write(&dir, "in.json", &format!("{{\"n\":{n}}}\n"));
        ok(
            &dir,
            &[
                "convert",
                "in.json",
                "--schema",
                "int.json",
                "--strict-schema",
                "-o",
                "in.protium",
            ],
        );
        ok(&dir, &["convert", "in.protium", "-o", "in.parquet"]);
        let result = protium(
            &dir,
            &[
                "convert",
                "in.parquet",
                "--schema",
                "float.json",
                "--strict-schema",
                "-o",
                "out.protium",
            ],
        );
        let message = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.success(), fits, "{n}: {message}");
        if fits {
            let file = std::fs::File::open(dir.path().join("out.protium")).unwrap();
            let mut reader = ProtiumReader::new(file, &CoderRegistry::default()).unwrap();
            let values = reader.read_column("n").unwrap();
            assert_eq!(
                values,
                protium::LogicalColumn::Primitive(protium::ColumnData::F64(vec![n as f64]))
            );
        } else {
            assert!(message.contains(&n.to_string()), "{message}");
        }
    }
}

#[test]
fn the_shortest_float_text_can_name_a_different_integer() {
    // The nearest f64 is 2^63. Its shortest text ends in 6000.
    let cases = [(primitive(DataType::F64), "\"9223372036854776000\"", None)];
    for format in ["csv", "json"] {
        check_values(format, &cases);
    }
}
