//! Integration tests for the `protium` binary.
//!
//! Uses [`assert_cmd`] to invoke the binary and check stdout / stderr / exit codes.
//! All tests use deterministic synthetic data written to temporary files.

use std::fs;
use std::io::{Cursor, Write, pipe};
use std::path::PathBuf;
use std::process::Stdio;

use assert_cmd::Command;
use predicates::prelude::*;
use protium::{CoderRegistry, ProtiumReader};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convenience: get an `assert_cmd::Command` for the `protium` binary.
fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

/// Write a synthetic CSV file with three columns: id (i64), value (f64), label (utf8).
fn write_test_csv(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("test.csv");
    let mut f = fs::File::create(&path).unwrap();
    writeln!(f, "id,value,label").unwrap();
    for i in 0..100u64 {
        writeln!(f, "{},{:.2},item_{}", i, i as f64 * 1.5, i % 10).unwrap();
    }
    path
}

/// Write a synthetic JSON (array of objects) file.
fn write_test_json(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("test.json");
    let mut records = Vec::new();
    for i in 0..50u64 {
        records.push(format!(r#"{{"id":{},"score":{:.1}}}"#, i, i as f64 * 2.0));
    }
    let content = format!("[{}]", records.join(","));
    fs::write(&path, content).unwrap();
    path
}

// ---------------------------------------------------------------------------
// infer-schema: stdout
// ---------------------------------------------------------------------------

#[test]
fn infer_schema_csv_stdout() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("infer-schema").arg(&csv);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("\"columns\""))
        .stdout(predicate::str::contains("\"id\""))
        .stdout(predicate::str::contains("\"value\""))
        .stdout(predicate::str::contains("\"label\""));
}

// ---------------------------------------------------------------------------
// infer-schema: write to file
// ---------------------------------------------------------------------------

#[test]
fn infer_schema_csv_to_file() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let out = dir.path().join("schema.json");

    let mut cmd = protium_cmd();
    cmd.arg("infer-schema").arg(&csv).arg("--out").arg(&out);
    cmd.assert().success();

    assert!(out.exists(), "schema file was not created");
    let content = fs::read_to_string(&out).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert!(
        parsed.get("columns").is_some(),
        "schema JSON missing 'columns' key"
    );
}

// ---------------------------------------------------------------------------
// convert: infer schema + round-trip read back
// ---------------------------------------------------------------------------

#[test]
fn convert_csv_inferred_schema_roundtrip() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let protium = dir.path().join("out.protium");

    // Convert without explicit schema (infer).
    let mut cmd = protium_cmd();
    cmd.arg("convert").arg(&csv).arg("-o").arg(&protium);
    cmd.assert().success();

    assert!(protium.exists(), ".protium file was not created");
    assert!(
        protium.metadata().unwrap().len() > 0,
        ".protium file is empty"
    );

    // Verify the file can be read back cleanly.
    let mut vcmd = protium_cmd();
    vcmd.arg("verify").arg(&protium);
    vcmd.assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// convert: explicit schema file
// ---------------------------------------------------------------------------

#[test]
fn convert_csv_explicit_schema_roundtrip() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let schema_path = dir.path().join("schema.json");
    let protium = dir.path().join("explicit.protium");

    // First, infer a schema and save it.
    let mut cmd1 = protium_cmd();
    cmd1.arg("infer-schema")
        .arg(&csv)
        .arg("--out")
        .arg(&schema_path);
    cmd1.assert().success();

    // Then convert using the explicit schema.
    let mut cmd2 = protium_cmd();
    cmd2.arg("convert")
        .arg(&csv)
        .arg("--schema")
        .arg(&schema_path)
        .arg("-o")
        .arg(&protium);
    cmd2.assert().success();

    assert!(protium.exists(), ".protium file was not created");

    let mut vcmd = protium_cmd();
    vcmd.arg("verify").arg(&protium);
    vcmd.assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// optimize-schema: produces parseable JSON
// ---------------------------------------------------------------------------

