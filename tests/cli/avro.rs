//! CLI integration tests for Avro Object Container Format (`.avro`) round-trips.
//!
//! Tests cover:
//! 1. Flat `.avro` → `.protium` → `.avro` round-trip (primitives)
//! 2. `.avro` with nullable fields → `.protium` → `.avro` round-trip
//! 3. `.avro` with nested struct → `.protium` → `.avro` round-trip
//! 4. `.avro` with list field → `.protium` → `.avro` round-trip
//! 5. Unions of several types with null at any place, from Avro and from JSON
//! 6. The message for a column that Avro cannot have

use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Write an Avro OCF file with a flat schema: id (long) + label (string).
fn write_flat_avro(dir: &TempDir) -> PathBuf {
    use apache_avro::types::Value as AV;
    use apache_avro::{Codec, Schema as AvroSchema, Writer};

    let path = dir.path().join("flat.avro");
    let raw_schema = r#"{
        "type": "record",
        "name": "Row",
        "fields": [
            {"name": "id",    "type": "long"},
            {"name": "label", "type": "string"}
        ]
    }"#;
    let schema = AvroSchema::parse_str(raw_schema).expect("schema parse");
    let out = fs::File::create(&path).expect("create avro");
    let mut writer = Writer::with_codec(&schema, out, Codec::Null);
    for (id, label) in [(1i64, "alpha"), (2, "beta"), (3, "gamma")] {
        let mut record = apache_avro::types::Record::new(&schema).expect("record");
        record.put("id", AV::Long(id));
        record.put("label", AV::String(label.to_string()));
        writer.append(record).expect("append");
    }
    writer.flush().expect("flush");
    path
}

/// Write an Avro OCF file with a nullable field: id (long) + score (["null","double"]).
fn write_nullable_avro(dir: &TempDir) -> PathBuf {
    use apache_avro::types::Value as AV;
    use apache_avro::{Codec, Schema as AvroSchema, Writer};

    let path = dir.path().join("nullable.avro");
    let raw_schema = r#"{
        "type": "record",
        "name": "NullableRow",
        "fields": [
            {"name": "id",    "type": "long"},
            {"name": "score", "type": ["null", "double"], "default": null}
        ]
    }"#;
    let schema = AvroSchema::parse_str(raw_schema).expect("schema parse");
    let out = fs::File::create(&path).expect("create avro");
    let mut writer = Writer::with_codec(&schema, out, Codec::Null);

    let rows: &[(i64, Option<f64>)] = &[(10, Some(1.5)), (20, None), (30, Some(3.5))];
    for (id, score) in rows {
        let mut record = apache_avro::types::Record::new(&schema).expect("record");
        record.put("id", AV::Long(*id));
        let score_val = match score {
            None => AV::Union(0, Box::new(AV::Null)),
            Some(v) => AV::Union(1, Box::new(AV::Double(*v))),
        };
        record.put("score", score_val);
        writer.append(record).expect("append");
    }
    writer.flush().expect("flush");
    path
}

/// Write an Avro OCF file with a nested struct field.
fn write_nested_avro(dir: &TempDir) -> PathBuf {
    use apache_avro::types::Value as AV;
    use apache_avro::{Codec, Schema as AvroSchema, Writer};

    let path = dir.path().join("nested.avro");
    let raw_schema = r#"{
        "type": "record",
        "name": "Event",
        "fields": [
            {"name": "name", "type": "string"},
            {"name": "loc", "type": {
                "type": "record",
                "name": "Location",
                "fields": [
                    {"name": "lat", "type": "double"},
                    {"name": "lon", "type": "double"}
                ]
            }}
        ]
    }"#;
    let schema = AvroSchema::parse_str(raw_schema).expect("schema parse");
    let out = fs::File::create(&path).expect("create avro");
    let mut writer = Writer::with_codec(&schema, out, Codec::Null);

    let rows: &[(&str, f64, f64)] = &[
        ("p1", 37.7, -122.4),
        ("p2", 40.7, -74.0),
        ("p3", 51.5, -0.1),
    ];
    for (name, lat, lon) in rows {
        let mut record = apache_avro::types::Record::new(&schema).expect("record");
        record.put("name", AV::String(name.to_string()));
        let loc = AV::Record(vec![
            ("lat".to_string(), AV::Double(*lat)),
            ("lon".to_string(), AV::Double(*lon)),
        ]);
        record.put("loc", loc);
        writer.append(record).expect("append");
    }
    writer.flush().expect("flush");
    path
}

