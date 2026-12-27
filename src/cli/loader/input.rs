//! Format detection and data loading for the subcommands.
//!
//! # Supported formats
//!
//! | Extension | Schema inference | Data loading |
//! |---|---|---|
//! | `.csv` | `protium::schema::csv` | Flat columns (Primitive / Utf8 / Nullable) |
//! | `.json` / `.ndjson` | `protium::schema::json` | Recursive nested types |
//! | `.parquet` | `protium::schema::parquet` | Recursive nested types |
//! | `.avsc` | `protium::schema::avro` | Schema-only; no binary data |
//! | `.avro` | `protium::schema::avro` | Full nested data via Avro OCF reader |
//! | `.ber` / `.der` | From the ASN.1 modules in [`LoadOptions::ber`] | Recursive nested types |
//!
//! # Data loading contract
//!
//! [`load_data_for_fmt`] returns a `Vec<(column_name, LogicalType, LogicalColumn)>` that
//! can be passed directly to [`protium::optimizer::Optimizer::optimize`] or written
//! via [`protium::ProtiumWriter`].
//!
//! The JSON loader supports all recursive `LogicalType` variants (Struct, List,
//! Map, Nullable, Union), and the Parquet loader all that Parquet has.  The CSV
//! loader supports flat column types only.
//!
//! # Streaming / chunked loading
//!
//! [`load_data_chunked`] is the streaming companion to [`load_data_for_fmt`].  It reads
//! `chunk_rows` rows at a time and invokes a callback with each chunk's
//! `LoadedData`.  Peak memory is `O(chunk_rows × column_count)` for formats that
//! support true row-at-a-time iteration:
//!
//! - **CSV** — `csv::Reader` row-iterator; true streaming.
//! - **Parquet** — `ParquetReader::next_chunk`; true streaming.
//! - **NDJSON** — line-at-a-time; true streaming.
//! - **Avro** — `apache_avro::Reader` iterates one record at a time (one OCF
//!   block buffered internally); true streaming.
//! - **BER** — one record at a time; true streaming.
//! - **JSON array** (`[{…}, …]` at the top level) — one record at a time, but the text of
//!   the whole file is in memory.

use std::path::Path;

use anyhow::{Context, anyhow, bail};
use protium::schema::asn1::BerDecoder;
use protium::schema::csv::CsvInferOptions;
use protium::{LogicalColumn, LogicalType, Schema};

use super::super::stats::fmt_logical_type;
use super::chunks::{RawChunk, read_chunks};

/// A loaded dataset: column name, logical type, and data.
pub type LoadedData = Vec<(String, LogicalType, LogicalColumn)>;

/// Options that affect data loading.
#[derive(Debug, Clone, Copy)]
pub struct LoadOptions<'a> {
    /// CSV field delimiter byte. Default: `b','`. Ignored for non-CSV inputs.
    pub delimiter: u8,
    /// Texts in CSV files that mean null, besides the empty text. If there are none,
    /// those of [`CsvInferOptions::default`].
    pub null_values: &'a [String],
    /// Reads BER inputs, which do not say what they contain.
    pub ber: Option<&'a BerDecoder>,
}

impl LoadOptions<'_> {
    pub(super) fn ber(&self) -> anyhow::Result<&BerDecoder> {
        self.ber.context(BER_NEEDS_MODULES)
    }

    /// The options for CSV files.
    pub fn csv(&self) -> CsvInferOptions {
        let mut options = CsvInferOptions {
            delimiter: self.delimiter,
            ..Default::default()
        };
        if !self.null_values.is_empty() {
            options.null_values = vec![String::new()];
            options.null_values.extend_from_slice(self.null_values);
        }
        options
    }
}

/// Fail if `--null-value` was given for a format that it is not for.
pub fn check_null_values(given: &[String], fmt: Format) -> anyhow::Result<()> {
    if !given.is_empty() && fmt != Format::Csv {
        bail!("--null-value is only for CSV inputs");
    }
    Ok(())
}

