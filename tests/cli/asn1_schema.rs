const TYPES: &str = "Types {itu-t (0) test (1)} DEFINITIONS IMPLICIT TAGS ::= BEGIN
    IMPORTS Digits FROM Common {itu-t (0) common (2)};
    -- A comment -- Address ::= CHOICE { v4 [0] OCTET STRING (SIZE(4)), text [1] IA5String }
    Subscriber ::= Digits
    END";
const COMMON: &str = "Common DEFINITIONS ::= BEGIN Digits ::= OCTET STRING (SIZE(3..8)) END";
const RECORDS: &str = "Records DEFINITIONS IMPLICIT TAGS ::=
BEGIN
EXPORTS ALL;
IMPORTS Address, Subscriber FROM Types {itu-t (0) test (1)}
    Digits FROM Common;
File ::= CHOICE { data [78] DataRecord, voice [79] VoiceRecord }
DataRecord ::= SET
{
    subscriber  [3] Subscriber OPTIONAL,  -- who
    gateway     [4] Address,
    nodes       [6] SEQUENCE OF Address,
    volumes     [12] SEQUENCE OF Volume OPTIONAL,
    duration    [14] INTEGER,
    cause       [15] Cause,
    signalling  [25] NULL OPTIONAL
}
VoiceRecord ::= SET { number [0] Digits }
Volume ::= SEQUENCE { up [3] INTEGER OPTIONAL, dynamic [4] BOOLEAN DEFAULT FALSE }
Cause ::= INTEGER { normal (0), abnormal (4) }
END";

mod cli {
    use super::{COMMON, RECORDS, TYPES};
    use assert_cmd::Command;
    use predicates::str::contains;

    fn protium(dir: &tempfile::TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
        Command::cargo_bin("protium")
            .unwrap()
            .current_dir(dir)
            .args(args)
            .assert()
    }

    #[test]
    fn infer_schema_reads_asn1() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("more")).unwrap();
        for (name, text) in [
            ("records.asn", RECORDS),
            ("more/types.asn1", TYPES),
            ("more/common.ASN", COMMON),
            ("more/readme.txt", "not a module"),
            ("rows.csv", "a\n1\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        // The only type that no other one uses.
        protium(&dir, &["infer-schema", "records.asn", "--import", "more"])
            .success()
            .stdout(contains("VoiceRecord").not().and(contains("voice")))
            .stderr(contains("converting the type File"));
        protium(&dir, &["infer-schema", "more/common.ASN"])
            .failure()
            .stderr(contains("--type"));
        protium(
            &dir,
            &["infer-schema", "records.asn", "--type", "DataRecord"],
        )
        .failure()
        .stderr(contains("Types (for Address, Subscriber)"));
        let args = [
            "infer-schema",
            "records.asn",
            "--type",
            "DataRecord",
            "--import",
        ];
        protium(&dir, &[&args[..], &["more"]].concat())
            .success()
            .stdout(contains("signalling"));
        let files = ["more/types.asn1", "--import", "more/common.ASN"];
        protium(&dir, &[&args[..], &files].concat()).success();
        protium(&dir, &["infer-schema", "rows.csv", "--type", "A"])
            .failure()
            .stderr(contains("only for .asn"));
    }

    use predicates::prelude::PredicateBooleanExt;
}