/// Write an Avro OCF file with a list-of-long field.
fn write_list_avro(dir: &TempDir) -> PathBuf {
    use apache_avro::types::Value as AV;
    use apache_avro::{Codec, Schema as AvroSchema, Writer};

    let path = dir.path().join("list.avro");
    let raw_schema = r#"{
        "type": "record",
        "name": "ListRow",
        "fields": [
            {"name": "key",  "type": "string"},
            {"name": "nums", "type": {"type": "array", "items": "long"}}
        ]
    }"#;
    let schema = AvroSchema::parse_str(raw_schema).expect("schema parse");
    let out = fs::File::create(&path).expect("create avro");
    let mut writer = Writer::with_codec(&schema, out, Codec::Null);

    let rows: &[(&str, &[i64])] = &[("a", &[1, 2, 3]), ("b", &[]), ("c", &[10, 20])];
    for (key, nums) in rows {
        let mut record = apache_avro::types::Record::new(&schema).expect("record");
        record.put("key", AV::String(key.to_string()));
        let arr = AV::Array(nums.iter().map(|n| AV::Long(*n)).collect());
        record.put("nums", arr);
        writer.append(record).expect("append");
    }
    writer.flush().expect("flush");
    path
}

// ---------------------------------------------------------------------------
// 1. Flat record round-trip: .avro → .protium → .avro
// ---------------------------------------------------------------------------

#[test]
fn avro_flat_to_protium_to_avro_roundtrip() {
    let dir = TempDir::new().unwrap();
    let avro_in = write_flat_avro(&dir);
    let protium_path = dir.path().join("flat.protium");
    let avro_out = dir.path().join("flat_out.avro");

    // .avro → .protium
    protium_cmd()
        .arg("convert")
        .arg(&avro_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from flat .avro"
    );

    // .protium → .avro
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&avro_out)
        .assert()
        .success();
    assert!(avro_out.exists(), "output .avro not created");

    // Verify the round-tripped Avro file is readable and has 3 rows.
    use apache_avro::Reader;
    let f = fs::File::open(&avro_out).unwrap();
    let reader = Reader::new(f).expect("open roundtrip avro");
    let values: Vec<_> = reader.collect();
    assert_eq!(values.len(), 3, "expected 3 rows in round-tripped .avro");
}

// ---------------------------------------------------------------------------
// 2. Nullable field round-trip: .avro → .protium → .avro
// ---------------------------------------------------------------------------

#[test]
fn avro_nullable_to_protium_to_avro_roundtrip() {
    let dir = TempDir::new().unwrap();
    let avro_in = write_nullable_avro(&dir);
    let protium_path = dir.path().join("nullable.protium");
    let avro_out = dir.path().join("nullable_out.avro");

    // .avro → .protium
    protium_cmd()
        .arg("convert")
        .arg(&avro_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from nullable .avro"
    );

    // .protium → .avro
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&avro_out)
        .assert()
        .success();
    assert!(avro_out.exists(), "output nullable .avro not created");

    // Verify readable.
    use apache_avro::Reader;
    let f = fs::File::open(&avro_out).unwrap();
    let reader = Reader::new(f).expect("open roundtrip nullable avro");
    let values: Vec<_> = reader.collect();
    assert_eq!(values.len(), 3, "expected 3 rows");
}