/// For inputs that cannot be read without ASN.1 modules.
pub const BER_NEEDS_MODULES: &str = "BER and DER files do not describe their contents; \
     use 'protium convert' with --asn1 to give the ASN.1 modules";

impl Default for LoadOptions<'_> {
    fn default() -> Self {
        Self {
            delimiter: b',',
            null_values: &[],
            ber: None,
        }
    }
}

/// Supported input formats (detected from file extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    Parquet,
    /// Avro schema file (`.avsc`).  Data loading is not supported.
    AvroSchema,
    /// Avro Object Container Format (`.avro`).  Full data loading supported.
    Avro,
    /// Records in BER or DER (`.ber`, `.der`). Needs [`LoadOptions::ber`].
    Ber,
}

/// Detect the [`Format`] from a file extension.
pub fn detect_format(path: &Path) -> anyhow::Result<Format> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "csv" => Ok(Format::Csv),
        "json" | "ndjson" => Ok(Format::Json),
        "parquet" => Ok(Format::Parquet),
        "avsc" => Ok(Format::AvroSchema),
        "avro" => Ok(Format::Avro),
        "ber" | "der" => bail!(BER_NEEDS_MODULES),
        other => bail!(
            "unsupported file extension '.{other}'; expected .csv / .json / .ndjson / .parquet / .avsc / .avro"
        ),
    }
}

/// Whether `input` can be read only once, like a pipe. On macOS, everybody who opens
/// `/dev/stdin` gets the same position in the file, also if it is an ordinary one.
pub fn reads_once(input: &Path) -> bool {
    let of_shell = |path: &Path| cfg!(target_os = "macos") && path.starts_with("/dev");
    let special = std::fs::metadata(input).is_ok_and(|m| !m.is_file() && !m.is_dir());
    special || of_shell(input) || input.canonicalize().is_ok_and(|path| of_shell(&path))
}

/// Fail if `input` can be read only once, for what takes more. `advice` is what to do then.
pub fn check_reads_again(input: &Path, advice: &str) -> anyhow::Result<()> {
    if reads_once(input) {
        bail!(
            "'{}' is a pipe or a device, which can be read only once. {advice}",
            input.display()
        );
    }
    Ok(())
}

/// The advice if only an ordinary file will do.
pub const SAVE_INPUT: &str = "Save it to a file first";

/// Infer a Protium [`Schema`] from a file using an explicitly supplied [`Format`].
///
/// `opts.delimiter` is used when `fmt == Format::Csv`; ignored otherwise.
pub fn infer_schema_for_fmt(
    path: &Path,
    fmt: Format,
    opts: &LoadOptions<'_>,
) -> anyhow::Result<Schema> {
    match fmt {
        Format::Csv => protium::schema::csv::schema_from_csv_with_options(path, &opts.csv())
            .map(|schema| schema.with_null_values(opts.null_values.to_vec()))
            .with_context(|| format!("inferring CSV schema from '{}'", path.display())),
        Format::Json => protium::schema::json::schema_from_json(path)
            .with_context(|| format!("inferring JSON schema from '{}'", path.display())),
        Format::Parquet => protium::schema::parquet::schema_from_parquet(path)
            .with_context(|| format!("inferring Parquet schema from '{}'", path.display())),
        Format::AvroSchema => {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("reading Avro schema file '{}'", path.display()))?;
            protium::schema::avsc_to_schema(&content)
                .with_context(|| format!("parsing Avro schema '{}'", path.display()))
        }
        Format::Avro => protium::schema::read_avro_schema(path)
            .with_context(|| format!("reading Avro schema from '{}'", path.display())),
        Format::Ber => Ok(opts.ber()?.schema().clone()),
    }
}

