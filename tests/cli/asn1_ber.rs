/// Bytes from hex digits. `80(ABCD)` puts the length of the content before it.
fn hex(text: &str) -> Vec<u8> {
    let mut open = vec![Vec::new()];
    let mut high = None;
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        match c {
            '(' => open.push(Vec::new()),
            ')' => {
                let content = open.pop().unwrap();
                let outer = open.last_mut().unwrap();
                outer.push(u8::try_from(content.len()).unwrap());
                outer.extend(content);
            }
            digit => {
                let digit = u8::try_from(digit.to_digit(16).unwrap()).unwrap();
                match high.take() {
                    None => high = Some(digit),
                    Some(high) => open.last_mut().unwrap().push(high << 4 | digit),
                }
            }
        }
    }
    assert!(open.len() == 1 && high.is_none(), "{text}");
    open.remove(0)
}

const RECORDS: &str = "T ::= CHOICE { data [78] Data, voice [79] Voice }
    Data ::= SET {
        id        [0] OCTET STRING,
        address   [1] Address OPTIONAL,
        volumes   [2] SEQUENCE OF Volume OPTIONAL,
        seconds   [3] INTEGER,
        failed    [4] NULL OPTIONAL
    }
    Address ::= CHOICE { v4 [0] OCTET STRING, text [1] IA5String }
    Volume ::= SEQUENCE { up [0] INTEGER, down [1] INTEGER DEFAULT 0 }
    Voice ::= SEQUENCE { number [0] UTF8String, ... }";

/// A data record with every component, a voice record, and a short data record.
const FILE: &str = "
    BF4E( 80(ABCD) A1(80(0A000001)) A2(30(80(05)) 30(80(07) 81(02))) 83(64) )
    BF4F( 80(3432) )
    BF4E( 80(FF) 83(FF7F) )";

fn file() -> Vec<u8> {
    hex(FILE)
}

mod cli {
    use super::{RECORDS, file, hex};
    use assert_cmd::Command;
    use predicates::prelude::PredicateBooleanExt;
    use predicates::str::contains;
    use protium::{DataType, LogicalType, Schema, TimeUnit};
    use serde_json::Value;

    fn protium(dir: &tempfile::TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
        Command::cargo_bin("protium")
            .unwrap()
            .current_dir(dir)
            .args(args)
            .assert()
    }

    #[test]
    fn convert_reads_ber() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("M DEFINITIONS IMPLICIT TAGS ::= BEGIN {RECORDS} END");
        std::fs::write(dir.path().join("m.asn"), text).unwrap();
        std::fs::write(dir.path().join("in.ber"), file()).unwrap();
        let mut unknown = file();
        unknown.extend(hex("BF5000"));
        std::fs::write(dir.path().join("unknown.dat"), unknown).unwrap();
        std::fs::write(dir.path().join("empty.der"), "").unwrap();