// ---------------------------------------------------------------------------
// 3. Nested struct round-trip: .avro → .protium → .avro
// ---------------------------------------------------------------------------

#[test]
fn avro_nested_struct_to_protium_to_avro_roundtrip() {
    let dir = TempDir::new().unwrap();
    let avro_in = write_nested_avro(&dir);
    let protium_path = dir.path().join("nested.protium");
    let avro_out = dir.path().join("nested_out.avro");

    // .avro → .protium
    protium_cmd()
        .arg("convert")
        .arg(&avro_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from nested .avro"
    );

    // .protium → .avro
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&avro_out)
        .assert()
        .success();
    assert!(avro_out.exists(), "output nested .avro not created");

    // Verify 3 readable rows.
    use apache_avro::Reader;
    let f = fs::File::open(&avro_out).unwrap();
    let reader = Reader::new(f).expect("open roundtrip nested avro");
    let values: Vec<_> = reader.collect();
    assert_eq!(values.len(), 3, "expected 3 rows in nested round-trip");
}

// ---------------------------------------------------------------------------
// 4. List field round-trip: .avro → .protium → .avro
// ---------------------------------------------------------------------------

#[test]
fn avro_list_to_protium_to_avro_roundtrip() {
    let dir = TempDir::new().unwrap();
    let avro_in = write_list_avro(&dir);
    let protium_path = dir.path().join("list.protium");
    let avro_out = dir.path().join("list_out.avro");

    // .avro → .protium
    protium_cmd()
        .arg("convert")
        .arg(&avro_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from list .avro"
    );

    // .protium → .avro
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&avro_out)
        .assert()
        .success();
    assert!(avro_out.exists(), "output list .avro not created");

    // Verify 3 readable rows.
    use apache_avro::Reader;
    let f = fs::File::open(&avro_out).unwrap();
    let reader = Reader::new(f).expect("open roundtrip list avro");
    let values: Vec<_> = reader.collect();
    assert_eq!(values.len(), 3, "expected 3 rows in list round-trip");
}

// ---------------------------------------------------------------------------
// 5. Unions of several types with null
// ---------------------------------------------------------------------------

use apache_avro::types::Value as AV;

fn some(branch: u32, value: AV) -> AV {
    AV::Union(branch, Box::new(value))
}

fn null(branch: u32) -> AV {
    some(branch, AV::Null)
}

fn text(s: &str) -> AV {
    AV::String(s.to_owned())
}

fn convert(from: &std::path::Path, to: &std::path::Path) {
    let mut command = protium_cmd();
    command.arg("convert").arg(from).arg("-o").arg(to);
    command.assert().success();
}

/// The values of the field `v` of an Avro file, and its type in the file.
fn read_field_v(path: &std::path::Path) -> (serde_json::Value, Vec<AV>) {
    let reader = apache_avro::Reader::new(fs::File::open(path).unwrap()).unwrap();
    let schema = serde_json::to_value(reader.writer_schema()).unwrap();
    let values = reader.map(|row| match row.unwrap() {
        AV::Record(mut fields) => fields.remove(0).1,
        other => panic!("not a record: {other:?}"),
    });
    (schema["fields"][0]["type"].clone(), values.collect())
}