#[test]
fn optimize_schema_csv_stdout() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("optimize-schema").arg(&csv);
    let output = cmd.assert().success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("optimize-schema output is not valid JSON");
    assert!(parsed.get("columns").is_some());
}

// ---------------------------------------------------------------------------
// optimize-schema: write to file
// ---------------------------------------------------------------------------

#[test]
fn optimize_schema_csv_to_file() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let out = dir.path().join("opt_schema.json");

    let mut cmd = protium_cmd();
    cmd.arg("optimize-schema").arg(&csv).arg("--out").arg(&out);
    cmd.assert().success();

    assert!(out.exists());
    let content = fs::read_to_string(&out).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert!(parsed.get("columns").is_some());
}

// ---------------------------------------------------------------------------
// compare: markdown table with at least 3 rows
// ---------------------------------------------------------------------------

#[test]
fn compare_csv_default_codecs() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("compare").arg(&csv);
    let output = cmd.assert().success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    // Should have a markdown table header
    assert!(stdout.contains("Codec"), "missing header row");
    // Should have at least 3 data rows (zstd, lz4, snappy)
    let data_rows: Vec<_> = stdout
        .lines()
        .filter(|l| l.starts_with('|') && !l.contains("Codec") && !l.contains("---"))
        .collect();
    assert!(
        data_rows.len() >= 3,
        "expected ≥3 data rows, got {}: {}",
        data_rows.len(),
        stdout
    );
}

// ---------------------------------------------------------------------------
// compare: custom codec list
// ---------------------------------------------------------------------------

#[test]
fn compare_csv_custom_codecs() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("compare")
        .arg(&csv)
        .arg("--codecs")
        .arg("zstd, snappy");
    let output = cmd.assert().success();

    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    let data_rows: Vec<_> = stdout
        .lines()
        .filter(|l| l.starts_with('|') && !l.contains("Codec") && !l.contains("---"))
        .collect();
    assert_eq!(data_rows.len(), 2, "expected exactly 2 data rows");
    assert!(stdout.contains("zstd"), "missing zstd row");
    assert!(stdout.contains("snappy"), "missing snappy row");
}

/// The input does not exist, so an error about it would come first otherwise.
#[test]
fn compare_refuses_unknown_codecs_before_it_reads_the_input() {
    let dir = TempDir::new().unwrap();
    for codecs in ["foo", "zstd,ZSTD", "zstd,", "pcodec"] {
        let args = format!("compare missing.csv --codecs {codecs}");
        let out = protium_in(&dir, &args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{codecs}: {out:?}");
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(!error.contains("missing.csv"), "{codecs}: {error}");
        let unknown = codecs.trim_start_matches("zstd,");
        for part in ["zstd", "lz4", "snappy", &format!("'{unknown}'")] {
            assert!(error.contains(part), "{part} is missing in {error}");
        }
    }
}

// ---------------------------------------------------------------------------
// verify: success on a valid file
// ---------------------------------------------------------------------------

#[test]
fn verify_valid_protium_file() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let protium = dir.path().join("verify_test.protium");

    // Create a valid .protium file.
    let mut cmd = protium_cmd();
    cmd.arg("convert").arg(&csv).arg("-o").arg(&protium);
    cmd.assert().success();

    let mut vcmd = protium_cmd();
    vcmd.arg("verify").arg(&protium);
    vcmd.assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// Error cases
// ---------------------------------------------------------------------------

/// Missing input file → non-zero exit, error message mentions the path.
#[test]
fn error_missing_input_file() {
    let mut cmd = protium_cmd();
    cmd.arg("infer-schema").arg("/nonexistent/path/missing.csv");
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

/// Invalid schema JSON in --schema flag → non-zero exit with error.
#[test]
fn error_invalid_schema_json() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);
    let bad_schema = dir.path().join("bad.json");
    fs::write(&bad_schema, b"{ not valid json !!!").unwrap();
    let protium = dir.path().join("out.protium");

    let mut cmd = protium_cmd();
    cmd.arg("convert")
        .arg(&csv)
        .arg("--schema")
        .arg(&bad_schema)
        .arg("-o")
        .arg(&protium);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

/// Unknown subcommand → non-zero exit.
#[test]
fn error_unknown_subcommand() {
    let mut cmd = protium_cmd();
    cmd.arg("frobnicate");
    cmd.assert().failure();
}

/// Missing required -o flag for convert → non-zero exit.
#[test]
fn error_convert_missing_output() {
    let dir = TempDir::new().unwrap();
    let csv = write_test_csv(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("convert").arg(&csv);
    // No -o → clap should reject it
    cmd.assert().failure();
}

// ---------------------------------------------------------------------------
// JSON input
// ---------------------------------------------------------------------------

#[test]
fn infer_schema_json_stdout() {
    let dir = TempDir::new().unwrap();
    let json = write_test_json(&dir);

    let mut cmd = protium_cmd();
    cmd.arg("infer-schema").arg(&json);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("\"columns\""));
}

#[test]
fn convert_json_roundtrip() {
    let dir = TempDir::new().unwrap();
    let json = write_test_json(&dir);
    let protium = dir.path().join("json_out.protium");

    let mut cmd = protium_cmd();
    cmd.arg("convert").arg(&json).arg("-o").arg(&protium);
    cmd.assert().success();

    assert!(protium.exists());

    let mut vcmd = protium_cmd();
    vcmd.arg("verify").arg(&protium);
    vcmd.assert()
        .success()
        .stdout(predicate::str::contains("OK"));
}

// ---------------------------------------------------------------------------
// Standard output and standard error that nobody reads
// ---------------------------------------------------------------------------

/// The program in the directory `dir`, with arguments that have no spaces.
fn protium_in(dir: &TempDir, args: &str) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_protium"));
    command.current_dir(dir.path()).args(args.split(' '));
    command
}

