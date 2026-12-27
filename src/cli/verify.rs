//! `protium verify` — read everything in a `.protium` file and verify integrity.

use std::path::Path;

use protium::ProtiumError;

/// Run the `verify` subcommand.
///
/// Opens the `.protium` file, and reads the values and the metadata of every column, see
/// [`ProtiumReader::verify_column`](protium::ProtiumReader::verify_column). `catalog_dir` is
/// only needed for files in catalog mode.
///
/// On success, prints a summary:
/// ```text
/// OK: 42 column(s) × 100000 rows (3 stripe(s)) — 'events.protium'
/// ```
pub fn run(path: &Path, catalog_dir: Option<&Path>) -> anyhow::Result<()> {
    let mut reader = super::reader::open(path, catalog_dir)?;
    let columns: Vec<String> = reader.column_names().map(str::to_owned).collect();
    let mut failed = 0usize;
    for name in &columns {
        if let Err(e) = reader.verify_column(name) {
            let reason = match e {
                ProtiumError::Corrupted { reason, .. } => reason,
                other => other.to_string(),
            };
            eprintln!("  FAIL column '{name}': {reason}");
            failed += 1;
        }
    }
    if failed > 0 {
        anyhow::bail!(
            "{failed} column(s) failed verification in '{}'",
            path.display()
        );
    }

    super::stdout::print(|out| {
        writeln!(
            out,
            "OK: {} column(s) × {} rows ({} stripe(s)) — '{}'",
            columns.len(),
            reader.row_count(),
            reader.stripe_count(),
            path.display()
        )
    })
}