/// Avro numbers the branches of a union, null included. A union that can be null is written
/// with null first, wherever it was in the input.
#[test]
fn unions_with_null_at_any_place_keep_their_values() {
    let day = r#"{"type": "int", "logicalType": "date"}"#;
    let record = |name: &str, kind: &str| {
        format!(
            r#"{{"type": "record", "name": "{name}", "fields": [{{"name": "x", "type": "{kind}"}}]}}"#
        )
    };
    let x = |value| AV::Record(vec![("x".to_owned(), value)]);
    // The type, its values, and the values after the round trip.
    let cases: Vec<(String, Vec<AV>, Vec<AV>)> = vec![
        (
            r#"["null", "int", "string"]"#.into(),
            vec![some(1, AV::Int(7)), null(0), some(2, text("a"))],
            vec![some(1, AV::Int(7)), null(0), some(2, text("a"))],
        ),
        (
            r#"["int", "string", "null"]"#.into(),
            vec![some(0, AV::Int(7)), null(2), some(1, text("a"))],
            vec![some(1, AV::Int(7)), null(0), some(2, text("a"))],
        ),
        (
            r#"["int", "null", "string"]"#.into(),
            vec![some(0, AV::Int(7)), null(1), some(2, text("a"))],
            vec![some(1, AV::Int(7)), null(0), some(2, text("a"))],
        ),
        // Without a null in the data, only the schema tells where it is.
        (
            r#"["int", "null", "string"]"#.into(),
            vec![some(2, text("a"))],
            vec![some(2, text("a"))],
        ),
        (
            r#"["null", "int", "long"]"#.into(),
            vec![some(2, AV::Long(1 << 40)), some(1, AV::Int(7))],
            vec![some(2, AV::Long(1 << 40)), some(1, AV::Int(7))],
        ),
        (
            format!(r#"["null", {day}, "string"]"#),
            vec![some(1, AV::Date(19_844)), null(0)],
            vec![some(1, AV::Date(19_844)), null(0)],
        ),
        (
            format!(
                r#"["null", {}, {}]"#,
                record("A", "int"),
                record("B", "string")
            ),
            vec![some(2, x(text("a"))), some(1, x(AV::Int(7)))],
            vec![some(2, x(text("a"))), some(1, x(AV::Int(7)))],
        ),
        (
            r#"{"type": "array", "items": ["string", "null", "long"]}"#.into(),
            vec![
                AV::Array(vec![some(2, AV::Long(7)), null(1)]),
                AV::Array(vec![]),
                AV::Array(vec![some(0, text("a"))]),
            ],
            vec![
                AV::Array(vec![some(2, AV::Long(7)), null(0)]),
                AV::Array(vec![]),
                AV::Array(vec![some(1, text("a"))]),
            ],
        ),
        (
            r#"["int", "string"]"#.into(),
            vec![some(1, text("a")), some(0, AV::Int(7))],
            vec![some(1, text("a")), some(0, AV::Int(7))],
        ),
        // A union of one type is that type.
        (
            r#"["int"]"#.into(),
            vec![some(0, AV::Int(7))],
            vec![AV::Int(7)],
        ),
    ];
    let dir = TempDir::new().unwrap();
    let [avro, protium, back] =
        ["in.avro", "data.protium", "out.avro"].map(|name| dir.path().join(name));
    for (kind, values, want) in cases {
        let schema = format!(
            r#"{{"type": "record", "name": "Row", "fields": [{{"name": "v", "type": {kind}}}]}}"#
        );
        let schema = apache_avro::Schema::parse_str(&schema).unwrap();
        let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
        for value in values {
            writer
                .append(AV::Record(vec![("v".to_owned(), value)]))
                .unwrap();
        }
        writer.flush().unwrap();
        convert(&avro, &protium);
        convert(&protium, &back);
        assert_eq!(read_field_v(&back).1, want, "{kind}");
    }
}

/// The second use of a type only names it.
#[test]
fn unions_with_null_in_a_type_that_is_used_twice_keep_their_values() {
    let schema = r#"{"type": "record", "name": "Row", "fields": [
        {"name": "a", "type": {"type": "record", "name": "Cell", "fields": [
            {"name": "v", "type": ["int", "string", "null", "long"]}]}},
        {"name": "b", "type": {"type": "array", "items": "Cell"}}]}"#;
    let cell = |value| AV::Record(vec![("v".to_owned(), value)]);
    let dir = TempDir::new().unwrap();
    let [avro, protium, json] =
        ["in.avro", "data.protium", "out.json"].map(|name| dir.path().join(name));
    let schema = apache_avro::Schema::parse_str(schema).unwrap();
    let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
    writer
        .append(AV::Record(vec![
            ("a".to_owned(), cell(some(3, AV::Long(1)))),
            (
                "b".to_owned(),
                AV::Array(vec![cell(some(1, text("x"))), cell(some(3, AV::Long(2)))]),
            ),
        ]))
        .unwrap();
    writer.flush().unwrap();
    convert(&avro, &protium);
    convert(&protium, &json);
    assert_eq!(
        fs::read_to_string(&json).unwrap(),
        "{\"a\":{\"v\":{\"long\":1}},\"b\":[{\"v\":{\"string\":\"x\"}},{\"v\":{\"long\":2}}]}\n"
    );
}