/// The end of a pipe that a program writes to, after the one that reads it has ended, as
/// `head` does when it has its lines.
fn closed_pipe() -> Stdio {
    let (_, writer) = pipe().unwrap();
    writer.into()
}

/// `dir` with `test.csv`, `test.protium`, `empty.protium`, which has no rows, and `catalog`.
fn write_files_for_all_commands(dir: &TempDir) {
    write_test_csv(dir);
    fs::write(dir.path().join("empty.csv"), "id,value\n").unwrap();
    for args in [
        "convert empty.csv -o empty.protium",
        "convert test.csv -o test.protium --catalog catalog",
        "convert test.csv -o test.protium",
    ] {
        let out = protium_in(dir, args).output().unwrap();
        assert!(out.status.success(), "{args}: {out:?}");
    }
}

/// Every command that prints to standard output, for the files of
/// [`write_files_for_all_commands`].
const PRINTING_COMMANDS: [&str; 10] = [
    "infer-schema test.csv",
    "optimize-schema test.csv",
    "compare test.csv",
    "stats test.protium",
    "stats test.protium --json",
    "stats empty.protium",
    "stats empty.protium --json",
    "verify test.protium",
    "catalog list catalog",
    "catalog verify catalog",
];

#[test]
fn commands_end_quietly_when_nobody_reads_their_output() {
    let dir = TempDir::new().unwrap();
    write_files_for_all_commands(&dir);
    for args in PRINTING_COMMANDS {
        let out = protium_in(&dir, args).stdout(closed_pipe()).output();
        let out = out.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args}");
        assert_eq!(out.status.code(), Some(0), "{args}");
    }
}

/// A full disk is not a reader that has ended.
#[cfg(target_os = "linux")]
#[test]
fn commands_fail_when_their_output_cannot_be_written() {
    let dir = TempDir::new().unwrap();
    write_files_for_all_commands(&dir);
    for args in PRINTING_COMMANDS {
        let full = fs::File::create("/dev/full").unwrap();
        let out = protium_in(&dir, args).stdout(full).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "error: writing to standard output: No space left on device (os error 28)\n",
            "{args}"
        );
        assert_eq!(out.status.code(), Some(1), "{args}");
    }
}

