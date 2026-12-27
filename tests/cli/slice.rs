//! Integration tests for `protium slice` (column projection into a new file).
//!
//! Uses [`assert_cmd`] to invoke the binary; writes a deterministic `.protium`
//! source file, slices a column subset, and checks the output.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_cmd::assert::Assert;
use predicates::prelude::*;
use protium::{
    CoderRegistry, CoderSpec, ColumnData, ColumnSpec, DataType, LogicalColumn, ProtiumReader,
    ProtiumWriter, Schema,
};
use tempfile::TempDir;

fn protium_cmd() -> Command {
    Command::cargo_bin("protium").expect("protium binary not found")
}

fn slice(input: &Path, output: &Path, columns: &str) -> Assert {
    let mut command = protium_cmd();
    command.arg("slice").arg(input).arg("-o").arg(output);
    command.args(["--columns", columns]).assert()
}

/// Write a 3-column `.protium` file: id (I64), name (Utf8), score (I64).
fn write_3col(dir: &TempDir) -> PathBuf {
    let schema = Schema::new(vec![
        ColumnSpec::primitive(
            "id",
            DataType::I64,
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
        ),
        ColumnSpec::utf8(
            "name",
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
            vec![CoderSpec::new("zstd")],
        ),
        ColumnSpec::primitive(
            "score",
            DataType::I64,
            vec![CoderSpec::new("leb128"), CoderSpec::new("zstd")],
        ),
    ]);
    let path = dir.path().join("full.protium");
    let file = std::fs::File::create(&path).unwrap();
    let mut w = ProtiumWriter::new(file, schema, &CoderRegistry::default()).unwrap();
    w.write_column(
        "id",
        LogicalColumn::Primitive(ColumnData::I64(vec![1, 2, 3])),
    )
    .unwrap();
    w.write_column("name", LogicalColumn::utf8(["a", "b", "c"]).unwrap())
        .unwrap();
    w.write_column(
        "score",
        LogicalColumn::Primitive(ColumnData::I64(vec![10, 20, 30])),
    )
    .unwrap();
    w.finish().unwrap();
    path
}

#[test]
fn slice_keeps_only_requested_columns() {
    let dir = TempDir::new().unwrap();
    let src = write_3col(&dir);
    let out = dir.path().join("slice.protium");

    protium_cmd()
        .args([
            "slice",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--columns",
            "id,score",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("sliced 2 column(s)"));

    // stats on the output: id and score present, name absent.
    protium_cmd()
        .args(["stats", out.to_str().unwrap(), "--no-values"])
        .assert()
        .success()
        .stdout(predicate::str::contains("| id "))
        .stdout(predicate::str::contains("| score "))
        .stdout(predicate::str::contains("| name ").not());

    // The sliced file verifies clean.
    protium_cmd()
        .args(["verify", out.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn slice_missing_column_errors() {
    let dir = TempDir::new().unwrap();
    let src = write_3col(&dir);
    let out = dir.path().join("bad.protium");
    protium_cmd()
        .args([
            "slice",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--columns",
            "id,nope",
        ])
        .assert()
        .failure();
}

/// Neither a wrong name nor damaged data changes a file that is there, or leaves a new one.
#[test]
fn failed_slice_keeps_the_old_output() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    let mut bytes = std::fs::read(&source).unwrap();
    let file = std::fs::File::open(&source).unwrap();
    let reader = ProtiumReader::new(file, &CoderRegistry::default()).unwrap();
    let (header, body, _) = reader.region_sizes();
    // The last byte of `score`, which is copied after `id`.
    bytes[(header + body) as usize - 1] ^= 1;
    let damaged = dir.path().join("damaged.protium");
    std::fs::write(&damaged, &bytes).unwrap();
    let old = dir.path().join("old.protium");
    std::fs::write(&old, "old").unwrap();

    for (input, columns, message) in [(&source, "id,nope", "nope"), (&damaged, "id,score", "CRC")] {
        for output in [&old, &dir.path().join("new.protium")] {
            slice(input, output, columns)
                .failure()
                .stderr(predicate::str::contains(message));
        }
    }

    assert_eq!(std::fs::read_to_string(&old).unwrap(), "old");
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["damaged.protium", "full.protium", "old.protium"]);
}

/// The input can be replaced by its slice, also through a symbolic link, which stays one.
#[test]
fn slice_replaces_its_input() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    std::fs::set_permissions(&source, PermissionsExt::from_mode(0o640)).unwrap();
    let link = dir.path().join("link.protium");
    symlink("full.protium", &link).unwrap();
    let expected = dir.path().join("expected.protium");

    for (output, columns) in [(&source, "score,id"), (&link, "id")] {
        slice(&source, &expected, columns).success();
        slice(&source, output, columns).success();
        assert_eq!(
            std::fs::read(&source).unwrap(),
            std::fs::read(&expected).unwrap()
        );
    }

    assert!(link.is_symlink());
    let mode = std::fs::metadata(&source).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
}

/// Links lead to the output also if it does not exist yet.
#[test]
fn slice_creates_the_file_behind_links() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    let link = dir.path().join("link.protium");
    std::fs::create_dir(dir.path().join("other")).unwrap();
    symlink("other/link.protium", &link).unwrap();
    symlink("../new.protium", dir.path().join("other/link.protium")).unwrap();
    slice(&source, &link, "id").success();
    assert!(link.is_symlink());
    assert!(dir.path().join("new.protium").is_file());

    let circle = dir.path().join("circle.protium");
    symlink("circle.protium", &circle).unwrap();
    slice(&source, &circle, "id").failure();
    assert!(circle.is_symlink());
}

#[test]
fn write_protected_output_is_an_error() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    let output = dir.path().join("old.protium");
    std::fs::write(&output, "old").unwrap();
    std::fs::set_permissions(&output, PermissionsExt::from_mode(0o444)).unwrap();
    if std::fs::File::options().write(true).open(&output).is_ok() {
        return; // Nothing is write-protected for root.
    }
    slice(&source, &output, "id")
        .failure()
        .stderr(predicate::str::contains("Permission denied"));
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "old");
}

/// What goes into a pipe is the file and nothing else.
#[test]
fn slice_writes_into_a_pipe() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    let file = dir.path().join("slice.protium");
    slice(&source, &file, "id,name").success();
    let piped = slice(&source, Path::new("/dev/stdout"), "id,name").success();
    assert_eq!(piped.get_output().stdout, std::fs::read(&file).unwrap());
}

#[test]
fn output_names_can_be_as_long_as_the_system_allows() {
    let dir = TempDir::new().unwrap();
    let source = write_3col(&dir);
    let output = dir.path().join("x".repeat(247) + ".protium");
    slice(&source, &output, "id").success();
    slice(&source, &output, "name").success();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}
