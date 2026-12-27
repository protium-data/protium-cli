//! Export of bytes, and of decimals, dates and times, whose text depends on the unit or
//! scale in the schema, and import of the exported files.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use protium::schema::encodings::default_encodings;
use protium::{
    CoderRegistry, ColumnSpec, DateUnit, FieldSpec, I256, LogicalColumn, LogicalType,
    ProtiumReader, ProtiumWriter, Schema, TimeUnit,
};

const DAY: i64 = 1_714_521_600; // 2024-05-01

fn datetime(unit: TimeUnit, timezone: Option<&str>) -> LogicalType {
    LogicalType::Datetime {
        unit,
        timezone: timezone.map(str::to_owned),
    }
}

fn times(values: Vec<i64>) -> LogicalColumn {
    LogicalColumn::Datetime { values }
}

/// Name, type, three values, and their text. Only times with a time zone end with a `Z`: the
/// others are the time on a local clock.
fn flat_columns() -> Vec<(&'static str, LogicalType, LogicalColumn, [&'static str; 3])> {
    vec![
        (
            "s",
            datetime(TimeUnit::Seconds, None),
            times(vec![DAY, -1, 0]),
            [
                "2024-05-01T00:00:00",
                "1969-12-31T23:59:59",
                "1970-01-01T00:00:00",
            ],
        ),
        (
            "ms",
            datetime(TimeUnit::Millis, Some("UTC")),
            times(vec![DAY * 1_000 + 7, -1, 0]),
            [
                "2024-05-01T00:00:00.007Z",
                "1969-12-31T23:59:59.999Z",
                "1970-01-01T00:00:00Z",
            ],
        ),
        (
            "us",
            datetime(TimeUnit::Micros, None),
            times(vec![DAY * 1_000_000 + 7, -1, 0]),
            [
                "2024-05-01T00:00:00.000007",
                "1969-12-31T23:59:59.999999",
                "1970-01-01T00:00:00",
            ],
        ),
        (
            "ns",
            datetime(TimeUnit::Nanos, Some("UTC")),
            times(vec![DAY * 1_000_000_000 + 7, i64::MIN, i64::MAX]),
            [
                "2024-05-01T00:00:00.000000007Z",
                "1677-09-21T00:12:43.145224192Z",
                "2262-04-11T23:47:16.854775807Z",
            ],
        ),
        (
            "dec",
            LogicalType::Decimal128 {
                precision: 5,
                scale: 2,
            },
            LogicalColumn::Decimal128 {
                values: vec![1234, -5, 0],
            },
            ["12.34", "-0.05", "0.00"],
        ),
        (
            "wide",
            LogicalType::Decimal128 {
                precision: 38,
                scale: 10,
            },
            LogicalColumn::Decimal128 {
                values: vec![10i128.pow(38) - 1, 1 - 10i128.pow(38), 1],
            },
            [
                "9999999999999999999999999999.9999999999",
                "-9999999999999999999999999999.9999999999",
                "0.0000000001",
            ],
        ),
        (
            "day",
            LogicalType::Date {
                unit: DateUnit::Days,
            },
            LogicalColumn::Date32 {
                values: vec![19_844, -1, 0],
            },
            ["2024-05-01", "1969-12-31", "1970-01-01"],
        ),
        (
            "day64",
            LogicalType::Date {
                unit: DateUnit::Millis,
            },
            // The last millisecond before 1970 is on the day before.
            LogicalColumn::Date64 {
                values: vec![DAY * 1_000, -1, 0],
            },
            ["2024-05-01", "1969-12-31", "1970-01-01"],
        ),
        (
            "time_s",
            LogicalType::Time {
                unit: TimeUnit::Seconds,
            },
            LogicalColumn::Time {
                values: vec![0, 86_399, 3_723],
            },
            ["00:00:00", "23:59:59", "01:02:03"],
        ),
        (
            "time_us",
            LogicalType::Time {
                unit: TimeUnit::Micros,
            },
            LogicalColumn::Time {
                values: vec![1, 86_399_999_999, 60_000_000],
            },
            ["00:00:00.000001", "23:59:59.999999", "00:01:00"],
        ),
        (
            "ns_time",
            LogicalType::Time {
                unit: TimeUnit::Nanos,
            },
            LogicalColumn::Time {
                values: vec![1, 86_399_999_999_999, 0],
            },
            ["00:00:00.000000001", "23:59:59.999999999", "00:00:00"],
        ),
        (
            "dur",
            LogicalType::Duration {
                unit: TimeUnit::Millis,
            },
            LogicalColumn::Duration {
                values: vec![-1, i64::MIN, 360_000_000],
            },
            ["-00:00:00.001", "-2562047788015:12:55.808", "100:00:00"],
        ),
        (
            "dec256",
            LogicalType::Decimal256 {
                precision: 76,
                scale: 3,
            },
            LogicalColumn::Decimal256 {
                values: ["9", "-9"]
                    .map(|digit| digit.replace('9', &"9".repeat(76)).parse().unwrap())
                    .into_iter()
                    .chain([I256::from(-5)])
                    .collect(),
            },
            [
                "9999999999999999999999999999999999999999999999999999999999999999999999999.999",
                "-9999999999999999999999999999999999999999999999999999999999999999999999999.999",
                "-0.005",
            ],
        ),
        (
            "bytes",
            LogicalType::Binary,
            LogicalColumn::binary([&b"\x00\xff"[..], b"Az9", b"\n"]).unwrap(),
            ["00ff", "417a39", "0a"],
        ),
        (
            "uuid",
            LogicalType::Uuid,
            LogicalColumn::Uuid(vec![0, u128::MAX, 0x0198c3a4_5e6f_7abc_8def_0123456789ab]),
            [
                "00000000-0000-0000-0000-000000000000",
                "ffffffff-ffff-ffff-ffff-ffffffffffff",
                "0198c3a4-5e6f-7abc-8def-0123456789ab",
            ],
        ),
    ]
}