        let lines = |name: &str| {
            protium(&dir, &["convert", name, "-o", "out.json"]).success();
            std::fs::read_to_string(dir.path().join("out.json")).unwrap()
        };
        let read = ["convert", "in.ber", "-o", "out.protium", "--asn1", "m.asn"];
        protium(&dir, &read)
            .success()
            .stderr(contains("converting the type T"));
        let rows = lines("out.protium");
        assert_eq!(rows.lines().count(), 3);
        assert!(rows.contains(r#""voice":{"number":"42"}"#), "{rows}");
        for more in [["--stripe-rows", "2"], ["--type", "T"]] {
            protium(&dir, &[&read[..], &more[..]].concat()).success();
            assert_eq!(lines("out.protium"), rows);
        }
        protium(&dir, &[&read[..], &["--optimize"]].concat()).success();
        assert_eq!(lines("out.protium"), rows);

        // With a schema that was made before.
        protium(&dir, &["infer-schema", "m.asn", "--out", "s.json"]).success();
        protium(&dir, &[&read[..], &["--schema", "s.json"]].concat()).success();
        assert_eq!(lines("out.protium"), rows);

        let read = ["convert", "unknown.dat", "--from", "ber", "-o", "u.protium"];
        let read = [&read[..], &["--asn1", "m.asn"]].concat();
        protium(&dir, &read)
            .failure()
            .stderr(contains("record 4").and(contains("tag [80]")));
        assert!(!dir.path().join("u.protium").exists());
        protium(&dir, &[&read[..], &["--skip-unknown"]].concat())
            .success()
            .stderr(contains("T [80] (1 times)"));
        assert_eq!(lines("u.protium"), rows);

        let empty = ["convert", "empty.der", "-o", "e.protium", "--asn1", "m.asn"];
        protium(&dir, &empty).success();
        assert_eq!(lines("e.protium"), "");
    }

    /// As with other formats, at every depth.
    #[test]
    fn components_that_the_schema_does_not_have_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let infer = |name: &str, id: &str, a: &str, p: &str| {
            let text = format!(
                "M DEFINITIONS IMPLICIT TAGS ::= BEGIN
                 T ::= SEQUENCE {{ {id} who [1] SEQUENCE {{ {a} b [1] INTEGER }},
                     items [2] SEQUENCE OF Item, pick [3] CHOICE {{ x [0] Item, y [1] NULL }} }}
                 Item ::= SEQUENCE {{ {p} q [1] INTEGER }}
                 END"
            );
            let asn1 = format!("{name}.asn");
            std::fs::write(dir.path().join(&asn1), text).unwrap();
            let schema = format!("{name}.json");
            protium(&dir, &["infer-schema", &asn1, "--out", &schema]).success();
        };
        let (a, p) = ("a [0] INTEGER,", "p [0] INTEGER,");
        infer("all", "id [0] INTEGER,", a, p);
        infer("columns", "", a, p);
        infer("fields", "", "", "");
        let item = "80(03) 81(04)";
        let record = format!("30(80(05) A1(80(01) 81(02)) A2(30({item})) A3(A0({item})))");
        std::fs::write(dir.path().join("in.ber"), hex(&record)).unwrap();

        for (schema, names, row) in [
            (
                "columns.json",
                "id",
                r#"{"who":{"a":1,"b":2},"items":[{"p":3,"q":4}],"pick":{"x":{"p":3,"q":4}}}"#,
            ),
            (
                "fields.json",
                "id, who.a, items.p, pick.x.p",
                r#"{"who":{"b":2},"items":[{"q":4}],"pick":{"x":{"q":4}}}"#,
            ),
        ] {
            let args = ["convert", "in.ber", "-o", "o.protium", "--asn1", "all.asn"];
            let args = [&args[..], &["--schema", schema]].concat();
            let left_out = format!("because the schema does not have them: {names}\n");
            protium(&dir, &args).success().stderr(contains(left_out));
            protium(&dir, &["convert", "o.protium", "-o", "o.json"]).success();
            let json = std::fs::read_to_string(dir.path().join("o.json")).unwrap();
            let [json, row] = [&json, row].map(|v| serde_json::from_str::<Value>(v).unwrap());
            assert_eq!(json, row);

            std::fs::remove_file(dir.path().join("o.protium")).unwrap();
            let left_out = format!("columns that the schema does not have: {names}\n");
            protium(&dir, &[&args[..], &["--strict-schema"]].concat())
                .failure()
                .stderr(contains(left_out));
            assert!(!dir.path().join("o.protium").exists());
        }
    }

