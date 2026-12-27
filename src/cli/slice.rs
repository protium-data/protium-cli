//! `protium slice` — project a subset of columns from a `.protium` file into a new
//! `.protium` file (a column "slice").

use std::path::Path;

use anyhow::Context;
use protium::CoderRegistry;

use super::convert::write_output;

/// Run the `slice` subcommand.
///
/// Opens `input`, projects exactly `columns` (in the given order, preserving
/// each column's encodings and the source's stripe boundaries) and writes them
/// to `output` as a fresh self-contained `.protium` file. The two can be the same
/// file. After a failure, `output` is as it was.
///
/// `catalog_dir` is only needed to *read* a catalog-mode input; the
/// output is always self-contained.
pub fn run(
    input: &Path,
    output: &Path,
    columns: &[String],
    catalog_dir: Option<&Path>,
) -> anyhow::Result<()> {
    if columns.is_empty() {
        anyhow::bail!("--columns must list at least one column");
    }
    let mut reader = super::reader::open(input, catalog_dir)?;

    let col_refs: Vec<&str> = columns.iter().map(String::as_str).collect();
    write_output(output, |out| {
        reader
            .project_to(&col_refs, out.create()?, &CoderRegistry::default())
            .with_context(|| format!("projecting {col_refs:?} into '{}'", output.display()))?;
        Ok(())
    })?;

    // The file itself can go to stdout.
    eprintln!(
        "OK: sliced {} column(s) → '{}'",
        columns.len(),
        output.display()
    );
    Ok(())
}