/// The file that a command was told to write is incomplete then.
#[test]
fn a_closed_pipe_as_the_output_file_is_an_error() {
    let dir = TempDir::new().unwrap();
    write_files_for_all_commands(&dir);
    for args in [
        "convert test.protium --to csv -o /dev/stdout",
        "convert test.csv --to protium -o /dev/stdout",
    ] {
        let out = protium_in(&dir, args).stdout(closed_pipe()).output();
        let out = out.unwrap();
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(message.contains("Broken pipe"), "{args}: {message}");
        assert_eq!(out.status.code(), Some(1), "{args}");
    }
}

/// `2>&1 | head` ends after some notes, but the files are still needed.
#[test]
fn files_are_written_when_nobody_reads_the_notes() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("numbers.csv"), "id\n1\n").unwrap();
    fs::write(dir.path().join("texts.csv"), "id\none\n").unwrap();
    // A warning says that the column is text now, before the file is written.
    for args in [
        "infer-schema numbers.csv --out schema.json",
        "convert texts.csv --schema schema.json -o texts.protium",
    ] {
        let status = protium_in(&dir, args).stderr(closed_pipe()).status();
        assert_eq!(status.unwrap().code(), Some(0), "{args}");
    }
    assert!(dir.path().join("texts.protium").exists());

    // The exit code of an error does not need its message.
    let mut verify = protium_in(&dir, "verify texts.csv");
    let status = verify.stderr(closed_pipe()).status().unwrap();
    assert_eq!(status.code(), Some(1));
}

// ---------------------------------------------------------------------------
// verify
// ---------------------------------------------------------------------------

/// Also the statistics, which nothing needs to read the columns.
#[test]
fn verify_notices_every_changed_byte_of_the_metadata() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("x.csv"), "id,name\n1,a\n2,b\n").unwrap();
    let convert = protium_in(&dir, "convert x.csv -o x.protium")
        .output()
        .unwrap();
    assert!(convert.status.success());
    let path = dir.path().join("x.protium");
    let file = fs::read(&path).unwrap();
    let reader = ProtiumReader::new(Cursor::new(&file), &CoderRegistry::default()).unwrap();
    let (header, body, _) = reader.region_sizes();
    for at in (header + body) as usize..file.len() {
        let mut changed = file.clone();
        changed[at] ^= 1 << (at % 8);
        fs::write(&path, changed).unwrap();
        let out = protium_in(&dir, "verify x.protium").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "byte {at}: {out:?}");
        assert!(out.stdout.is_empty(), "byte {at}: {out:?}");
        assert!(!out.stderr.is_empty(), "byte {at}: {out:?}");
    }
}

#[test]
fn messages_say_what_is_wrong_with_a_file() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("x.csv"), "id,name\n1,a\n2,b\n").unwrap();
    let convert = protium_in(&dir, "convert x.csv -o x.protium").output();
    assert!(convert.unwrap().status.success());
    let path = dir.path().join("x.protium");
    let file = fs::read(&path).unwrap();
    let reader = ProtiumReader::new(Cursor::new(&file), &CoderRegistry::default()).unwrap();
    let mut damaged = file.clone();
    damaged[reader.region_sizes().0 as usize] ^= 1;
    let verify = |path: &str, input: Stdio| {
        let mut command = protium_in(&dir, &format!("verify {path}"));
        let out = command.stdin(input).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stderr).unwrap()
    };
    for (bytes, message) in [
        (&file[..0], "the file is empty"),
        (&file[..5], "not a Protium file: it has only 5 bytes"),
        (b"id,name\n1,a\n", "not a Protium file: bad magic"),
        (
            &file[..file.len() - 9],
            "end of the file is missing or damaged",
        ),
        (
            &damaged,
            "column 'id': stripe 0 leaf 'values' CRC32C mismatch",
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        let error = verify("x.protium", Stdio::null());
        assert!(error.contains(message), "{error}");
    }
    let error = verify(".", Stdio::null());
    assert!(error.contains("Is a directory"), "{error}");
    let (empty, _) = pipe().unwrap();
    let error = verify("/dev/stdin", empty.into());
    assert!(error.contains("a pipe cannot be read"), "{error}");
}