/// Files name the types with their namespace, also those that are used again.
#[test]
fn types_with_a_namespace_can_be_used_twice() {
    let schema = r#"{"type": "record", "name": "Row", "namespace": "org.example", "fields": [
        {"name": "a", "type": {"type": "record", "name": "Cell", "fields": [
            {"name": "kind", "type": {"type": "enum", "name": "Kind", "symbols": ["LTE", "NR"]}}]}},
        {"name": "b", "type": {"type": "array", "items": "Cell"}},
        {"name": "c", "type": ["null", "Kind", "Cell"]}]}"#;
    let kind = |i, name: &str| AV::Enum(i, name.to_owned());
    let cell = |kind| AV::Record(vec![("kind".to_owned(), kind)]);
    let dir = TempDir::new().unwrap();
    let [avro, protium, json] =
        ["in.avro", "data.protium", "out.json"].map(|name| dir.path().join(name));
    let schema = apache_avro::Schema::parse_str(schema).unwrap();
    let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
    for c in [some(1, kind(1, "NR")), some(2, cell(kind(0, "LTE")))] {
        let row = [
            ("a", cell(kind(0, "LTE"))),
            ("b", AV::Array(vec![cell(kind(1, "NR"))])),
            ("c", c),
        ];
        let row = row.map(|(name, value)| (name.to_owned(), value));
        writer.append(AV::Record(row.into())).unwrap();
    }
    writer.flush().unwrap();
    convert(&avro, &protium);
    convert(&protium, &json);
    assert_eq!(
        fs::read_to_string(&json).unwrap(),
        "{\"a\":{\"kind\":\"LTE\"},\"b\":[{\"kind\":\"NR\"}],\"c\":{\"Kind\":\"NR\"}}\n\
         {\"a\":{\"kind\":\"LTE\"},\"b\":[{\"kind\":\"NR\"}],\"c\":{\"Cell\":{\"kind\":\"LTE\"}}}\n"
    );
}

/// Protium has no type for months, days and milliseconds in one value.
#[test]
fn durations_become_their_twelve_bytes() {
    let duration = |name| {
        format!(r#"{{"type": "fixed", "name": "{name}", "size": 12, "logicalType": "duration"}}"#)
    };
    let schema = format!(
        r#"{{"type": "record", "name": "Row", "fields": [
            {{"name": "a", "type": {}}}, {{"name": "b", "type": ["null", "string", {}]}}]}}"#,
        duration("A"),
        duration("B")
    );
    let schema = apache_avro::Schema::parse_str(&schema).unwrap();
    let dir = TempDir::new().unwrap();
    let [avro, protium, json] =
        ["in.avro", "data.protium", "out.json"].map(|name| dir.path().join(name));
    let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
    let value = |first| AV::Duration([first, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0].into());
    for (a, b) in [(value(1), some(2, value(4))), (value(5), null(0))] {
        let row = vec![("a".to_owned(), a), ("b".to_owned(), b)];
        writer.append(AV::Record(row)).unwrap();
    }
    writer.flush().unwrap();
    convert(&avro, &protium);
    convert(&protium, &json);
    assert_eq!(
        fs::read_to_string(&json).unwrap(),
        "{\"a\":\"010000000200000003000000\",\"b\":{\"duration\":\"040000000200000003000000\"}}\n\
         {\"a\":\"050000000200000003000000\",\"b\":null}\n"
    );
}

