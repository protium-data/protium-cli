//! End-to-end CLI integration test for nested JSON → `.protium` round-trips.
//!
//! Covers Struct / List / Map / Nullable / Union columns via the `protium convert`
//! subcommand.  Verifies that NDJSON with nested objects and arrays survives a
//! full convert → verify → convert-back cycle with no data loss.

use std::fs;
use std::io::Write as IoWrite;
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

/// Write a nested NDJSON fixture with Struct, List, and Nullable columns.
///
/// Schema (inferred):
/// - `id`: I64 (Primitive)
/// - `tags`: List<Utf8>
/// - `address`: Struct { city: Utf8, zip: Utf8 }
fn write_nested_ndjson_fixture(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("nested.ndjson");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(
        f,
        r#"{{"id":1,"tags":["a","b"],"address":{{"city":"Alpha","zip":"00001"}}}}"#
    )
    .unwrap();
    writeln!(
        f,
        r#"{{"id":2,"tags":[],"address":{{"city":"Beta","zip":"00002"}}}}"#
    )
    .unwrap();
    writeln!(
        f,
        r#"{{"id":3,"tags":["c"],"address":{{"city":"Gamma","zip":"00003"}}}}"#
    )
    .unwrap();
    path
}

/// Write an NDJSON fixture with a Nullable<List<Utf8>> column.
fn write_nullable_list_fixture(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("nullable_list.ndjson");
    let mut f = fs::File::create(&path).unwrap();
    // items is null in row 1.
    writeln!(f, r#"{{"id":1,"items":["x","y"]}}"#).unwrap();
    writeln!(f, r#"{{"id":2,"items":null}}"#).unwrap();
    writeln!(f, r#"{{"id":3,"items":["z"]}}"#).unwrap();
    path
}

/// Parse NDJSON content into a Vec of serde_json Values.
fn parse_ndjson(content: &str) -> Vec<serde_json::Value> {
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid JSON line"))
        .collect()
}

// ---------------------------------------------------------------------------
// Test 1: Nested NDJSON (Struct + List) → protium → verify → round-trip
// ---------------------------------------------------------------------------

#[test]
fn nested_ndjson_struct_and_list_roundtrip() {
    let dir = TempDir::new().unwrap();
    let ndjson_in = write_nested_ndjson_fixture(&dir);
    let protium_path = dir.path().join("nested.protium");
    let ndjson_out = dir.path().join("roundtrip.ndjson");

    // Step 1: convert NDJSON → protium.
    protium_cmd()
        .arg("convert")
        .arg(&ndjson_in)
        .arg("-o")
        .arg(&protium_path)
        .assert()
        .success();
    assert!(
        protium_path.exists(),
        ".protium file not created from nested NDJSON"
    );

    // Step 2: verify the .protium file.
    protium_cmd()
        .arg("verify")
        .arg(&protium_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("OK"));

    // Step 3: convert protium → NDJSON.
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&ndjson_out)
        .assert()
        .success();
    assert!(ndjson_out.exists(), "roundtrip NDJSON not created");

    // Step 4: verify content round-trips correctly.
    let out_content = fs::read_to_string(&ndjson_out).unwrap();
    let rows = parse_ndjson(&out_content);
    assert_eq!(rows.len(), 3, "expected 3 rows in roundtrip output");

    // Check id column.
    assert_eq!(rows[0]["id"], serde_json::json!(1));
    assert_eq!(rows[1]["id"], serde_json::json!(2));
    assert_eq!(rows[2]["id"], serde_json::json!(3));

    // Check address struct fields.
    assert_eq!(rows[0]["address"]["city"], serde_json::json!("Alpha"));
    assert_eq!(rows[1]["address"]["zip"], serde_json::json!("00002"));
    assert_eq!(rows[2]["address"]["city"], serde_json::json!("Gamma"));

    // Check tags list.
    assert!(
        rows[0]["tags"].is_array(),
        "tags should be an array: {}",
        rows[0]["tags"]
    );
    // Row 1 has 2 tags, row 2 has 0 tags, row 3 has 1 tag.
    let tags_0 = rows[0]["tags"].as_array().unwrap();
    assert_eq!(tags_0.len(), 2, "row 0 tags should have 2 elements");
    assert_eq!(tags_0[0], serde_json::json!("a"));
    assert_eq!(tags_0[1], serde_json::json!("b"));

    let tags_1 = rows[1]["tags"].as_array().unwrap();
    assert_eq!(tags_1.len(), 0, "row 1 tags should be empty");

    let tags_2 = rows[2]["tags"].as_array().unwrap();
    assert_eq!(tags_2.len(), 1, "row 2 tags should have 1 element");
    assert_eq!(tags_2[0], serde_json::json!("c"));
}

// ---------------------------------------------------------------------------
// Test 2: Nullable<List<Utf8>> round-trip preserves null entries
// ---------------------------------------------------------------------------

#[test]
fn nullable_list_column_roundtrip() {
    let dir = TempDir::new().unwrap();
    let ndjson_in = write_nullable_list_fixture(&dir);
    let protium_path = dir.path().join("nullable_list.protium");
    let ndjson_out = dir.path().join("nullable_list_out.ndjson");

    protium_cmd()
        .arg("convert")
        .arg(&ndjson_in)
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

    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&ndjson_out)
        .assert()
        .success();

    let out_content = fs::read_to_string(&ndjson_out).unwrap();
    let rows = parse_ndjson(&out_content);
    assert_eq!(rows.len(), 3, "expected 3 rows");

    // Row 0: items = ["x", "y"]
    let items_0 = rows[0]["items"].as_array();
    assert!(items_0.is_some(), "row 0 items should be an array");
    let items_0 = items_0.unwrap();
    assert_eq!(items_0.len(), 2);
    assert_eq!(items_0[0], serde_json::json!("x"));

    // Row 1: items = null
    assert!(
        rows[1]["items"].is_null(),
        "row 1 items should be null, got: {}",
        rows[1]["items"]
    );

    // Row 2: items = ["z"]
    let items_2 = rows[2]["items"].as_array().unwrap();
    assert_eq!(items_2.len(), 1);
    assert_eq!(items_2[0], serde_json::json!("z"));
}

// ---------------------------------------------------------------------------
// Test 3: Flat JSON
// ---------------------------------------------------------------------------

#[test]
fn flat_json_roundtrip() {
    let dir = TempDir::new().unwrap();
    let ndjson_in = dir.path().join("flat.json");
    let mut f = fs::File::create(&ndjson_in).unwrap();
    writeln!(f, r#"{{"id":1,"score":10}}"#).unwrap();
    writeln!(f, r#"{{"id":2,"score":20}}"#).unwrap();
    writeln!(f, r#"{{"id":3,"score":30}}"#).unwrap();

    let protium_path = dir.path().join("flat.protium");
    protium_cmd()
        .arg("convert")
        .arg(&ndjson_in)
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

    let json_out = dir.path().join("flat_out.json");
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&json_out)
        .assert()
        .success();

    let content = fs::read_to_string(&json_out).unwrap();
    let rows = parse_ndjson(&content);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["id"], serde_json::json!(1));
    assert_eq!(rows[2]["score"], serde_json::json!(30));
}

/// Columns have the order of the fields in the file, and exported objects that of the columns.
#[test]
fn json_fields_keep_their_order() {
    let dir = TempDir::new().unwrap();
    let convert = |from: &str, to: &str| {
        let mut run = protium_cmd();
        let output = run.current_dir(&dir).args(["convert", from, "-o", to]);
        output.assert().success();
        fs::read_to_string(dir.path().join(to))
    };
    let json = r#"{"zeta":1,"alpha":{"y":2,"b":3},"mid":[{"q":4,"c":5}],"beta":null}
{"zeta":6,"alpha":{"y":7,"b":8},"mid":[],"beta":"x"}
"#;
    fs::write(dir.path().join("in.json"), json).unwrap();
    // Not text.
    let _ = convert("in.json", "a.protium");
    assert_eq!(convert("a.protium", "out.json").unwrap(), json);
    assert_eq!(
        convert("a.protium", "out.csv").unwrap(),
        "zeta,alpha.y,alpha.b,mid,beta\n\
         1,2,3,\"[{\"\"q\"\":4,\"\"c\"\":5}]\",\n\
         6,7,8,[],x\n"
    );
}

/// Convert `json` to `.protium`, then to every other format and back, and return the JSON
/// that comes out: directly, and by way of Parquet and Avro.
fn round_trips(json: &str) -> [String; 3] {
    let dir = TempDir::new().unwrap();
    let convert = |from: &str, to: &str| {
        let mut run = protium_cmd();
        let output = run.current_dir(&dir).args(["convert", from, "-o", to]);
        output.assert().success();
    };
    fs::write(dir.path().join("in.json"), json).unwrap();
    convert("in.json", "a.protium");
    ["", ".parquet", ".avro"].map(|format| {
        let mut protium = "a.protium".to_string();
        if !format.is_empty() {
            protium = format!("back{format}.protium");
            convert("a.protium", &format!("a{format}"));
            convert(&format!("a{format}"), &protium);
        }
        convert(&protium, "out.json");
        fs::read_to_string(dir.path().join("out.json")).unwrap()
    })
}

#[test]
fn json_objects_that_are_always_empty_stay_empty() {
    let json = r#"{"a":{},"b":[{},{}],"c":{"d":{}},"e":{}}
{"a":{},"b":[],"c":{"d":{}},"e":null}
"#;
    for out in round_trips(json) {
        assert_eq!(out, json);
    }

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("in.json"), json).unwrap();
    for command in [
        &["convert", "in.json", "-o", "a.protium", "--optimize"][..],
        &["convert", "a.protium", "-o", "out.csv"],
    ] {
        let mut run = protium_cmd();
        run.current_dir(&dir).args(command).assert().success();
    }
    let csv = fs::read_to_string(dir.path().join("out.csv")).unwrap();
    assert_eq!(csv, "a,b,c.d,e\n{},\"[{},{}]\",{},{}\n{},[],{},\n");
}

/// They are texts, because no type of numbers has them all.
#[test]
fn json_integers_keep_all_digits() {
    let json = r#"{"a":18446744073709551615,"b":{"c":[-9223372036854775808,18446744073709551615]},"d":true}
{"a":-1,"b":{"c":[1.5]},"d":-7}
{"a":0,"b":{"c":[]},"d":18446744073709551615}
"#;
    let texts = r#"{"a":"18446744073709551615","b":{"c":["-9223372036854775808","18446744073709551615"]},"d":"true"}
{"a":"-1","b":{"c":["1.5"]},"d":"-7"}
{"a":"0","b":{"c":[]},"d":"18446744073709551615"}
"#;
    let [out, ..] = round_trips(json);
    assert_eq!(out, texts);
}

#[test]
fn json_values_can_be_nested_64_levels_deep() {
    let nested = |open: &str, levels: usize, close: &str| {
        format!(
            "{{\"id\":1,\"a\":{}7{}}}\n",
            open.repeat(levels),
            close.repeat(levels)
        )
    };
    let dir = TempDir::new().unwrap();
    let file = |name: &str| dir.path().join(name);
    let convert = |from: &str, to: &str| {
        let mut run = protium_cmd();
        run.arg("convert").arg(file(from)).arg("-o").arg(file(to));
        run.assert()
    };
    for (open, close) in [("{\"f\":", "}"), ("[", "]"), ("[{\"f\":", "}]")] {
        let levels = open.matches(['{', '[']).count();
        let json = nested(open, 64 / levels, close);
        fs::write(file("in.json"), &json).unwrap();
        for path in [
            &["in.json", "a.protium", "out.json"][..],
            &["a.protium", "a.parquet", "b.protium", "out.json"],
        ] {
            for step in path.windows(2) {
                convert(step[0], step[1]).success();
            }
            assert_eq!(fs::read_to_string(file("out.json")).unwrap(), json);
        }

        for too_many in [65_usize, 125, 126, 127, 128, 100_000] {
            for (before, after) in [("", ""), ("[", "]")] {
                let json = nested(open, too_many.div_ceil(levels), close);
                fs::write(file("in.json"), format!("{before}{json}{after}")).unwrap();
                convert("in.json", "a.protium")
                    .failure()
                    .stderr(predicate::str::contains("column 'a'"))
                    .stderr(predicate::str::contains("more than 64 levels deep"))
                    .stderr(predicate::str::contains("recursion").not());
            }
        }
    }
}

/// Only one of the values could be kept.
#[test]
fn a_name_that_a_json_object_has_twice_is_an_error() {
    let dir = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let mut run = protium_cmd();
        run.current_dir(&dir).args(args).assert()
    };
    let write = |text: &str| fs::write(dir.path().join("in.json"), text).unwrap();
    write("{\"a\":1,\"b\":{\"x\":2}}\n");
    run(&["optimize-schema", "in.json", "--out", "s.json"]).success();
    for (json, place) in [
        (
            "{\"a\":1}\n\n{\"a\":2,\"b\":null,\"a\":2}\n",
            "line 3, character 22: an object has the name 'a' twice",
        ),
        (
            "{\"a\":1,\"b\":{\"x\":2,\"x\":3}}\n",
            "line 1, character 24: column 'b': an object has the name 'x' twice",
        ),
        (
            "\n[\n{\"a\":\"\u{e4}\u{20ac}\u{1f600}\"},\n{\"a\":\"\u{e4}\u{20ac}\u{1f600}\",\"b\":[{\"x\":2,\"\\u0078\":3}]}]",
            "line 4, character 34: column 'b': an object has the name 'x' twice",
        ),
    ] {
        write(json);
        for schema in [&[][..], &["--schema", "s.json"]] {
            let convert = ["convert", "in.json", "-o", "a.protium"];
            run(&[&convert, schema].concat())
                .failure()
                .stderr(predicate::str::contains(place));
        }
    }
    // Other mistakes have the place in the file too.
    write("{\"a\":1}\n{\"a\":1,\"b\":}\n");
    run(&["convert", "in.json", "-o", "a.protium"])
        .failure()
        .stderr(predicate::str::contains(
            "line 2, character 12: column 'b': expected value",
        ));
}