/// The name of a column and the text of its rows, empty for null.
type ColumnText = (String, [String; 4]);

/// Every flat column with a null row, and as a dictionary.
fn table() -> (Schema, HashMap<String, LogicalColumn>, Vec<ColumnText>) {
    let (mut specs, mut columns, mut texts) = (Vec::new(), HashMap::new(), Vec::new());
    let mut add = |name: String, lt: LogicalType, column, rows: [&str; 4]| {
        specs.push(ColumnSpec::new(
            name.clone(),
            lt.clone(),
            default_encodings(&lt),
        ));
        columns.insert(name.clone(), column);
        texts.push((name, rows.map(str::to_owned)));
    };
    for (name, lt, column, [a, b, c]) in flat_columns() {
        let dictionary = LogicalType::Dictionary {
            inner: Box::new(lt.clone()),
        };
        add(
            format!("{name}_dict"),
            dictionary,
            LogicalColumn::Dictionary {
                dictionary: Box::new(column.clone()),
                indices: vec![2, 0, 1, 0],
            },
            [c, a, b, a],
        );
        add(
            format!("{name}_null"),
            LogicalType::Nullable {
                inner: Box::new(lt),
            },
            LogicalColumn::Nullable {
                present: vec![true, false, true, true],
                value: Box::new(column),
            },
            [a, "", b, c],
        );
    }
    (Schema::new(specs), columns, texts)
}

fn write_protium(path: &Path, schema: &Schema, columns: &HashMap<String, LogicalColumn>) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = ProtiumWriter::new(file, schema.clone(), &CoderRegistry::default()).unwrap();
    for spec in &schema.columns {
        writer
            .write_column(&spec.name, columns[&spec.name].clone())
            .unwrap();
    }
    writer.finish().unwrap();
}

fn read_protium(path: &Path) -> (Schema, HashMap<String, LogicalColumn>) {
    let file = std::fs::File::open(path).unwrap();
    let mut reader = ProtiumReader::new(file, &CoderRegistry::default()).unwrap();
    (reader.schema().clone(), reader.read_all().unwrap())
}

