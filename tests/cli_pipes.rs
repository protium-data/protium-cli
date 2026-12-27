//! Inputs that can be read only once: pipes, and `/dev/stdin`.
#![cfg(feature = "cli")]

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use tempfile::TempDir;

/// More than a pipe holds.
const ROWS: usize = 5000;

/// Files with the same rows, with 64 bytes for each. A reader that loses its buffer loses
/// whole rows then, which gives no error.
fn inputs() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let rows = || (0..ROWS).map(|i| (i + 100_000, format!("text {i:>39}")));
    let csv: String = rows().map(|(a, b)| format!("{a},{b}\n")).collect();
    let json: Vec<String> = rows()
        .map(|(a, b)| format!(r#"{{"a":{a},"b":"{b}"}}"#))
        .collect();
    assert_eq!(json[0].len(), 63);
    let ber: Vec<u8> = (0..ROWS)
        .flat_map(|i| {
            let a = u32::try_from(i).unwrap().to_be_bytes();
            let text = [b'a' + a[3] % 26; 54];
            [&[0x30, 62, 0x80, 4][..], &a, &[0x81, 54], &text].concat()
        })
        .collect();
    assert_eq!(ber.len(), ROWS * 64);
    let asn1 = "M DEFINITIONS IMPLICIT TAGS ::= BEGIN
        T ::= CHOICE { r [UNIVERSAL 16] R, x [0] NULL }
        R ::= SEQUENCE { a [0] INTEGER, b [1] IA5String } END";
    fs::write(dir.path().join("d.csv"), format!("a,b\n{csv}")).unwrap();
    fs::write(dir.path().join("lines.json"), json.join("\n")).unwrap();
    let array = format!("\n [{}]\n", json.join(",\n"));
    fs::write(dir.path().join("array.json"), array).unwrap();
    fs::write(dir.path().join("d.ber"), ber).unwrap();
    fs::write(dir.path().join("m.asn"), asn1).unwrap();
    for args in [
        "infer-schema d.csv --out s.json",
        "infer-schema m.asn --type R --out ber.json",
    ] {
        protium(&dir, args).assert().success();
    }
    dir
}

fn protium(dir: &TempDir, args: &str) -> Command {
    let mut command = Command::cargo_bin("protium").unwrap();
    // Opening a named pipe that nobody writes to takes forever.
    command.timeout(Duration::from_secs(60));
    command.current_dir(dir).args(args.split(' '));
    command
}

fn mkfifo(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status();
    assert!(status.unwrap().success());
}

#[test]
fn pipes_give_all_rows() {
    let dir = inputs();
    for (input, args) in [
        ("d.csv", "--from csv --schema s.json"),
        ("lines.json", "--from json --schema s.json"),
        (
            "lines.json",
            "--from json --schema s.json --stripe-rows 999",
        ),
        ("lines.json", "--from json --schema s.json --strict-schema"),
        ("array.json", "--from json --schema s.json"),
        (
            "array.json",
            "--from json --schema s.json --stripe-rows 999",
        ),
        ("d.ber", "--from ber --asn1 m.asn --type R"),
        (
            "d.ber",
            "--from ber --asn1 m.asn --type R --schema ber.json",
        ),
        ("d.ber", "--from ber --asn1 m.asn --type T --split"),
        (
            "d.ber",
            "--from ber --asn1 m.asn --type T --split --optimize",
        ),
    ] {
        let convert = |input| format!("convert {input} -o o.protium {args}");
        let output = || {
            let name = match args.contains("--split") {
                true => "o.r.protium",
                false => "o.protium",
            };
            let bytes = fs::read(dir.path().join(name)).unwrap();
            fs::remove_file(dir.path().join(name)).unwrap();
            bytes
        };
        protium(&dir, &convert(input)).assert().success();
        let expected = output();
        let input = dir.path().join(input);

        let mut command = protium(&dir, &convert("/dev/stdin"));
        command.pipe_stdin(&input).unwrap().assert().success();
        assert!(output() == expected, "pipe: {input:?} {args}");

        let command = protium(&dir, &convert("/dev/stdin"));
        let result = std::process::Command::new(command.get_program())
            .args(command.get_args())
            .current_dir(&dir)
            .stdin(File::open(&input).unwrap())
            .output();
        assert!(result.unwrap().status.success());
        assert!(output() == expected, "file as stdin: {input:?} {args}");

        let pipe = dir.path().join("pipe");
        mkfifo(&pipe);
        let content = fs::read(input).unwrap();
        let writer = std::thread::spawn(move || fs::write(pipe, content));
        protium(&dir, &convert("pipe")).assert().success();
        writer.join().unwrap().unwrap();
        assert!(output() == expected, "named pipe: {args}");
        fs::remove_file(dir.path().join("pipe")).unwrap();
    }
}

/// Some programs write it before anything else.
#[test]
fn byte_order_marks_can_come_alone() {
    let dir = inputs();
    let pipe = dir.path().join("pipe");
    mkfifo(&pipe);
    let writer = std::thread::spawn(move || {
        let mut pipe = File::create(pipe)?;
        pipe.write_all("\u{feff}".as_bytes())?;
        std::thread::sleep(Duration::from_millis(200));
        pipe.write_all(b"a,b\n1,x\n")
    });
    let convert = "convert pipe --from csv -o o.protium --schema s.json";
    protium(&dir, convert).assert().success();
    writer.join().unwrap().unwrap();
    let export = "convert o.protium -o back.csv";
    protium(&dir, export).assert().success();
    let back = fs::read_to_string(dir.path().join("back.csv")).unwrap();
    assert_eq!(back, "a,b\n1,x\n");
}

#[test]
fn pipes_that_have_to_be_read_twice_are_an_error() {
    let dir = inputs();
    for name in ["p.csv", "p.json", "p.parquet", "p.avro", "p.ber"] {
        mkfifo(&dir.path().join(name));
    }
    let schema =
        "Make a schema first with infer-schema or optimize-schema and pass it with --schema";
    let file = "Save it to a file first";
    for (args, advice) in [
        ("convert p.csv -o o.protium", schema),
        ("convert p.csv -o o.protium --optimize", schema),
        ("convert p.json -o o.protium --catalog new", schema),
        ("convert p.json -o o.protium --optimize", schema),
        ("convert /dev/stdin --from csv -o o.protium", schema),
        ("convert /dev/stdin --from json -o o.protium", schema),
        ("convert p.parquet -o o.protium", file),
        ("convert p.parquet -o o.protium --schema s.json", file),
        ("convert p.avro -o o.protium", file),
        ("convert p.avro -o o.protium --schema s.json", file),
        (
            "convert p.ber -o o.protium --asn1 m.asn --type R --optimize",
            file,
        ),
        ("infer-schema p.parquet --out new", file),
        ("optimize-schema p.csv --out new", file),
        ("optimize-schema d.csv p.csv --out new", file),
        ("compare p.json", file),
    ] {
        protium(&dir, args)
            .write_stdin("a,b\n1,x\n")
            .assert()
            .failure()
            .stderr(contains("can be read only once").and(contains(advice)));
        for name in ["o.protium", "new"] {
            assert!(!dir.path().join(name).exists(), "{args}");
        }
    }
}

/// On Linux, everybody who opens `/dev/stdin` reads an ordinary file from its start.
#[test]
fn files_as_standard_input_can_be_read_twice_on_linux() {
    let dir = inputs();
    for args in ["convert d.csv -o d.protium", "convert d.protium -o d.avro"] {
        protium(&dir, args).assert().success();
    }
    for (input, args) in [
        ("d.csv", "--from csv"),
        ("d.csv", "--from csv --optimize"),
        ("lines.json", "--from json"),
        ("d.avro", "--from avro"),
        ("d.ber", "--from ber --asn1 m.asn --type R --optimize"),
    ] {
        let convert = |input| format!("convert {input} -o o.protium {args}");
        protium(&dir, &convert(input)).assert().success();
        let expected = fs::read(dir.path().join("o.protium")).unwrap();
        let command = protium(&dir, &convert("/dev/stdin"));
        let result = std::process::Command::new(command.get_program())
            .args(command.get_args())
            .current_dir(&dir)
            .stdin(File::open(dir.path().join(input)).unwrap())
            .output()
            .unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        if cfg!(target_os = "macos") {
            assert!(error.contains("can be read only once"), "{args}: {error}");
        } else {
            assert!(result.status.success(), "{args}: {error}");
            let got = fs::read(dir.path().join("o.protium")).unwrap();
            assert!(got == expected, "{args}");
        }
    }
}

/// To change the types of a schema, the values are read again.
#[test]
fn values_from_pipes_must_fit_the_schema() {
    let dir = inputs();
    for (format, input, value) in [
        ("csv", "a,b\n1,x\n2.5,y\n", "\"2.5\""),
        ("json", r#"{"a":1,"b":"x"} {"a":2.5,"b":"y"}"#, "2.5"),
    ] {
        let input = input.replace("} ", "}\n");
        let error = format!("column 'a' does not fit its type I64: row 2 has {value}");
        let reason = "cannot be changed, because '/dev/stdin' can be read only once";
        for output in ["o.protium", "/dev/stdout"] {
            let args = format!(
                "convert /dev/stdin --from {format} -o {output} --to protium --schema s.json"
            );
            let run = |args: &str| protium(&dir, args).write_stdin(input.clone()).assert();
            run(&args)
                .failure()
                .stderr(contains(&error).and(contains(reason)));
            run(&format!("{args} --strict-schema"))
                .failure()
                .stderr(contains(&error).and(contains(reason).not()));
            assert!(!dir.path().join("o.protium").exists());
        }
    }
}