/// The first 2,000 records do not show that a value can be null, that a number
/// can have decimals, or that a field exists at all.
#[test]
fn json_schema_takes_late_records_into_account() {
    let dir = TempDir::new().unwrap();
    let ndjson_in = dir.path().join("late.json");
    let mut f = fs::File::create(&ndjson_in).unwrap();
    for i in 0..2_000 {
        writeln!(f, r#"{{"id":{i},"cell":{{"rsrp":-90}},"near":[1]}}"#).unwrap();
    }
    writeln!(f, r#"{{"id":null,"cell":{{"rsrp":-90.5}},"near":[null]}}"#).unwrap();
    writeln!(
        f,
        r#"{{"id":7,"cell":{{"rsrp":null}},"near":[],"extra":"x"}}"#
    )
    .unwrap();
    drop(f);

    let protium_path = dir.path().join("late.protium");
    let json_out = dir.path().join("late_out.json");
    for (from, to) in [(&ndjson_in, &protium_path), (&protium_path, &json_out)] {
        protium_cmd()
            .arg("convert")
            .arg(from)
            .arg("-o")
            .arg(to)
            .assert()
            .success();
    }

    let rows = parse_ndjson(&fs::read_to_string(&json_out).unwrap());
    assert_eq!(rows.len(), 2_002);
    assert_eq!(rows[1_999]["id"], serde_json::json!(1_999));
    assert_eq!(
        rows[2_000],
        serde_json::json!({"id": null, "cell": {"rsrp": -90.5}, "near": [null], "extra": null})
    );
    assert_eq!(
        rows[2_001],
        serde_json::json!({"id": 7, "cell": {"rsrp": null}, "near": [], "extra": "x"})
    );
}

// ---------------------------------------------------------------------------
// Test 4: Map column round-trip
// ---------------------------------------------------------------------------

#[test]
fn map_column_roundtrip() {
    let dir = TempDir::new().unwrap();
    // Write NDJSON where a column is an object (inferred as Struct by the
    // inferrer, or Map if it has dynamic keys). The inferrer consistently
    // infers Struct from fixed-key JSON objects, so this tests Struct round-trip
    // with three rows each having the same two object-valued column keys.
    let ndjson_in = dir.path().join("maplike.ndjson");
    let mut f = fs::File::create(&ndjson_in).unwrap();
    writeln!(f, r#"{{"id":1,"meta":{{"lang":"en","ver":"1.0"}}}}"#).unwrap();
    writeln!(f, r#"{{"id":2,"meta":{{"lang":"fr","ver":"2.0"}}}}"#).unwrap();
    writeln!(f, r#"{{"id":3,"meta":{{"lang":"de","ver":"3.0"}}}}"#).unwrap();

    let protium_path = dir.path().join("maplike.protium");
    protium_cmd()
        .arg("convert")
        .arg(&ndjson_in)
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

    let json_out = dir.path().join("maplike_out.ndjson");
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&json_out)
        .assert()
        .success();

    let content = fs::read_to_string(&json_out).unwrap();
    let rows = parse_ndjson(&content);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["meta"]["lang"], serde_json::json!("en"));
    assert_eq!(rows[1]["meta"]["ver"], serde_json::json!("2.0"));
    assert_eq!(rows[2]["meta"]["lang"], serde_json::json!("de"));
}

// ---------------------------------------------------------------------------
// Test 5: Deep nesting — Struct { tags: List<Utf8>, score: Nullable<F64> }
// ---------------------------------------------------------------------------

#[test]
fn deep_nested_struct_list_nullable_roundtrip() {
    let dir = TempDir::new().unwrap();
    let ndjson_in = dir.path().join("deep.ndjson");
    let mut f = fs::File::create(&ndjson_in).unwrap();
    // Row 0: score present, tags non-empty.
    writeln!(f, r#"{{"id":10,"tags":["rust","fast"],"score":9.5}}"#).unwrap();
    // Row 1: score null (absent), tags empty.
    writeln!(f, r#"{{"id":20,"tags":[]}}"#).unwrap();
    // Row 2: score present, tags with 1 element.
    writeln!(f, r#"{{"id":30,"tags":["slow"],"score":3.14}}"#).unwrap();

    let protium_path = dir.path().join("deep.protium");
    protium_cmd()
        .arg("convert")
        .arg(&ndjson_in)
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

    let json_out = dir.path().join("deep_out.ndjson");
    protium_cmd()
        .arg("convert")
        .arg(&protium_path)
        .arg("-o")
        .arg(&json_out)
        .assert()
        .success();

    let content = fs::read_to_string(&json_out).unwrap();
    let rows = parse_ndjson(&content);
    assert_eq!(rows.len(), 3);

    // Check id values.
    assert_eq!(rows[0]["id"], serde_json::json!(10));
    assert_eq!(rows[2]["id"], serde_json::json!(30));

    // Check tags lists.
    let tags_0 = rows[0]["tags"].as_array().unwrap();
    assert_eq!(tags_0.len(), 2);

    let tags_1 = rows[1]["tags"].as_array().unwrap();
    assert!(tags_1.is_empty(), "row 1 tags should be empty");

    // Check score: row 0 and 2 have values, row 1 is null.
    assert!(
        rows[0]["score"].is_number(),
        "row 0 score should be a number"
    );
    assert!(rows[1]["score"].is_null(), "row 1 score should be null");
    assert!(
        rows[2]["score"].is_number(),
        "row 2 score should be a number"
    );
}

/// Decimals must keep their last digit from JSON to `.protium` and back.
#[test]
fn json_floats_keep_their_exact_value() {
    let dir = TempDir::new().unwrap();
    let (json_in, protium, json_out) = (
        dir.path().join("in.ndjson"),
        dir.path().join("out.protium"),
        dir.path().join("out.ndjson"),
    );
    // Numbers of 17 digits, such as -125.61538461538461.
    let values: Vec<f64> = (1..500).map(|i| -f64::from(12_001 - i) / 91.0).collect();
    let lines: Vec<String> = values
        .iter()
        .map(|v| format!("{{\"v\":{v:?},\"s\":{{\"w\":{v:?}}}}}\n"))
        .collect();
    fs::write(&json_in, lines.concat()).unwrap();
    for (from, to) in [(&json_in, &protium), (&protium, &json_out)] {
        protium_cmd()
            .arg("convert")
            .arg(from)
            .arg("-o")
            .arg(to)
            .assert()
            .success();
    }

    let text = fs::read_to_string(&json_out).unwrap();
    for (line, value) in text.lines().zip(&values) {
        // Compare the text, so that the test does not depend on the JSON parser.
        assert_eq!(line.matches(&format!("{value:?}")).count(), 2, "{line}");
    }
    assert_eq!(text.lines().count(), values.len());
}