    /// The modules say I64 and seconds.
    #[test]
    fn values_get_the_types_of_the_schema() {
        let dir = tempfile::tempdir().unwrap();
        let text = "M DEFINITIONS IMPLICIT TAGS ::= BEGIN
            T ::= SEQUENCE { start [0] TimeStamp, n [1] INTEGER }
            TimeStamp ::= OCTET STRING (SIZE(9))
            END";
        std::fs::write(dir.path().join("m.asn"), text).unwrap();
        let record = "30(80(240501123456 2B0200) 81(7F))";
        std::fs::write(dir.path().join("in.ber"), hex(record)).unwrap();
        let more = format!("{record} 30(80(240501123456 2B0200) 81(0080))");
        std::fs::write(dir.path().join("large.ber"), hex(&more)).unwrap();
        protium(&dir, &["infer-schema", "m.asn", "--out", "s.json"]).success();
        let schema = std::fs::read_to_string(dir.path().join("s.json")).unwrap();
        let mut schema: Schema = serde_json::from_str(&schema).unwrap();
        let read = |input, schema: &Schema| {
            let schema = serde_json::to_string(schema).unwrap();
            std::fs::write(dir.path().join("s.json"), schema).unwrap();
            let args = ["convert", input, "-o", "o.protium", "--asn1", "m.asn"];
            protium(&dir, &[&args[..], &["--schema", "s.json"]].concat())
        };

        let unit = TimeUnit::Millis;
        let timezone = Some("UTC".into());
        schema.columns[0].logical_type = LogicalType::Datetime { unit, timezone };
        read("in.ber", &schema).success();
        protium(&dir, &["convert", "o.protium", "-o", "o.csv"]).success();
        let csv = std::fs::read_to_string(dir.path().join("o.csv")).unwrap();
        let expected = "start,start_offset,n\n2024-05-01T10:34:56Z,120,127\n";
        assert_eq!(csv, expected);

        let data_type = DataType::I8;
        schema.columns[2].logical_type = LogicalType::Primitive { data_type };
        read("in.ber", &schema).success();
        read("large.ber", &schema).failure().stderr(contains(
            "column 'n' does not fit its type I8: row 2 has 128",
        ));
    }

    #[test]
    fn convert_splits_kinds_of_records() {
        let dir = tempfile::tempdir().unwrap();
        let text = "M DEFINITIONS IMPLICIT TAGS ::= BEGIN
            T ::= CHOICE { call [0] Call, text [1] IA5String, other [2] Call }
            Call ::= SEQUENCE { id [0] INTEGER, to [1] IA5String OPTIONAL }
            END";
        std::fs::write(dir.path().join("m.asn"), text).unwrap();
        let input: Vec<u8> = (0..5)
            .flat_map(|i| hex(&format!("A0(80(0{i}) 81(41)) 81(4{i})")))
            .collect();
        std::fs::write(dir.path().join("in.ber"), &input).unwrap();
        std::fs::write(dir.path().join("empty.ber"), "").unwrap();
        std::fs::write(dir.path().join("cut.ber"), &input[..input.len() - 1]).unwrap();
        let files = || {
            let mut names: Vec<String> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.contains(".protium"))
                .collect();
            names.sort();
            names.join(" ")
        };
        let split = |input: &str, more: &[&str]| {
            let args = [
                "convert",
                input,
                "-o",
                "o.protium",
                "--asn1",
                "m.asn",
                "--split",
            ];
            protium(&dir, &[&args[..], more].concat())
        };

        // Nothing is left behind after an error.
        for more in [&[][..], &["--stripe-rows", "2", "--catalog", "catalog"]] {
            split("cut.ber", more)
                .failure()
                .stderr(contains("record 10"));
            assert!(!dir.path().join("catalog").exists());
        }
        split("in.ber", &["--bloom", "nope"])
            .failure()
            .stderr(contains("nope"));
        split("in.ber", &["--type", "Call"])
            .failure()
            .stderr(contains("CHOICE"));
        split("empty.ber", &[])
            .success()
            .stderr(contains("no records"));
        assert_eq!(files(), "");