/// More bytes than the type needs are allowed if they only repeat the sign.
#[test]
fn decimals_with_too_many_bits_for_their_type_are_an_error() {
    let schema = r#"{"type": "record", "name": "Row", "fields": [{"name": "v", "type":
        {"type": "array", "items":
            {"type": "bytes", "logicalType": "decimal", "precision": 10, "scale": 2}}}]}"#;
    let schema = apache_avro::Schema::parse_str(schema).unwrap();
    let dir = TempDir::new().unwrap();
    let [avro, protium, json] =
        ["in.avro", "data.protium", "out.json"].map(|name| dir.path().join(name));
    // Two values per row.
    let write = |first_bytes: &[u8]| {
        let decimal = |&first_byte: &u8| {
            let mut bytes = [first_byte; 17];
            bytes[1..].copy_from_slice(&(-5i128).to_be_bytes());
            AV::Decimal(bytes.into())
        };
        let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
        for bytes in first_bytes.chunks(2) {
            let values = AV::Array(bytes.iter().map(decimal).collect());
            let row = vec![("v".to_owned(), values)];
            writer.append(AV::Record(row)).unwrap();
        }
        writer.flush().unwrap();
    };
    write(&[0xff, 0xff]);
    convert(&avro, &protium);
    convert(&protium, &json);
    assert_eq!(
        fs::read_to_string(&json).unwrap(),
        "{\"v\":[\"-0.05\",\"-0.05\"]}\n"
    );

    write(&[0xff, 0xff, 0xff, 0xff, 0xff, 0]);
    for stripe_rows in ["2", "100"] {
        let mut command = protium_cmd();
        command.args(["convert", "--stripe-rows", stripe_rows]);
        command.arg(&avro).arg("-o").arg(&protium);
        command.assert().failure().stderr(predicates::str::contains(
            "column 'v': row 3: a decimal has more than 128 bits",
        ));
    }
}

/// Not every program checks what it writes.
#[test]
fn decimals_with_more_digits_than_their_type_get_a_longer_one() {
    let decimal = r#"{"type": "bytes", "logicalType": "decimal", "precision": 5, "scale": 2}"#;
    let schema = format!(
        r#"{{"type": "record", "name": "Row", "fields": [
            {{"name": "id", "type": "long"}},
            {{"name": "v", "type": {decimal}}},
            {{"name": "list", "type": {{"type": "array", "items": ["null", {decimal}]}}}}]}}"#
    );
    let schema = apache_avro::Schema::parse_str(&schema).unwrap();
    let dir = TempDir::new().unwrap();
    let path = |name: &str| dir.path().join(name);
    let mut writer = apache_avro::Writer::new(&schema, fs::File::create(path("in.avro")).unwrap());
    let bytes = |value: i64| AV::Decimal(value.to_be_bytes().into());
    for (id, value) in [(1, 99_999), (2, 12_345_678)] {
        let row = vec![
            ("id".to_owned(), AV::Long(id)),
            ("v".to_owned(), bytes(value)),
            (
                "list".to_owned(),
                AV::Array(vec![null(0), some(1, bytes(-value))]),
            ),
        ];
        writer.append(AV::Record(row)).unwrap();
    }
    writer.flush().unwrap();

    let run = |args: &str| {
        let mut command = protium_cmd();
        command.current_dir(&dir).args(args.split(' ')).assert()
    };
    run("infer-schema in.avro --out s.json").success();
    let rows = concat!(
        r#"{"id":1,"v":"999.99","list":[null,"-999.99"]}"#,
        "\n",
        r#"{"id":2,"v":"123456.78","list":[null,"-123456.78"]}"#,
        "\n"
    );
    for options in ["", " --optimize", " --schema s.json"] {
        run(&format!("convert in.avro -o o.protium{options}"))
            .success()
            .stderr(
                predicates::str::contains(
                    "'v' is stored as Decimal128(38,2) instead of Decimal128(5,2): \
                     row 2 has 123456.78",
                )
                .and(predicates::str::contains("'list' is stored as"))
                .and(predicates::str::contains("'id'").not()),
            );
        convert(&path("o.protium"), &path("o.json"));
        assert_eq!(
            fs::read_to_string(path("o.json")).unwrap(),
            rows,
            "{options}"
        );
    }
    run("convert in.avro -o strict.protium --schema s.json --strict-schema")
        .failure()
        .stderr(predicates::str::contains(
            "'v': 123456.78 has more than 5 digits",
        ));
    assert!(!path("strict.protium").exists());
}

