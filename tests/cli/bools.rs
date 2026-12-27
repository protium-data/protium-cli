mod convert {
    use std::path::Path;

    use assert_cmd::Command;
    use tempfile::TempDir;

    fn convert(from: &Path, to: &Path) {
        Command::cargo_bin("protium")
            .unwrap()
            .arg("convert")
            .arg(from)
            .arg("-o")
            .arg(to)
            .assert()
            .success();
    }

    /// Convert to each format in turn and back to `.protium`, and return the final JSON.
    fn through(json: &str, formats: &[&str]) -> Vec<serde_json::Value> {
        let dir = TempDir::new().unwrap();
        let path = |name: &str| dir.path().join(name);
        std::fs::write(path("0.json"), json).unwrap();
        convert(&path("0.json"), &path("0.protium"));
        for (i, format) in formats.iter().enumerate() {
            let other = path(&format!("{i}.{format}"));
            convert(&path(&format!("{i}.protium")), &other);
            convert(&other, &path(&format!("{}.protium", i + 1)));
        }
        convert(
            &path(&format!("{}.protium", formats.len())),
            &path("out.json"),
        );
        parse(&std::fs::read_to_string(path("out.json")).unwrap())
    }

    fn parse(ndjson: &str) -> Vec<serde_json::Value> {
        ndjson
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn json_and_avro_keep_booleans() {
        let json = r#"{"flag":true,"maybe":null,"list":[true,false],"in":{"b":false},"n":1}
{"flag":false,"maybe":true,"list":[],"in":{"b":true},"n":0}
{"flag":true,"maybe":false,"list":[false],"in":{"b":true},"n":300}
"#;
        assert_eq!(through(json, &[]), parse(json));
        assert_eq!(through(json, &["avro"]), parse(json));
    }

    #[test]
    fn parquet_keeps_booleans() {
        let json = r#"{"flag":true,"maybe":null}
{"flag":false,"maybe":true}
{"flag":true,"maybe":false}
"#;
        assert_eq!(through(json, &["parquet", "avro"]), parse(json));
    }

    /// Numbers go to the variant for integers, not to the one for booleans.
    #[test]
    fn mixed_types_find_their_variant() {
        let json = "{\"x\":true}\n{\"x\":300}\n{\"x\":\"a\"}\n";
        let expected =
            "{\"x\":{\"bool\":true}}\n{\"x\":{\"int\":300}}\n{\"x\":{\"string\":\"a\"}}\n";
        assert_eq!(through(json, &[]), parse(expected));
        assert_eq!(through(json, &["avro"]).len(), 3);
    }
}