        for more in [
            &[][..],
            &["--stripe-rows", "2", "--bloom", "to"],
            &["--optimize"],
            &["--catalog", "catalog"],
        ] {
            split("in.ber", more).success().stderr(
                contains("o.call.protium' (5 rows)").and(contains("o.text.protium' (5 rows)")),
            );
            assert_eq!(files(), "o.call.protium o.text.protium");
            for (name, column) in [("call", "id"), ("text", "text")] {
                let input = format!("o.{name}.protium");
                let mut args = vec!["convert", input.as_str(), "-o", "out.csv"];
                if more.contains(&"--catalog") {
                    args.extend(more);
                }
                protium(&dir, &args).success();
                let csv = std::fs::read_to_string(dir.path().join("out.csv")).unwrap();
                let expected = match column {
                    "id" => "id,to\n0,A\n1,A\n2,A\n3,A\n4,A\n",
                    _ => "text\n@\nA\nB\nC\nD\n",
                };
                assert_eq!(csv, expected, "{more:?}");
            }
        }
    }

    /// In Parquet, a union is a struct in which one field is not null.
    #[test]
    fn choices_with_an_extension_mark_become_parquet() {
        use serde_json::{Value, json};
        fn without_nulls(value: Value) -> Value {
            match value {
                Value::Object(fields) => fields
                    .into_iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(name, value)| (name, without_nulls(value)))
                    .collect(),
                Value::Array(items) => items.into_iter().map(without_nulls).collect(),
                other => other,
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let text = "M DEFINITIONS IMPLICIT TAGS ::= BEGIN
            T ::= CHOICE { call [0] Call, ..., cell [1] INTEGER, more [2] Call }
            Call ::= SEQUENCE { id [0] INTEGER, ..., to [1] Address, all [2] SEQUENCE OF Address }
            Address ::= CHOICE { number [0] IA5String, ..., port [1] INTEGER, own [2] NULL }
            END";
        std::fs::write(dir.path().join("m.asn"), text).unwrap();
        let call = "A2(80(01) A1(81(05)) A2(82() 81(06) 80(41)))";
        let input = format!("81(07) {call} A0(80(02)) A0(80(03) A1(82()))");
        std::fs::write(dir.path().join("in.ber"), hex(&input)).unwrap();
        let read = ["convert", "in.ber", "-o", "o.protium", "--asn1", "m.asn"];
        protium(&dir, &read).success();
        protium(&dir, &[&read[..], &["--split"]].concat()).success();

        let rows = |name: &str| -> Vec<Value> {
            protium(&dir, &["convert", name, "-o", "rows.json"]).success();
            let text = std::fs::read_to_string(dir.path().join("rows.json")).unwrap();
            let rows = text.lines().map(|row| serde_json::from_str(row).unwrap());
            rows.map(without_nulls).collect()
        };
        let call = json!({"id": 1, "to": {"port": 5},
            "all": [{"own": true}, {"port": 6}, {"number": "A"}]});
        let others = [json!({"id": 2}), json!({"id": 3, "to": {"own": true}})];
        for (name, expected) in [
            ("o.cell.protium", vec![json!({"cell": 7})]),
            ("o.more.protium", vec![call.clone()]),
            ("o.call.protium", others.to_vec()),
            (
                "o.protium",
                vec![
                    json!({"T": {"cell": 7}}),
                    json!({"T": {"more": call}}),
                    json!({"T": {"call": others[0]}}),
                    json!({"T": {"call": others[1]}}),
                ],
            ),
        ] {
            assert_eq!(rows(name), expected);
            protium(&dir, &["convert", name, "-o", "o.parquet"]).success();
            protium(&dir, &["convert", "o.parquet", "-o", "back.protium"]).success();
            assert_eq!(rows("back.protium"), expected);
        }
    }

    #[test]
    fn convert_explains_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("in.ber"), file()).unwrap();
        std::fs::write(dir.path().join("in.csv"), "a\n1\n").unwrap();
        for (args, reason) in [
            (&["convert", "in.ber", "-o", "o.protium"][..], "--asn1"),
            (&["optimize-schema", "in.ber"], "--asn1"),
            (
                &["convert", "in.csv", "-o", "o.protium", "--type", "T"],
                "only for BER",
            ),
        ] {
            protium(&dir, args).failure().stderr(contains(reason));
        }
        protium(&dir, &["convert", "in.csv", "-o", "o.protium"]).success();
        protium(&dir, &["convert", "o.protium", "-o", "o.ber"])
            .failure()
            .stderr(contains("writing BER is not supported"));
    }
}