/// Load data from a file using an explicitly supplied [`Format`].
///
/// `opts.delimiter` is used when `fmt == Format::Csv`; ignored otherwise.
///
/// This is a thin wrapper: it resolves the schema (if not provided), then
/// delegates to [`load_data_chunked`] with `chunk_rows = usize::MAX`.  Every
/// streaming loader emits exactly one chunk for `usize::MAX`, so the result is
/// the complete in-memory dataset.
pub fn load_data_for_fmt(
    path: &Path,
    fmt: Format,
    schema: Option<&Schema>,
    opts: &LoadOptions<'_>,
) -> anyhow::Result<LoadedData> {
    if matches!(fmt, Format::AvroSchema) {
        bail!(
            "Avro schema files (.avsc) contain no row data; use 'protium convert' \
             with a CSV/JSON/Parquet input and an .avsc-derived schema"
        );
    }
    let schema = match schema {
        Some(s) => s.clone(),
        None => infer_schema_for_fmt(path, fmt, opts)?,
    };
    let mut accum: Option<LoadedData> = None;
    load_data_chunked(path, fmt, &schema, usize::MAX, opts, &mut |chunk| {
        // With chunk_rows = usize::MAX every streaming loader emits exactly one
        // chunk containing the full dataset.  If more than one chunk arrives
        // here it is a logic error — surface it rather than silently
        // concatenating.
        if accum.is_some() {
            bail!(
                "internal error: load_data_chunked emitted more than one chunk for \
                 chunk_rows = usize::MAX; this should not happen"
            );
        }
        accum = Some(chunk);
        Ok(())
    })?;
    Ok(accum.unwrap_or_default())
}

/// Load only the first `sample_rows` rows with the types of `schema` — a prefix used by
/// `optimize-schema` to pick per-column encodings without reading the whole
/// file. Stops reading after the first chunk (does not scan the rest of a
/// large file). `sample_rows` must be > 0; for the whole file use
/// [`load_data_for_fmt`].
pub fn load_data_sample(
    path: &Path,
    fmt: Format,
    schema: &Schema,
    sample_rows: usize,
    opts: &LoadOptions<'_>,
) -> anyhow::Result<LoadedData> {
    // Read exactly one chunk of `sample_rows` rows, then stop via a sentinel
    // error so the rest of the file is never read.
    const STOP: &str = "::protium-sample-prefix-collected::";
    let mut first: Option<LoadedData> = None;
    let res = load_data_chunked(path, fmt, schema, sample_rows, opts, &mut |chunk| {
        first = Some(chunk);
        bail!(STOP)
    });
    if let Err(e) = res
        && !format!("{e}").contains(STOP)
    {
        return Err(e);
    }
    Ok(first.unwrap_or_default())
}

/// Streaming loader: reads `chunk_rows` rows at a time and invokes `on_chunk`
/// with each chunk's `LoadedData`.  Peak memory is
/// `O(chunk_rows × column_count)`, plus the text of the file if it is a JSON array
/// (`[{…}, {…}, …]`).
///
/// # Errors
///
/// Returns an error for `.avsc` inputs (schema-only format, no row data) or
/// for any I/O / type-conversion failure.
pub fn load_data_chunked(
    input: &Path,
    fmt: Format,
    schema: &Schema,
    chunk_rows: usize,
    opts: &LoadOptions<'_>,
    on_chunk: &mut dyn FnMut(LoadedData) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let mut convert = |chunk: RawChunk| {
        let columns = schema.columns.iter().zip(chunk.columns);
        let columns = columns.map(|(spec, values)| {
            let lt = &spec.logical_type;
            let column = values.into_column(lt).map_err(|(values, e)| {
                match values.misfit(lt, chunk.first_row) {
                    Some(misfit) => anyhow!(Misfit(format!(
                        "column '{}' does not fit its type {}: {misfit}",
                        spec.name,
                        fmt_logical_type(lt),
                    ))),
                    None => e.context(format!("converting column '{}'", spec.name)),
                }
            })?;
            Ok((spec.name.clone(), lt.clone(), column))
        });
        on_chunk(columns.collect::<anyhow::Result<_>>()?)
    };
    read_chunks(input, fmt, schema, chunk_rows, opts, &mut convert)
}

/// The error for a value that does not fit the type of its column.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Misfit(String);