#[test]
fn json_fields_with_nulls_numbers_and_texts_can_become_avro() {
    let dir = TempDir::new().unwrap();
    let [json, protium, avro] =
        ["in.json", "data.protium", "out.avro"].map(|name| dir.path().join(name));
    fs::write(
        &json,
        "{\"v\":1}\n{\"v\":\"a\"}\n{\"v\":null}\n{\"v\":2.5}\n",
    )
    .unwrap();
    convert(&json, &protium);
    convert(&protium, &avro);
    assert_eq!(
        read_field_v(&avro),
        (
            serde_json::json!(["null", "long", "double", "string"]),
            vec![
                some(1, AV::Long(1)),
                some(3, text("a")),
                null(0),
                some(2, AV::Double(2.5)),
            ]
        )
    );
}

/// Such a record has no values that would tell the number of rows.
#[test]
fn records_without_fields_stay_empty() {
    let empty = r#"{"type": "record", "name": "E", "fields": []}"#;
    let record = || AV::Record(Vec::new());
    let dir = TempDir::new().unwrap();
    let [avro, protium, json] =
        ["in.avro", "data.protium", "out.json"].map(|name| dir.path().join(name));
    for (kind, values, want) in [
        (
            empty.to_owned(),
            [record(), record()],
            "{\"v\":{}}\n{\"v\":{}}\n",
        ),
        (
            format!("[\"null\", {empty}]"),
            [null(0), some(1, record())],
            "{\"v\":null}\n{\"v\":{}}\n",
        ),
        (
            format!("[{empty}, \"long\"]"),
            [some(1, AV::Long(7)), some(0, record())],
            "{\"v\":{\"long\":7}}\n{\"v\":{\"E\":{}}}\n",
        ),
    ] {
        let schema = format!(
            r#"{{"type": "record", "name": "Row", "fields": [{{"name": "v", "type": {kind}}}]}}"#
        );
        let schema = apache_avro::Schema::parse_str(&schema).unwrap();
        let mut writer = apache_avro::Writer::new(&schema, fs::File::create(&avro).unwrap());
        for value in values {
            writer
                .append(AV::Record(vec![("v".to_owned(), value)]))
                .unwrap();
        }
        writer.flush().unwrap();
        convert(&avro, &protium);
        convert(&protium, &json);
        assert_eq!(fs::read_to_string(&json).unwrap(), want, "{kind}");
    }
}

// ---------------------------------------------------------------------------
// 6. What Avro cannot have
// ---------------------------------------------------------------------------

#[test]
fn a_column_name_that_avro_does_not_allow_stops_the_export_with_a_message() {
    let dir = TempDir::new().unwrap();
    let [csv, protium, avro] =
        ["in.csv", "data.protium", "out.avro"].map(|name| dir.path().join(name));
    fs::write(&csv, "time,LTE band\n1,3\n").unwrap();
    convert(&csv, &protium);
    let mut command = protium_cmd();
    command.arg("convert").arg(&protium).arg("-o").arg(&avro);
    command.assert().failure().stderr(
        predicates::str::contains("'LTE band'")
            .and(predicates::str::contains("use Parquet or JSON instead")),
    );
    assert!(!avro.exists());
}