fn convert(from: &Path, to: &Path, schema: Option<&Path>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_protium"));
    command.arg("convert").arg(from).arg("-o").arg(to);
    if let Some(schema) = schema {
        command.arg("--schema").arg(schema);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{} -> {}: {}",
        from.display(),
        to.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The rows of a column as text, whether or not it is a dictionary.
fn rows(schema: &Schema, columns: &HashMap<String, LogicalColumn>, name: &str) -> Vec<String> {
    let spec = schema.columns.iter().find(|c| c.name == name).unwrap();
    let mut out = Vec::new();
    protium::schema::csv::write_csv(&Schema::new(vec![spec.clone()]), columns, &mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .skip(1)
        .map(|line| line.trim_matches('"').to_owned())
        .collect()
}

#[test]
fn text_has_the_unit_and_scale_of_the_column() {
    let (schema, columns, texts) = table();
    let mut json = Vec::new();
    protium::schema::json::write_json(&schema, &columns, &mut json).unwrap();
    let json: Vec<serde_json::Value> = String::from_utf8(json)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (name, want) in &texts {
        assert_eq!(rows(&schema, &columns, name), want, "csv {name}");
        for (row, want) in json.iter().zip(want) {
            assert_eq!(row[name].as_str().unwrap_or(""), want, "json {name}");
        }
    }
}

#[test]
fn nested_values_have_the_unit_and_scale_of_their_field() {
    let us = datetime(TimeUnit::Micros, None);
    let lt = LogicalType::Nullable {
        inner: Box::new(LogicalType::Struct {
            fields: vec![
                FieldSpec::new("at", us.clone(), default_encodings(&us)),
                FieldSpec::new(
                    "all",
                    LogicalType::List {
                        inner: Box::new(us),
                    },
                    vec![],
                ),
            ],
        }),
    };
    let schema = Schema::new(vec![ColumnSpec::new("v", lt, vec![])]);
    let columns = HashMap::from([(
        "v".to_owned(),
        LogicalColumn::Nullable {
            present: vec![false, true],
            value: Box::new(LogicalColumn::Struct {
                fields: vec![
                    ("at".into(), times(vec![DAY * 1_000_000])),
                    (
                        "all".into(),
                        LogicalColumn::List {
                            offsets: vec![0, 2],
                            values: Box::new(times(vec![0, 1])),
                        },
                    ),
                ],
            }),
        },
    )]);

    let mut csv = Vec::new();
    protium::schema::csv::write_csv(&schema, &columns, &mut csv).unwrap();
    assert_eq!(
        String::from_utf8(csv).unwrap(),
        "v.at,v.all\n,\n2024-05-01T00:00:00,\
         \"[\"\"1970-01-01T00:00:00\"\",\"\"1970-01-01T00:00:00.000001\"\"]\"\n"
    );
    let mut json = Vec::new();
    protium::schema::json::write_json(&schema, &columns, &mut json).unwrap();
    // The order of the keys does not matter.
    let json: Vec<serde_json::Value> = String::from_utf8(json)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let value = serde_json::json!({
        "at": "2024-05-01T00:00:00",
        "all": ["1970-01-01T00:00:00", "1970-01-01T00:00:00.000001"],
    });
    assert_eq!(
        json,
        [
            serde_json::json!({ "v": null }),
            serde_json::json!({ "v": value })
        ]
    );
}

/// The exported text, imported with the same schema, gives the same values.
#[test]
fn csv_and_json_come_back_with_the_schema() {
    let dir = tempfile::tempdir().unwrap();
    let (mut schema, columns, mut texts) = table();
    // The loaders build dictionaries of strings and numbers only.
    schema.columns.retain(|c| c.name.ends_with("_null"));
    texts.retain(|(name, _)| name.ends_with("_null"));
    let protium = dir.path().join("in.protium");
    write_protium(&protium, &schema, &columns);
    let schema_path = dir.path().join("schema.json");
    std::fs::write(&schema_path, schema.to_json().unwrap()).unwrap();
    for extension in ["csv", "json"] {
        let external = dir.path().join("out").with_extension(extension);
        let back = dir.path().join("back.protium");
        convert(&protium, &external, None);
        convert(&external, &back, Some(&schema_path));
        let (_, got) = read_protium(&back);
        for (name, want) in &texts {
            assert_eq!(rows(&schema, &got, name), want, "{extension} {name}");
        }
    }
}

/// Parquet and Avro have the types themselves, so no schema is needed.
#[test]
fn parquet_and_avro_keep_the_values() {
    let dir = tempfile::tempdir().unwrap();
    let (schema, columns, texts) = table();
    let protium = dir.path().join("in.protium");
    write_protium(&protium, &schema, &columns);
    for extension in ["parquet", "avro"] {
        let external = dir.path().join("out").with_extension(extension);
        let back = dir.path().join("back.protium");
        convert(&protium, &external, None);
        convert(&external, &back, None);
        let (got_schema, got) = read_protium(&back);
        for (name, want) in &texts {
            // Neither has durations, and Avro has no times of day in nanoseconds.
            if name.starts_with("dur_") || (extension == "avro" && name.starts_with("ns_time_")) {
                continue;
            }
            assert_eq!(&rows(&got_schema, &got, name), want, "{extension} {name}");
        }
    }
}

/// Both formats know whether a time is a point in time or the time on a local clock. Neither
/// has seconds, nor the name of a time zone.
#[test]
fn parquet_and_avro_keep_the_unit_and_whether_there_is_a_time_zone() {
    use TimeUnit::*;
    let types: Vec<(String, LogicalType, LogicalType)> = [Seconds, Millis, Micros, Nanos]
        .into_iter()
        .flat_map(|unit| {
            let kept = if unit == Seconds { Millis } else { unit };
            [None, Some("UTC"), Some("Europe/Berlin")].map(|zone| {
                let name = format!("{unit:?}_{}", zone.unwrap_or("local").replace('/', "_"));
                let utc = zone.map(|_| "UTC");
                (name, datetime(unit, zone), datetime(kept, utc))
            })
        })
        .collect();
    let specs = types
        .iter()
        .map(|(name, lt, _)| ColumnSpec::new(name.clone(), lt.clone(), default_encodings(lt)));
    let schema = Schema::new(specs.collect());
    let columns = types
        .iter()
        .map(|(name, ..)| (name.clone(), times(vec![DAY, -1])))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let protium = dir.path().join("in.protium");
    write_protium(&protium, &schema, &columns);
    for extension in ["parquet", "avro"] {
        let external = dir.path().join("out").with_extension(extension);
        let back = dir.path().join("back.protium");
        convert(&protium, &external, None);
        convert(&external, &back, None);
        let (schema, columns) = read_protium(&back);
        for (spec, (name, _, want)) in schema.columns.iter().zip(&types) {
            // Parquet columns written here cannot be null either.
            assert_eq!(&spec.logical_type, want, "{extension} {name}");
            let factor = if name.starts_with("Seconds") {
                1_000
            } else {
                1
            };
            assert_eq!(
                columns[name],
                times(vec![DAY * factor, -factor]),
                "{extension} {name}"
            );
        }
    }
}

/// Seconds become milliseconds, and dates have 32 bits.
#[test]
fn times_that_avro_cannot_hold_are_an_error_with_the_column_and_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let millis = LogicalType::Date {
        unit: DateUnit::Millis,
    };
    let time = |unit| LogicalType::Time { unit };
    let cases = [
        (
            datetime(TimeUnit::Seconds, None),
            times(vec![0, i64::MAX]),
            "row 2 has a time that is too far from 1970 for Avro; use JSON instead",
        ),
        (
            millis,
            LogicalColumn::Date64 {
                values: vec![i64::MIN],
            },
            "row 1 has a date that is too far from 1970 for Avro; use JSON instead",
        ),
        (
            time(TimeUnit::Seconds),
            LogicalColumn::Time {
                values: vec![0, 0, i64::MAX],
            },
            "row 3 has a time of day that is too large for Avro; use JSON instead",
        ),
        (
            time(TimeUnit::Millis),
            LogicalColumn::Time {
                values: vec![i64::from(i32::MAX) + 1],
            },
            "row 1 has a time of day that is too large for Avro; use JSON instead",
        ),
    ];
    for (lt, column, reason) in cases {
        let schema = Schema::new(vec![ColumnSpec::new("v", lt, vec![])]);
        let columns = HashMap::from([("v".to_owned(), column)]);
        let path = dir.path().join("out.avro");
        let error = protium::schema::write_avro_data(&path, &schema, &columns).unwrap_err();
        assert_eq!(error.to_string(), format!("schema column 'v': {reason}"));
    }
}

/// Decimals of the highest precision can have every integer. All formats that have the type
/// keep it.
#[test]
fn decimals_of_the_highest_precision_keep_all_integers() {
    let small = LogicalType::Decimal128 {
        precision: 38,
        scale: 1,
    };
    let large = LogicalType::Decimal256 {
        precision: 76,
        scale: 40,
    };
    let (lowest, highest) = (i128::MIN, i128::MAX);
    let columns = HashMap::from([
        (
            "small".to_owned(),
            LogicalColumn::Decimal128 {
                values: vec![123_456, lowest, -5, highest],
            },
        ),
        (
            "large".to_owned(),
            LogicalColumn::Decimal256 {
                values: vec![
                    I256::from(123_456),
                    I256::from_parts(lowest, 0),
                    I256::from(-5),
                    I256::from_parts(highest, u128::MAX),
                ],
            },
        ),
    ]);
    let specs = [("small", small), ("large", large)];
    let schema = Schema::new(
        specs
            .map(|(name, lt)| ColumnSpec::new(name, lt.clone(), default_encodings(&lt)))
            .into(),
    );
    let dir = tempfile::tempdir().unwrap();
    let protium = dir.path().join("in.protium");
    write_protium(&protium, &schema, &columns);
    assert_eq!(read_protium(&protium).1, columns);

    let file = std::fs::File::open(&protium).unwrap();
    let mut reader = ProtiumReader::new(file, &CoderRegistry::default()).unwrap();
    for spec in &schema.columns {
        let stats = reader.stripe_column_stats(0, &spec.name).unwrap();
        assert!(stats[0].exact_min().is_some() && stats[0].exact_max().is_some());
    }
    for extension in ["parquet", "avro"] {
        let external = dir.path().join("out").with_extension(extension);
        let back = dir.path().join("back.protium");
        convert(&protium, &external, None);
        convert(&external, &back, None);
        assert_eq!(read_protium(&back).1, columns, "{extension}");
    }
    let text = rows(&schema, &columns, "small");
    assert_eq!(text[..1], ["12345.6"]);
    for spec in &schema.columns {
        let (lt, column) = (&spec.logical_type, &columns[&spec.name]);
        let array = protium::arrow::to_arrow_array(column.clone(), lt).unwrap();
        let back = protium::arrow::from_arrow_array(&array, lt).unwrap();
        assert_eq!(&back, column);
    }
}

#[test]
fn decimals_with_more_digits_than_their_precision_are_errors() {
    let write = |lt: LogicalType, column: LogicalColumn| {
        let list = |lt| LogicalType::List {
            inner: Box::new(lt),
        };
        let lists = LogicalColumn::List {
            offsets: vec![0, column.row_count() as u32],
            values: Box::new(column.clone()),
        };
        let results = [(list(lt.clone()), lists), (lt, column)].map(|(lt, column)| {
            let encodings = default_encodings(&lt);
            let schema = Schema::new(vec![ColumnSpec::new("price", lt, encodings)]);
            let writer = ProtiumWriter::new(Vec::new(), schema, &CoderRegistry::default());
            writer.unwrap().write_column("price", column)
        });
        let [nested, alone] = results.map(|result| result.map_err(|e| e.to_string()));
        assert_eq!(nested.is_ok(), alone.is_ok());
        alone
    };
    let small = |values: &[i128]| {
        let lt = LogicalType::Decimal128 {
            precision: 5,
            scale: 2,
        };
        let values = values.to_vec();
        write(lt, LogicalColumn::Decimal128 { values })
    };
    small(&[]).unwrap();
    small(&[99_999, 0, -99_999]).unwrap();
    for (value, text) in [
        (100_000, "'price': 1000.00"),
        (-123_456, "'price': -1234.56"),
    ] {
        let error = small(&[1, value, 2]).unwrap_err();
        assert!(
            error.contains(&format!("{text} has more than 5 digits")),
            "{error}"
        );
    }
    let large = |values: &[&str]| {
        let lt = LogicalType::Decimal256 {
            precision: 50,
            scale: 0,
        };
        let values = values.iter().map(|text| text.parse().unwrap()).collect();
        write(lt, LogicalColumn::Decimal256 { values })
    };
    let nines = "9".repeat(50);
    large(&[&nines, &format!("-{nines}")]).unwrap();
    let error = large(&[&format!("-1{nines}")]).unwrap_err();
    assert!(error.contains("has more than 50 digits"), "{error}");
}
