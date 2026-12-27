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
//! [`load_data`] returns a `Vec<(column_name, LogicalType, LogicalColumn)>` that
//! can be passed directly to [`protium::optimizer::Optimizer::optimize`] or written
//! via [`protium::ProtiumWriter`].
//!
//! The JSON loader supports all recursive `LogicalType` variants (Struct, List,
//! Map, Nullable, Union), and the Parquet loader all that Parquet has.  The CSV
//! loader supports flat column types only.
//!
//! # Streaming / chunked loading
//!
//! [`load_data_chunked`] is the streaming companion to [`load_data`].  It reads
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

use std::collections::{BTreeSet, HashMap};
use std::io::BufReader;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, anyhow, bail};
use protium::optimizer::reshape_to_schema_type;
use protium::schema::asn1::{BerDecoder, BerReader};
use protium::schema::csv::CsvInferOptions;
use protium::schema::json::for_each_record;
use protium::{
    ColumnData, ColumnSpec, DataType, DateUnit, FieldSpec, I256, LogicalColumn, LogicalType,
    Schema, StringColumn, TimeUnit, f16,
};

use super::stats::fmt_logical_type;

/// A loaded dataset: column name, logical type, and data.
pub type LoadedData = Vec<(String, LogicalType, LogicalColumn)>;

// ---------------------------------------------------------------------------
// Load options
// ---------------------------------------------------------------------------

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
    fn ber(&self) -> anyhow::Result<&BerDecoder> {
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

// ---------------------------------------------------------------------------
// Format detection
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Schema inference
// ---------------------------------------------------------------------------

/// Infer a Protium [`Schema`] from a file using an explicitly supplied [`Format`].
///
/// Identical to [`infer_schema`] but bypasses extension detection.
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

// ---------------------------------------------------------------------------
// Data loading
// ---------------------------------------------------------------------------

/// Load data from a file using an explicitly supplied [`Format`].
///
/// Identical to [`load_data`] but bypasses extension detection.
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

// ---------------------------------------------------------------------------
// Chunked / streaming data loader
// ---------------------------------------------------------------------------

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

/// Rows of an input before they get the types of a schema.
pub struct RawChunk {
    /// How many rows are before these.
    pub first_row: usize,
    /// The columns of the schema, in its order.
    pub columns: Vec<Values>,
}

/// The values of a column as the input has them.
pub enum Values {
    /// Text, and the texts that mean null.
    Text(StringColumn, Rc<[String]>),
    Json(JsonColumn),
    Typed(LogicalType, LogicalColumn),
    /// The input does not have the column. It has this many rows.
    Missing(usize),
}

impl Values {
    /// The values as type `lt`.
    ///
    /// # Errors
    ///
    /// Fails if a value does not fit. Values are not changed to make them fit: `007` is
    /// not an integer, for example.
    pub fn read(&self, lt: &LogicalType) -> anyhow::Result<LogicalColumn> {
        match self {
            Self::Text(values, nulls) => strings_to_logical_column(values, lt, nulls),
            Self::Json(values) => json_refs_to_logical_column(&values.rows(), lt),
            Self::Typed(from, column) => {
                let column = convert_column(column.clone(), from, lt)?;
                // A file can have decimals with more digits than their type allows.
                column.validate(lt)?;
                Ok(column)
            }
            Self::Missing(rows) => missing_column(*rows, lt),
        }
    }

    /// Like [`Values::read`], but without a copy if the type is the same.
    fn into_column(self, lt: &LogicalType) -> Result<LogicalColumn, (Self, anyhow::Error)> {
        match self {
            Self::Typed(from, column) if same_values(&from, lt) => {
                reshape_to_schema_type(column, lt)
                    .map_err(|e| (Self::Missing(0), anyhow::Error::from(e)))
            }
            values => values.read(lt).map_err(|e| (values, e)),
        }
    }

    fn rows(&self) -> usize {
        match self {
            Self::Text(values, _) => values.len(),
            Self::Json(values) => values.present.len(),
            Self::Typed(_, column) => column.row_count(),
            Self::Missing(rows) => *rows,
        }
    }

    fn slice(&self, start: usize, rows: usize) -> Option<Self> {
        let range = start..start + rows;
        Some(match self {
            Self::Text(values, nulls) => Self::Text(values.slice(range)?, Rc::clone(nulls)),
            Self::Json(values) => Self::Json(values.slice(range)?),
            Self::Typed(lt, column) => Self::Typed(lt.clone(), column.slice(start, rows).ok()?),
            Self::Missing(_) => Self::Missing(rows),
        })
    }

    /// Why the values do not fit type `lt`, if one row is the reason. `first_row` is the
    /// number of rows before these.
    pub fn misfit(&self, lt: &LogicalType, first_row: usize) -> Option<String> {
        if let Self::Missing(_) = self {
            return Some("the input does not have it".into());
        }
        let (mut start, mut rows) = (0, self.rows());
        while rows > 1 {
            let half = rows / 2;
            if self.slice(start, half)?.read(lt).is_ok() {
                start += half;
                rows -= half;
            } else {
                rows = half;
            }
        }
        let value = self.slice(start, rows)?;
        if rows == 0 || value.read(lt).is_ok() {
            return None;
        }
        let text = match value {
            Self::Text(values, _) => values.get(0).map(|v| format!("{v:?}")),
            Self::Json(values) => values.rows().first().map(ToString::to_string),
            Self::Typed(from, column) => as_text(&column, &from).or_else(|| as_json(column, from)),
            Self::Missing(_) => None,
        };
        let mut text = text.unwrap_or("another type".into());
        if let Some((end, _)) = text.char_indices().nth(60) {
            text.truncate(end);
            text.push('…');
        }
        Some(format!("row {} has {text}", first_row + start + 1))
    }
}

/// The values that JSON objects have for a column. Objects without it, or with null, need only
/// a flag.
#[derive(Clone, Default)]
pub struct JsonColumn {
    present: Vec<bool>,
    values: Vec<serde_json::Value>,
}

impl JsonColumn {
    /// Set the value of a row after those that have one.
    fn set(&mut self, row: usize, value: serde_json::Value) {
        if !value.is_null() {
            self.present.resize(row, false);
            self.present.push(true);
            self.values.push(value);
        }
    }

    /// The values of all rows.
    fn rows(&self) -> Vec<&serde_json::Value> {
        let mut values = self.values.iter();
        let rows = self.present.iter().map(|&present| match present {
            true => values.next().unwrap_or(&serde_json::Value::Null),
            false => &serde_json::Value::Null,
        });
        rows.collect()
    }

    fn slice(&self, rows: Range<usize>) -> Option<Self> {
        let count = |flags: &[bool]| flags.iter().filter(|&&present| present).count();
        let start = count(self.present.get(..rows.start)?);
        let present = self.present.get(rows)?;
        let values = self.values.get(start..start + count(present))?;
        Some(Self {
            present: present.to_vec(),
            values: values.to_vec(),
        })
    }
}

/// The only value of a column of type `lt`, for a message.
fn as_text(column: &LogicalColumn, lt: &LogicalType) -> Option<String> {
    use LogicalType as T;
    let decimal = |value: Option<I256>, scale| value.map(|v| v.to_decimal_string(scale));
    match (column, lt) {
        (LogicalColumn::Nullable { present, .. }, _) if *present == [false] => Some("null".into()),
        (LogicalColumn::Nullable { value, .. }, T::Nullable { inner }) => as_text(value, inner),
        (LogicalColumn::Decimal128 { values }, T::Decimal128 { scale, .. }) => {
            decimal(values.first().map(|&v| v.into()), *scale)
        }
        (LogicalColumn::Decimal256 { values }, T::Decimal256 { scale, .. }) => {
            decimal(values.first().copied(), *scale)
        }
        _ => {
            let texts = numbers_or_text(column)?;
            let text = texts.iter().next()?;
            Some(match column {
                LogicalColumn::Utf8(_) | LogicalColumn::Binary(_) => format!("{text:?}"),
                _ => text.to_owned(),
            })
        }
    }
}

/// Like [`as_text`], for types that have other types inside.
fn as_json(column: LogicalColumn, lt: LogicalType) -> Option<String> {
    let schema = Schema::new(vec![ColumnSpec::new("", lt, Vec::new())]);
    let columns = HashMap::from([(String::new(), column)]);
    let mut json = Vec::new();
    protium::schema::json::write_json(&schema, &columns, &mut json).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&json).ok()?;
    Some(record.get("")?.to_string())
}

/// Read `chunk_rows` rows at a time. Returns the columns and fields of the input that
/// `schema` does not have, which are left out.
pub fn read_chunks(
    input: &Path,
    fmt: Format,
    schema: &Schema,
    chunk_rows: usize,
    opts: &LoadOptions<'_>,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    match fmt {
        Format::Csv => read_csv_chunks(input, schema, chunk_rows, &opts.csv(), on_chunk),
        Format::Parquet => read_parquet_chunks(input, schema, chunk_rows, on_chunk),
        Format::Json => read_json_chunks(input, schema, chunk_rows, on_chunk),
        Format::Avro => read_avro_chunks(input, schema, chunk_rows, on_chunk),
        Format::Ber => read_ber_chunks(input, schema, chunk_rows, opts.ber()?, on_chunk),
        Format::AvroSchema => bail!(
            "Avro schema files (.avsc) contain no row data; use a CSV/JSON/Parquet/Avro input"
        ),
    }
}

// ---------------------------------------------------------------------------
// CSV chunked loader
// ---------------------------------------------------------------------------

fn read_csv_chunks(
    path: &Path,
    schema: &Schema,
    chunk_rows: usize,
    opts: &CsvInferOptions,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("opening CSV file '{}'", path.display()))?;
    let mut rdr = protium::schema::csv::reader(file, opts.delimiter, true)?;

    let headers = protium::schema::csv::column_names(rdr.headers().context("reading CSV headers")?);
    let mut hdr_map: HashMap<&str, usize> = HashMap::new();
    for (i, name) in headers.iter().enumerate() {
        if hdr_map.insert(name, i).is_some() && schema.column(name).is_some() {
            bail!(
                "the first line has the column '{name}' more than once. Give every column \
                 a name of its own"
            );
        }
    }

    // Use a saturating initial capacity so that chunk_rows = usize::MAX (the
    // "load everything" sentinel used by load_data_for_fmt) doesn't overflow.
    let cap = chunk_rows.min(4096);
    let places: Vec<Option<usize>> = schema
        .columns
        .iter()
        .map(|spec| hdr_map.get(spec.name.as_str()).copied())
        .collect();
    let empty = || vec![StringColumn::with_capacity(cap, 0); places.len()];
    let mut raw: Vec<StringColumn> = empty();
    let mut rows = 0;
    let mut first_row = 0;
    let nulls: Rc<[String]> = opts.null_values.as_slice().into();
    let mut emit = |raw: Vec<StringColumn>, first_row, rows| {
        let columns = places.iter().zip(raw).map(|(place, values)| match place {
            Some(_) => Values::Text(values, Rc::clone(&nulls)),
            None => Values::Missing(rows),
        });
        on_chunk(RawChunk {
            first_row,
            columns: columns.collect(),
        })
    };

    let mut record = csv::StringRecord::new();
    while rdr
        .read_record(&mut record)
        .with_context(|| format!("reading CSV row {}", first_row + rows + 1))?
    {
        rows += 1;
        protium::schema::csv::check_fields(first_row + rows, &record, headers.len())?;
        for (values, place) in raw.iter_mut().zip(&places) {
            if let Some(i) = *place {
                values.push(record.get(i).unwrap_or(""))?;
            }
        }
        if rows == chunk_rows {
            emit(std::mem::replace(&mut raw, empty()), first_row, rows)?;
            first_row += rows;
            rows = 0;
        }
    }
    // Flush the final partial chunk (or, for zero-row files, emit one empty
    // chunk so that load_data_for_fmt always receives at least one LoadedData).
    if rows > 0 || first_row == 0 {
        emit(raw, first_row, rows)?;
    }
    let left_out = headers
        .into_iter()
        .filter(|name| schema.column(name).is_none());
    Ok(left_out.collect())
}

// ---------------------------------------------------------------------------
// Parquet chunked loader
// ---------------------------------------------------------------------------

#[cfg(feature = "schema-parquet")]
fn read_parquet_chunks(
    path: &Path,
    schema: &Schema,
    chunk_rows: usize,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let mut reader = protium::schema::parquet::ParquetReader::open(path)
        .with_context(|| format!("opening Parquet file '{}'", path.display()))?;
    // `None` for columns that the file does not have.
    let mut types = Vec::with_capacity(schema.columns.len());
    let mut selected = Vec::new();
    for spec in &schema.columns {
        let index = reader.schema().column_index(&spec.name);
        types.push(index.map(|i| reader.schema().columns[i].logical_type.clone()));
        selected.extend(index);
    }
    let left_out = fields_left_out(reader.schema(), schema);
    reader.select(selected)?;
    let mut first_row = 0;
    while let Some(chunk) = reader.next_chunk(chunk_rows)? {
        let mut columns = chunk.columns.into_iter();
        let columns = types.iter().map(|from| {
            let column = from.as_ref().and_then(|_| columns.next());
            match from.clone().zip(column) {
                Some((from, column)) => Values::Typed(from, column),
                None => Values::Missing(chunk.rows),
            }
        });
        on_chunk(RawChunk {
            first_row,
            columns: columns.collect(),
        })?;
        first_row += chunk.rows;
    }
    Ok(left_out)
}

/// The columns and fields of `from` that `to` does not have.
fn fields_left_out(from: &Schema, to: &Schema) -> Vec<String> {
    fn compare(from: &LogicalType, to: &LogicalType, path: &str, left_out: &mut Vec<String>) {
        use LogicalType as T;
        match (from, to) {
            (T::Nullable { inner }, to) => compare(inner, to, path, left_out),
            (from, T::Nullable { inner }) => compare(from, inner, path, left_out),
            (T::List { inner: from }, T::List { inner: to })
            | (T::Map { value: from, .. }, T::Map { value: to, .. }) => {
                compare(from, to, path, left_out);
            }
            (T::Union { variants: from }, T::Union { variants: to }) => {
                for ((name, from), (_, to)) in from.iter().zip(to) {
                    compare(from, to, &format!("{path}.{name}"), left_out);
                }
            }
            (T::Struct { fields: from }, T::Struct { fields: to }) => {
                for field in from {
                    let path = format!("{path}.{}", field.name);
                    match to.iter().find(|f| f.name == field.name) {
                        Some(f) => compare(&field.logical_type, &f.logical_type, &path, left_out),
                        None => left_out.push(path),
                    }
                }
            }
            _ => {}
        }
    }
    let mut left_out = Vec::new();
    for column in &from.columns {
        match to.column(&column.name) {
            Some(to) => compare(
                &column.logical_type,
                &to.logical_type,
                &column.name,
                &mut left_out,
            ),
            None => left_out.push(column.name.clone()),
        }
    }
    left_out
}

/// A column that the input does not have, as nulls.
fn missing_column(rows: usize, lt: &LogicalType) -> anyhow::Result<LogicalColumn> {
    let LogicalType::Nullable { inner } = lt else {
        bail!("the input does not have this column, and its type does not allow nulls");
    };
    Ok(LogicalColumn::Nullable {
        present: vec![false; rows],
        value: Box::new(json_values_to_logical_column(&[], inner)?),
    })
}

/// Change a column of type `from` to type `to`, for a schema other than the
/// one inferred from the file. Values that do not fit are an error.
fn convert_column(
    column: LogicalColumn,
    from: &LogicalType,
    to: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    use LogicalType as T;
    if same_values(from, to) {
        return Ok(reshape_to_schema_type(column, to)?);
    }
    Ok(match (column, from, to) {
        (column, T::Primitive { data_type: a }, T::Primitive { data_type: b }) if a == b => column,
        (
            LogicalColumn::Primitive(values),
            T::Primitive { data_type: a },
            T::Primitive { data_type: b },
        ) if a.is_float() => LogicalColumn::Primitive(convert_floats(values, *b)?),
        (column, T::Bool, T::Bool)
        | (column, T::Utf8, T::Utf8)
        | (column, T::Binary, T::Binary) => column,
        (column, T::Date { unit: a }, T::Date { unit: b }) if a == b => column,
        (
            column,
            T::Decimal128 { precision, scale },
            T::Decimal128 {
                precision: p,
                scale: s,
            },
        )
        | (
            column,
            T::Decimal256 { precision, scale },
            T::Decimal256 {
                precision: p,
                scale: s,
            },
        ) if scale == s && precision <= p => column,
        (_, T::Datetime { timezone: a, .. }, T::Datetime { timezone: b, .. }) if a != b => {
            bail!("cannot change the time zone from {a:?} to {b:?}")
        }
        (column, T::Datetime { unit: a, .. }, T::Datetime { unit: b, .. })
        | (column, T::Time { unit: a }, T::Time { unit: b })
        | (column, T::Duration { unit: a }, T::Duration { unit: b })
            if a == b =>
        {
            column
        }
        (
            LogicalColumn::Datetime { values },
            T::Datetime { unit: a, .. },
            T::Datetime { unit: b, .. },
        ) => LogicalColumn::Datetime {
            values: change_unit(values, *a, *b)?,
        },
        (LogicalColumn::Time { values }, T::Time { unit: a }, T::Time { unit: b }) => {
            LogicalColumn::Time {
                values: change_unit(values, *a, *b)?,
            }
        }
        (LogicalColumn::Duration { values }, T::Duration { unit: a }, T::Duration { unit: b }) => {
            LogicalColumn::Duration {
                values: change_unit(values, *a, *b)?,
            }
        }
        (column, T::Uuid, T::Uuid) => column,
        (LogicalColumn::Uuid(values), _, T::Binary) => {
            LogicalColumn::binary(values.iter().map(|v| v.to_be_bytes()))?
        }
        (LogicalColumn::Binary(blobs), _, T::Uuid) => LogicalColumn::Uuid(
            blobs
                .iter()
                .map(|b| b.try_into().map(u128::from_be_bytes))
                .collect::<Result<_, _>>()
                .context("a UUID must have 16 bytes")?,
        ),
        (column, T::Dictionary { inner: a }, T::Dictionary { inner: b })
            if matches!((a.as_ref(), b.as_ref()), (T::Utf8, T::Utf8)) =>
        {
            column
        }
        (column, T::Dictionary { inner }, to) => {
            let plain = LogicalColumn::Utf8(column.materialize_dict_utf8()?);
            convert_column(plain, inner, to)?
        }
        (column, from, T::Dictionary { inner }) => {
            reshape_to_schema_type(convert_column(column, from, inner)?, to)?
        }

        (
            LogicalColumn::Nullable { present, value },
            T::Nullable { inner: from },
            T::Nullable { inner: to },
        ) => LogicalColumn::Nullable {
            present,
            value: Box::new(convert_column(*value, from, to)?),
        },
        (LogicalColumn::Nullable { present, value }, T::Nullable { inner: from }, to) => {
            if let Some(row) = present.iter().position(|p| !p) {
                bail!("row {row} is null, and the type in the schema does not allow nulls");
            }
            convert_column(*value, from, to)?
        }
        (column, from, T::Nullable { inner: to }) => LogicalColumn::Nullable {
            present: vec![true; column.row_count()],
            value: Box::new(convert_column(column, from, to)?),
        },

        (
            LogicalColumn::List { offsets, values },
            T::List { inner: from },
            T::List { inner: to },
        ) => LogicalColumn::List {
            offsets,
            values: Box::new(convert_column(*values, from, to)?),
        },
        (
            LogicalColumn::Map {
                offsets,
                keys,
                values,
            },
            T::Map {
                key: from_key,
                value: from_value,
            },
            T::Map { key, value },
        ) => LogicalColumn::Map {
            offsets,
            keys: Box::new(convert_column(*keys, from_key, key)?),
            values: Box::new(convert_column(*values, from_value, value)?),
        },
        (
            column @ LogicalColumn::Struct { .. },
            T::Struct { fields: from },
            T::Struct { fields: to },
        ) => {
            let rows = column.row_count();
            let LogicalColumn::Struct { fields } = column else {
                bail!("not a struct");
            };
            let mut fields: Vec<_> = fields.into_iter().map(Some).collect();
            let fields = to
                .iter()
                .map(|spec| {
                    let index = from.iter().position(|f| f.name == spec.name);
                    let found = index.and_then(|i| Some((&from[i], fields.get_mut(i)?.take()?.1)));
                    let column = match found {
                        Some((from, column)) => {
                            convert_column(column, &from.logical_type, &spec.logical_type)
                        }
                        None => missing_column(rows, &spec.logical_type),
                    };
                    Ok((
                        spec.name.clone(),
                        column.with_context(|| format!("field '{}'", spec.name))?,
                    ))
                })
                .collect::<anyhow::Result<_>>()?;
            LogicalColumn::Struct { fields }
        }

        (
            LogicalColumn::Union { tags, variants },
            T::Union { variants: from },
            T::Union { variants: to },
        ) if from.iter().map(|v| &v.0).eq(to.iter().map(|v| &v.0)) => {
            let variants = variants.into_iter().zip(from.iter().zip(to));
            let variants = variants.map(|((name, column), (from, to))| {
                Ok((name, convert_column(column, &from.1, &to.1)?))
            });
            LogicalColumn::Union {
                tags,
                variants: variants.collect::<anyhow::Result<_>>()?,
            }
        }

        (column @ LogicalColumn::Primitive(_), _, T::Date { unit }) => {
            let numbers = numbers_or_text(&column).context("not numbers")?;
            let days = numbers.iter().map(|number| days_since_1970(number, *unit));
            let days: Option<_> = days.collect();
            dates(days.context("the numbers are not dates")?, *unit)
        }
        (LogicalColumn::Utf8(strings), _, T::Binary) => LogicalColumn::Binary(strings.into()),
        (LogicalColumn::Decimal128 { values }, T::Decimal128 { scale, .. }, to)
            if !matches!(to, T::Utf8) =>
        {
            strings_to_logical_column(&decimals_as_text(&values, *scale, to)?, to, &[])?
        }
        (LogicalColumn::Decimal256 { values }, T::Decimal256 { scale, .. }, to)
            if !matches!(to, T::Utf8) =>
        {
            strings_to_logical_column(&decimals_as_text(&values, *scale, to)?, to, &[])?
        }
        (column, from, to) => {
            let strings = numbers_or_text(&column)
                .filter(|_| {
                    let time = |lt: &LogicalType| {
                        matches!(
                            lt,
                            T::Date { .. }
                                | T::Datetime { .. }
                                | T::Time { .. }
                                | T::Duration { .. }
                        )
                    };
                    // The numbers of a time mean something else as another kind of time,
                    // and nothing as text. The digits of a number are not those of bytes.
                    let other_time = time(from) && (time(to) || matches!(to, T::Utf8));
                    !other_time && !matches!(to, T::Binary)
                })
                .with_context(|| format!("cannot convert {from:?} to {to:?}"))?;
            strings_to_logical_column(&strings, to, &[])?
        }
    })
}

/// The shortest text for a float may give a different number in another type.
fn convert_floats(values: ColumnData, to: DataType) -> anyhow::Result<ColumnData> {
    fn cast(values: impl Iterator<Item = f64>, to: DataType) -> anyhow::Result<ColumnData> {
        macro_rules! convert {
            ($variant:ident, $cast:expr) => {{
                let converted = values.enumerate().map(|(row, x)| {
                    ($cast)(x).with_context(|| format!("row {row}: {x} does not fit {to:?}"))
                });
                ColumnData::$variant(converted.collect::<anyhow::Result<_>>()?)
            }};
        }
        // The intermediate i128 is wider than every integer column. Even a saturating
        // float cast outside its range will fail the checked conversion to the target.
        fn integer<T: TryFrom<i128>>(x: f64) -> Option<T> {
            if x.fract() != 0.0 {
                return None;
            }
            T::try_from(x as i128).ok()
        }
        Ok(match to {
            DataType::I8 => convert!(I8, integer),
            DataType::I16 => convert!(I16, integer),
            DataType::I32 => convert!(I32, integer),
            DataType::I64 => convert!(I64, integer),
            DataType::U8 => convert!(U8, integer),
            DataType::U16 => convert!(U16, integer),
            DataType::U32 => convert!(U32, integer),
            DataType::U64 => convert!(U64, integer),
            DataType::F16 => convert!(F16, |x: f64| {
                let y = f16::from_f64(x);
                (x.is_nan() || f64::from(y) == x).then_some(y)
            }),
            DataType::F32 => convert!(F32, |x: f64| {
                let y = x as f32;
                (x.is_nan() || f64::from(y) == x).then_some(y)
            }),
            DataType::F64 => ColumnData::F64(values.collect()),
            DataType::Bytes => bail!("cannot convert a float to bytes"),
        })
    }
    match values {
        ColumnData::F16(v) => cast(v.into_iter().map(f64::from), to),
        ColumnData::F32(v) => cast(v.into_iter().map(f64::from), to),
        ColumnData::F64(v) => cast(v.into_iter(), to),
        _ => bail!("expected a floating-point column"),
    }
}

/// The same times in another unit. An error if they do not fit it.
fn change_unit(values: Vec<i64>, from: TimeUnit, to: TimeUnit) -> anyhow::Result<Vec<i64>> {
    let (from, to) = (unit_digits(from), unit_digits(to));
    let factor = 10_i64.pow(u32::from(from.abs_diff(to)));
    let values = values.into_iter().map(|value| match from <= to {
        true => value.checked_mul(factor),
        false => (value % factor == 0).then_some(value / factor),
    });
    let values: Option<_> = values.collect();
    values.context("the unit cannot hold the time")
}

/// Whether `to` is `from`, or stores the same values with dictionaries.
fn same_values(from: &LogicalType, to: &LogicalType) -> bool {
    use LogicalType as T;
    match (from, to) {
        (T::Utf8 | T::Primitive { .. }, T::Dictionary { inner }) => from == inner.as_ref(),
        (T::Nullable { inner: from }, T::Nullable { inner: to })
        | (T::List { inner: from }, T::List { inner: to }) => same_values(from, to),
        (T::Map { key, value }, T::Map { key: k, value: v }) => key == k && same_values(value, v),
        (T::Struct { fields: from }, T::Struct { fields: to }) => {
            let same = |(from, to): (&FieldSpec, &FieldSpec)| {
                from.name == to.name && same_values(&from.logical_type, &to.logical_type)
            };
            from.len() == to.len() && from.iter().zip(to).all(same)
        }
        (T::Union { variants: from }, T::Union { variants: to }) => {
            let same = |((a, from), (b, to)): (&(String, T), &(String, T))| {
                a == b && same_values(from, to)
            };
            from.len() == to.len() && from.iter().zip(to).all(same)
        }
        _ => from == to,
    }
}

/// The values as text that [`strings_to_logical_column`] can read.
fn numbers_or_text(column: &LogicalColumn) -> Option<StringColumn> {
    fn text<T: ToString>(values: &[T]) -> Option<StringColumn> {
        StringColumn::from_values(values.iter().map(T::to_string)).ok()
    }
    match column {
        LogicalColumn::Primitive(numbers) => match numbers {
            ColumnData::I8(v) => text(v),
            ColumnData::I16(v) => text(v),
            ColumnData::I32(v) => text(v),
            ColumnData::I64(v) => text(v),
            ColumnData::U8(v) => text(v),
            ColumnData::U16(v) => text(v),
            ColumnData::U32(v) => text(v),
            ColumnData::U64(v) => text(v),
            ColumnData::F16(v) => text(v),
            ColumnData::F32(v) => text(v),
            ColumnData::F64(v) => text(v),
            ColumnData::Bytes(_) => None,
        },
        LogicalColumn::Bool(v) => text(v),
        LogicalColumn::Utf8(v) => Some(v.clone()),
        LogicalColumn::Binary(v) => {
            StringColumn::from_parts(v.offsets().to_vec(), v.data().to_vec()).ok()
        }
        LogicalColumn::Date32 { values } => text(values),
        LogicalColumn::Date64 { values }
        | LogicalColumn::Datetime { values }
        | LogicalColumn::Time { values }
        | LogicalColumn::Duration { values } => text(values),
        LogicalColumn::Uuid(v) => {
            StringColumn::from_values(v.iter().map(|&v| protium::format_uuid(v))).ok()
        }
        _ => None,
    }
}

/// Decimals as text that [`strings_to_logical_column`] can read as type `to`. They have an
/// exponent, which only decimals and floats take. Whole numbers for floats are without one,
/// because they must be exact.
fn decimals_as_text(
    values: &[impl std::fmt::Display],
    scale: u8,
    to: &LogicalType,
) -> anyhow::Result<StringColumn> {
    let is_float = matches!(to, LogicalType::Primitive { data_type } if data_type.is_float());
    let texts = values.iter().map(|value| match scale {
        0 if is_float => value.to_string(),
        _ => format!("{value}e-{scale}"),
    });
    Ok(StringColumn::from_values(texts)?)
}

// When the parquet feature is not enabled, Parquet loading is unsupported.
// (In practice the `cli` feature always enables `schema-parquet`; this stub
// exists solely to keep the module compilable in hypothetical partial-feature
// builds.)
#[cfg(not(feature = "schema-parquet"))]
fn read_parquet_chunks(
    path: &Path,
    _schema: &Schema,
    _chunk_rows: usize,
    _on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    anyhow::bail!(
        "Parquet loading requires the 'schema-parquet' feature (file: '{}')",
        path.display()
    )
}

// ---------------------------------------------------------------------------
// JSON chunked loader
// ---------------------------------------------------------------------------

fn read_json_chunks(
    path: &Path,
    schema: &Schema,
    chunk_rows: usize,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("opening JSON file '{}'", path.display()))?;

    let names = schema.columns.iter().map(|spec| spec.name.as_str());
    let places: HashMap<&str, usize> = names.zip(0..).collect();
    let empty = || vec![JsonColumn::default(); places.len()];
    let mut raw = empty();
    let mut rows = 0;
    let mut first_row = 0;
    let mut left_out = BTreeSet::new();
    let mut emit = |mut raw: Vec<JsonColumn>, first_row, rows| {
        for column in &mut raw {
            // The last objects may not have it.
            column.present.resize(rows, false);
        }
        let columns = raw.into_iter().map(Values::Json).collect();
        on_chunk(RawChunk { first_row, columns })
    };

    for_each_record(BufReader::new(file), Some(schema), usize::MAX, |record| {
        for (i, (name, value)) in record.into_iter().enumerate() {
            // Most records have their fields in the order of the columns.
            let place = match schema.columns.get(i) {
                Some(spec) if spec.name == name => i,
                _ => match places.get(name.as_str()) {
                    Some(place) => *place,
                    None => {
                        left_out.insert(name);
                        continue;
                    }
                },
            };
            let lt = &schema.columns[place].logical_type;
            json_fields_left_out(&value, lt, &name, &mut left_out);
            raw[place].set(rows, value);
        }
        rows += 1;
        if rows == chunk_rows {
            emit(std::mem::replace(&mut raw, empty()), first_row, rows)?;
            first_row += rows;
            rows = 0;
        }
        anyhow::Ok(())
    })?;
    // Flush the final partial chunk (or, for zero-row files, emit one empty
    // chunk so that load_data_for_fmt always receives at least one LoadedData).
    if rows > 0 || first_row == 0 {
        emit(raw, first_row, rows)?;
    }
    Ok(left_out.into_iter().collect())
}

/// Add the fields of `value` that type `lt` does not have to `left_out`.
fn json_fields_left_out(
    value: &serde_json::Value,
    lt: &LogicalType,
    path: &str,
    left_out: &mut BTreeSet<String>,
) {
    use serde_json::Value;
    match (value, lt) {
        (_, LogicalType::Nullable { inner }) => json_fields_left_out(value, inner, path, left_out),
        (Value::Array(items), LogicalType::List { inner }) => {
            for item in items {
                json_fields_left_out(item, inner, path, left_out);
            }
        }
        (Value::Object(object), LogicalType::Map { value: lt, .. }) => {
            for item in object.values() {
                json_fields_left_out(item, lt, path, left_out);
            }
        }
        (Value::Object(object), LogicalType::Struct { fields }) => {
            for (name, value) in object {
                let path = || format!("{path}.{name}");
                match fields.iter().find(|f| f.name == *name) {
                    Some(field) if value.is_object() || value.is_array() => {
                        json_fields_left_out(value, &field.logical_type, &path(), left_out);
                    }
                    Some(_) => {}
                    None => {
                        left_out.insert(path());
                    }
                }
            }
        }
        (Value::Object(_) | Value::Array(_), LogicalType::Union { variants }) => {
            if let Ok(variant) = pick_union_variant(value, variants) {
                json_fields_left_out(value, &variants[variant].1, path, left_out);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Avro chunked loader
// ---------------------------------------------------------------------------

#[cfg(feature = "schema-avro")]
fn read_avro_chunks(
    path: &Path,
    schema: &Schema,
    chunk_rows: usize,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    // Clamp chunk_rows to avoid capacity overflow in read_avro_data_chunked
    // when called with usize::MAX (the "load everything" sentinel).
    // A value of 0 means "no chunking" — read_avro_data_chunked treats 0 as
    // unbounded, so we use that as the sentinel instead.
    let effective_chunk = if chunk_rows == usize::MAX {
        0
    } else {
        chunk_rows
    };
    let from = protium::schema::read_avro_schema(path)?;
    let mut first_row = 0;
    // The error of `on_chunk`, which is not one of the library.
    let mut failed = None;
    // read_avro_data_chunked streams records one-at-a-time internally;
    // peak memory is bounded by chunk_rows × column_count.
    let result = protium::schema::read_avro_data_chunked(path, effective_chunk, |mut columns| {
        let rows = columns.values().next().map_or(0, LogicalColumn::row_count);
        let values = schema.columns.iter().map(|spec| {
            let from = from.column(&spec.name);
            match from.zip(columns.remove(&spec.name)) {
                Some((from, column)) => Values::Typed(from.logical_type.clone(), column),
                None => Values::Missing(rows),
            }
        });
        let chunk = RawChunk {
            first_row,
            columns: values.collect(),
        };
        first_row += rows;
        on_chunk(chunk).map_err(|e| {
            failed = Some(e);
            protium::ProtiumError::Format("stopped".into())
        })
    });
    match failed {
        Some(e) => return Err(e),
        None => result?,
    };
    Ok(fields_left_out(&from, schema))
}

// When the avro feature is not enabled, Avro loading is unsupported.
// (In practice the `cli` feature always enables `schema-avro`; this stub
// exists solely to keep the module compilable in hypothetical partial-feature
// builds.)
#[cfg(not(feature = "schema-avro"))]
fn read_avro_chunks(
    path: &Path,
    _schema: &Schema,
    _chunk_rows: usize,
    _on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    anyhow::bail!(
        "Avro loading requires the 'schema-avro' feature (file: '{}')",
        path.display()
    )
}

// ---------------------------------------------------------------------------
// BER chunked loader
// ---------------------------------------------------------------------------

fn read_ber_chunks(
    path: &Path,
    schema: &Schema,
    chunk_rows: usize,
    decoder: &BerDecoder,
    on_chunk: &mut dyn FnMut(RawChunk) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("opening BER file '{}'", path.display()))?;
    let mut reader = decoder.reader(file);
    let from = decoder.schema();
    let mut first_row = 0;
    while let Some(columns) = reader.next_chunk(chunk_rows)? {
        let rows = columns.first().map_or(0, LogicalColumn::row_count);
        let names = from.columns.iter().map(|spec| spec.name.as_str());
        let mut columns: HashMap<&str, LogicalColumn> = names.zip(columns).collect();
        let columns = schema.columns.iter().map(|spec| {
            let from = from.column(&spec.name);
            let (from, column) = from
                .zip(columns.remove(spec.name.as_str()))
                .with_context(|| format!("the ASN.1 type has no component '{}'", spec.name))?;
            Ok(Values::Typed(from.logical_type.clone(), column))
        });
        on_chunk(RawChunk {
            first_row,
            columns: columns.collect::<anyhow::Result<_>>()?,
        })?;
        first_row += rows;
    }
    print_ber_warnings(&reader);
    Ok(fields_left_out(from, schema))
}

/// What a reader found to be missing or left out.
pub fn print_ber_warnings<R: std::io::Read>(reader: &BerReader<'_, R>) {
    for warning in reader.warnings() {
        eprintln!("warning: {warning}");
    }
    for (place, count) in reader.skipped() {
        eprintln!("warning: skipped a tag that the type does not define: {place} ({count} times)");
    }
}

// ---------------------------------------------------------------------------
// CSV data loader helpers
// ---------------------------------------------------------------------------

/// Build a recursive-shaped [`LogicalColumn`] directly from a slice of
/// [`serde_json::Value`]s — one per row — matching `lt` recursively.
///
/// This is the canonical JSON data loader for all recursive `LogicalType` variants.
pub fn json_values_to_logical_column(
    values: &[serde_json::Value],
    lt: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    json_refs_to_logical_column(&values.iter().collect::<Vec<_>>(), lt)
}

/// [`json_values_to_logical_column`] for values inside of others, which are not copied.
fn json_refs_to_logical_column(
    values: &[&serde_json::Value],
    lt: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    match lt {
        LogicalType::Unknown { reason } => bail!("{reason}"),
        // ----------------------------------------------------------------
        // Leaf types
        // ----------------------------------------------------------------
        LogicalType::Primitive { data_type } => {
            let strings: Vec<String> = values
                .iter()
                .enumerate()
                .map(|(i, v)| match v {
                    serde_json::Value::Null => bail!(
                        "row {i}: null value where Primitive({data_type:?}) is required; \
                         wrap the column in Nullable to allow nulls"
                    ),
                    serde_json::Value::Number(n) => Ok(n.to_string()),
                    serde_json::Value::String(s) => Ok(s.clone()),
                    other => bail!(
                        "row {i}: expected a primitive JSON value (number/string), \
                         got {}",
                        other
                    ),
                })
                .collect::<anyhow::Result<_>>()?;
            let strings = StringColumn::from_values(strings)?;
            let cd = parse_primitive_vec(&strings, *data_type)?;
            Ok(LogicalColumn::Primitive(cd))
        }

        LogicalType::Utf8 => {
            let strings: Vec<String> = values
                .iter()
                .enumerate()
                .map(|(i, v)| match v {
                    serde_json::Value::Null => bail!(
                        "row {i}: null value where Utf8 is required; \
                         wrap the column in Nullable to allow nulls"
                    ),
                    serde_json::Value::String(s) => Ok(s.clone()),
                    // Allow Number/Bool coercion to string for Utf8.
                    serde_json::Value::Number(n) => Ok(number_text(n)),
                    serde_json::Value::Bool(b) => Ok(b.to_string()),
                    other => bail!(
                        "row {i}: expected a string JSON value for Utf8, got {}",
                        other
                    ),
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::utf8(strings)?)
        }

        LogicalType::Bool => {
            let bools: Vec<bool> = values
                .iter()
                .enumerate()
                .map(|(i, v)| match v {
                    serde_json::Value::Bool(b) => Ok(*b),
                    other => bail!("row {i}: expected true or false, got {other}"),
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::Bool(bools))
        }

        LogicalType::Binary => {
            // Binary values are hex-encoded strings (mirrors write_json's hex_encode).
            let blobs: Vec<Vec<u8>> = values
                .iter()
                .enumerate()
                .map(|(i, v)| match v {
                    serde_json::Value::String(s) => {
                        hex_decode(s).with_context(|| format!("row {i}: invalid hex for Binary"))
                    }
                    serde_json::Value::Null => bail!(
                        "row {i}: null value where Binary is required; \
                         wrap the column in Nullable to allow nulls"
                    ),
                    other => bail!(
                        "row {i}: expected a hex-encoded string for Binary, got {}",
                        other
                    ),
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::binary(blobs)?)
        }

        // ----------------------------------------------------------------
        // Nullable wrapper
        // ----------------------------------------------------------------
        LogicalType::Nullable { inner } => {
            let mut present = Vec::with_capacity(values.len());
            let mut non_null: Vec<&serde_json::Value> = Vec::new();
            for v in values {
                if matches!(v, serde_json::Value::Null) {
                    present.push(false);
                } else {
                    present.push(true);
                    non_null.push(v);
                }
            }
            let value =
                json_refs_to_logical_column(&non_null, inner).context("inside Nullable inner")?;
            Ok(LogicalColumn::Nullable {
                present,
                value: Box::new(value),
            })
        }

        // ----------------------------------------------------------------
        // List
        // ----------------------------------------------------------------
        LogicalType::List { inner } => {
            let mut offsets: Vec<u32> = Vec::with_capacity(values.len() + 1);
            offsets.push(0);
            let mut flat_items: Vec<&serde_json::Value> = Vec::new();
            for (i, v) in values.iter().enumerate() {
                match v {
                    serde_json::Value::Array(arr) => {
                        flat_items.extend(arr);
                        let len = flat_items.len();
                        offsets.push(
                            len.try_into()
                                .with_context(|| format!("row {i}: list offset overflows u32"))?,
                        );
                    }
                    serde_json::Value::Null => bail!(
                        "row {i}: null value where List is required; \
                         wrap the column in Nullable to allow nulls"
                    ),
                    other => bail!("row {i}: expected a JSON array for List, got {}", other),
                }
            }
            let inner_col =
                json_refs_to_logical_column(&flat_items, inner).context("inside List inner")?;
            Ok(LogicalColumn::List {
                offsets,
                values: Box::new(inner_col),
            })
        }

        // ----------------------------------------------------------------
        // Map
        // ----------------------------------------------------------------
        LogicalType::Map { key, value } => {
            // Validate that the key type is string-compatible.
            if !matches!(
                key.as_ref(),
                LogicalType::Utf8
                    | LogicalType::Primitive { .. }
                    | LogicalType::Binary
                    | LogicalType::Decimal128 { .. }
                    | LogicalType::Decimal256 { .. }
                    | LogicalType::Date { .. }
                    | LogicalType::Datetime { .. }
                    | LogicalType::Time { .. }
                    | LogicalType::Duration { .. }
                    | LogicalType::Uuid
            ) {
                bail!(
                    "the JSON loader does not support maps with keys of type {:?}",
                    key
                );
            }
            let mut offsets: Vec<u32> = Vec::with_capacity(values.len() + 1);
            offsets.push(0);
            let mut flat_keys: Vec<serde_json::Value> = Vec::new();
            let mut flat_vals: Vec<&serde_json::Value> = Vec::new();
            for (i, v) in values.iter().enumerate() {
                match v {
                    serde_json::Value::Object(obj) => {
                        for (k, vv) in obj {
                            flat_keys.push(serde_json::Value::String(k.clone()));
                            flat_vals.push(vv);
                        }
                        let len = flat_keys.len();
                        offsets.push(
                            len.try_into()
                                .with_context(|| format!("row {i}: map offset overflows u32"))?,
                        );
                    }
                    serde_json::Value::Null => bail!(
                        "row {i}: null value where Map is required; \
                         wrap the column in Nullable to allow nulls"
                    ),
                    other => bail!("row {i}: expected a JSON object for Map, got {}", other),
                }
            }
            let keys_col =
                json_values_to_logical_column(&flat_keys, key).context("inside Map key")?;
            let vals_col =
                json_refs_to_logical_column(&flat_vals, value).context("inside Map value")?;
            Ok(LogicalColumn::Map {
                offsets,
                keys: Box::new(keys_col),
                values: Box::new(vals_col),
            })
        }

        // ----------------------------------------------------------------
        // Struct
        // ----------------------------------------------------------------
        LogicalType::Struct { fields } => {
            if let Some(row) = values.iter().position(|v| !v.is_object()) {
                bail!(
                    "row {row}: expected a JSON object for Struct, got {}",
                    values[row]
                );
            }
            // For each field, collect one Value per row.
            let mut field_columns: Vec<(String, LogicalColumn)> = Vec::with_capacity(fields.len());
            for fspec in fields {
                let field_vals: Vec<&serde_json::Value> = values
                    .iter()
                    .map(|v| v.get(&fspec.name).unwrap_or(&serde_json::Value::Null))
                    .collect();
                let fc = json_refs_to_logical_column(&field_vals, &fspec.logical_type)
                    .with_context(|| format!("inside Struct field '{}'", fspec.name))?;
                field_columns.push((fspec.name.clone(), fc));
            }
            Ok(LogicalColumn::Struct {
                fields: field_columns,
            })
        }

        // ----------------------------------------------------------------
        // Union
        // ----------------------------------------------------------------
        LogicalType::Union { variants } => {
            // Heuristic variant selection based on JSON value shape.
            // The discriminant is the first variant whose shape matches the value.
            // Special case: null → pick the first Nullable variant if one exists.
            let n_variants = variants.len();
            let mut tags: Vec<u8> = Vec::with_capacity(values.len());
            // Per-variant compacted value buffers.
            let mut variant_bufs: Vec<Vec<&serde_json::Value>> = vec![Vec::new(); n_variants];

            for (row_i, v) in values.iter().enumerate() {
                let tag = if matches!(v, serde_json::Value::Null) {
                    // Null: prefer first Nullable variant.
                    variants
                        .iter()
                        .position(|(_, lt)| matches!(lt, LogicalType::Nullable { .. }))
                        .unwrap_or(0)
                } else {
                    pick_union_variant(v, variants).with_context(|| {
                        format!(
                            "row {row_i}: could not match JSON value to any Union variant \
                             (variants: {})",
                            variants
                                .iter()
                                .map(|(n, _)| n.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })?
                };
                tags.push(tag.try_into().with_context(|| {
                    format!("row {row_i}: union variant index {tag} exceeds u8::MAX")
                })?);
                variant_bufs[tag].push(v);
            }

            let mut result_variants: Vec<(String, LogicalColumn)> = Vec::with_capacity(n_variants);
            for (vi, (vname, vlt)) in variants.iter().enumerate() {
                let vc = json_refs_to_logical_column(&variant_bufs[vi], vlt)
                    .with_context(|| format!("inside Union variant '{vname}'"))?;
                result_variants.push((vname.clone(), vc));
            }
            Ok(LogicalColumn::Union {
                tags,
                variants: result_variants,
            })
        }

        LogicalType::Dictionary { inner } => {
            // The optimizer can promote a column to Dictionary. Load the plain
            // inner column from JSON, then dict-encode it to match the schema.
            let inner_col = json_refs_to_logical_column(values, inner)?;
            Ok(reshape_to_schema_type(inner_col, lt)?)
        }
        // Semantic types: delegate to string parser.
        LogicalType::Decimal128 { .. }
        | LogicalType::Date { .. }
        | LogicalType::Datetime { .. }
        | LogicalType::Time { .. }
        | LogicalType::Duration { .. }
        | LogicalType::Decimal256 { .. }
        | LogicalType::Uuid => {
            let texts = values.iter().map(|v| json_value_to_string(v));
            let texts = StringColumn::from_values(texts)?;
            strings_to_logical_column(&texts, lt, &[])
        }
    }
}

/// Pick the Union variant index whose shape best matches the JSON value.
///
/// Matching priority (first match wins):
/// 1. Null values are handled by the caller (prefer Nullable variant).
/// 2. Number → Primitive variant.
/// 3. Bool → Bool variant.
/// 4. String → Utf8 variant.
/// 5. Object → Struct or Map variant.
/// 6. Array → List variant.
fn pick_union_variant(
    v: &serde_json::Value,
    variants: &[(String, LogicalType)],
) -> anyhow::Result<usize> {
    // The optimizer can promote a variant to Dictionary.
    let plain = |lt: &'_ LogicalType| match lt {
        LogicalType::Dictionary { inner } => inner.as_ref().clone(),
        lt => lt.clone(),
    };
    // Integers and fractions have variants of their own.
    if let serde_json::Value::Number(n) = v {
        let integer = n.is_i64() || n.is_u64();
        let exact = variants.iter().position(|(_, lt)| match plain(lt) {
            LogicalType::Primitive { data_type } => {
                let float = matches!(data_type, DataType::F16 | DataType::F32 | DataType::F64);
                float != integer
            }
            _ => false,
        });
        if let Some(variant) = exact {
            return Ok(variant);
        }
    }
    let shape_ok = |lt: &LogicalType, val: &serde_json::Value| -> bool {
        matches!(
            (val, lt),
            (serde_json::Value::Number(_), LogicalType::Primitive { .. })
                | (serde_json::Value::Bool(_), LogicalType::Bool)
                | (serde_json::Value::String(_), LogicalType::Utf8)
                | (serde_json::Value::String(_), LogicalType::Binary)
                | (
                    serde_json::Value::String(_),
                    LogicalType::Decimal128 { .. }
                        | LogicalType::Decimal256 { .. }
                        | LogicalType::Date { .. }
                        | LogicalType::Datetime { .. }
                        | LogicalType::Time { .. }
                        | LogicalType::Duration { .. }
                        | LogicalType::Uuid
                )
                | (serde_json::Value::Object(_), LogicalType::Struct { .. })
                | (serde_json::Value::Object(_), LogicalType::Map { .. })
                | (serde_json::Value::Array(_), LogicalType::List { .. })
        )
    };
    variants
        .iter()
        .position(|(_, lt)| shape_ok(&plain(lt), v))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no Union variant matches JSON shape '{}'",
                match v {
                    serde_json::Value::Number(_) => "number",
                    serde_json::Value::Bool(_) => "bool",
                    serde_json::Value::String(_) => "string",
                    serde_json::Value::Object(_) => "object",
                    serde_json::Value::Array(_) => "array",
                    serde_json::Value::Null => "null",
                }
            )
        })
}

/// The text of a JSON number. Integers that are too large for 64 bits are floats here, and
/// get all of their digits. From 10^21 on, floats have an exponent, as in JavaScript.
fn number_text(number: &serde_json::Number) -> String {
    match number.as_f64() {
        Some(float) if number.is_f64() && (2f64.powi(63)..1e21).contains(&float.abs()) => {
            float.to_string()
        }
        _ => number.to_string(),
    }
}

/// Convert a [`serde_json::Value`] to a plain string.
fn json_value_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        // Nested objects / arrays → serialise as JSON string.
        other => other.to_string(),
    }
}

/// The bytes for hexadecimal digits, two for each byte. `None` if `s` has anything else.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| char::from(c).to_digit(16);
    let (pairs, rest) = s.as_bytes().as_chunks();
    let bytes = pairs
        .iter()
        .map(|&[high, low]| Some((digit(high)? << 4 | digit(low)?) as u8));
    bytes.collect::<Option<_>>().filter(|_| rest.is_empty())
}

// ---------------------------------------------------------------------------
// String → LogicalColumn converter (shared by CSV and JSON loaders)
// ---------------------------------------------------------------------------

/// Convert accumulated string values to a [`LogicalColumn`] given a target
/// [`LogicalType`].
///
/// Only flat types are supported:
/// - `Primitive { data_type }`
/// - `Utf8`
/// - `Binary`, as hexadecimal digits
/// - `Bool`
/// - `Decimal128`, `Decimal256`, `Date`, `Datetime`, `Time`, `Duration`, `Uuid`
/// - `Dictionary` and `Nullable` of these
///
/// Other types return an error with a clear message.
pub fn strings_to_logical_column(
    values: &StringColumn,
    lt: &LogicalType,
    nulls: &[String],
) -> anyhow::Result<LogicalColumn> {
    match lt {
        LogicalType::Unknown { reason } => bail!("{reason}"),
        LogicalType::Primitive { data_type } => {
            let cd = parse_primitive_vec(values, *data_type)?;
            Ok(LogicalColumn::Primitive(cd))
        }
        LogicalType::Utf8 => Ok(LogicalColumn::Utf8(values.clone())),
        LogicalType::Binary => {
            let blobs = values.iter().enumerate().map(|(i, s)| {
                hex_decode(s)
                    .with_context(|| format!("row {i}: {s:?} is not in hexadecimal digits"))
            });
            Ok(LogicalColumn::binary(
                blobs.collect::<anyhow::Result<Vec<_>>>()?,
            )?)
        }
        LogicalType::Nullable { inner } => match inner.as_ref() {
            // Nullable<Dictionary<T>>: the optimizer can promote the inner of a
            // nullable column. Load as Nullable<T> (T = the dict's inner), then
            // dict-encode the inner via reshape.
            LogicalType::Dictionary { inner: dict_inner } => {
                let nullable_plain = LogicalType::Nullable {
                    inner: dict_inner.clone(),
                };
                let plain = strings_to_logical_column(values, &nullable_plain, nulls)?;
                Ok(reshape_to_schema_type(plain, lt)?)
            }
            inner => {
                let (present, non_null_strs) = split_nullable(values, nulls)?;
                Ok(LogicalColumn::Nullable {
                    present,
                    value: Box::new(strings_to_logical_column(&non_null_strs, inner, nulls)?),
                })
            }
        },
        // Structured types are not supported by the flat loader.
        LogicalType::Struct { .. }
        | LogicalType::List { .. }
        | LogicalType::Map { .. }
        | LogicalType::Union { .. } => bail!(
            "nested/structured type {:?} is not supported by the flat CSV/JSON loader; \
             use a Parquet source with a matching nested schema instead",
            lt
        ),
        LogicalType::Dictionary { inner } => {
            // The optimizer can promote a column to Dictionary. Load the plain
            // inner column then dict-encode it to match the schema.
            let inner_col = strings_to_logical_column(values, inner, nulls)?;
            Ok(reshape_to_schema_type(inner_col, lt)?)
        }
        // Semantic types: parse from string representation.
        LogicalType::Bool => parse_bools(values),
        LogicalType::Decimal128 { precision, scale } => {
            let values = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    parse_decimal128_str(s, *precision, *scale)
                        .with_context(|| format!("row {i}: cannot parse {s:?} as {lt:?}"))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::Decimal128 { values })
        }
        LogicalType::Date { unit } => {
            let days = values.iter().enumerate().map(|(i, s)| {
                date_string_to_days(s.trim())
                    .with_context(|| format!("row {i}: cannot parse {s:?} as a date"))
            });
            Ok(dates(days.collect::<anyhow::Result<_>>()?, *unit))
        }
        LogicalType::Datetime { unit, .. } => {
            let v: Vec<i64> = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    parse_whole_number(s)
                        .or_else(|| parse_datetime(s.trim(), *unit))
                        .ok_or_else(|| {
                            anyhow::anyhow!("row {i}: cannot parse {s:?} as Datetime ({unit:?})")
                        })
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::Datetime { values: v })
        }
        LogicalType::Time { unit } | LogicalType::Duration { unit } => {
            let is_time = matches!(lt, LogicalType::Time { .. });
            let day = ticks_per_day(*unit);
            let values = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    parse_whole_number(s)
                        .or_else(|| parse_time(s.trim(), *unit))
                        .filter(|value| !is_time || (0..day).contains(value))
                        .with_context(|| format!("row {i}: cannot parse {s:?} as {lt:?}"))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(if is_time {
                LogicalColumn::Time { values }
            } else {
                LogicalColumn::Duration { values }
            })
        }
        LogicalType::Decimal256 { precision, scale } => {
            let values = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    parse_decimal256_str(s, *precision, *scale)
                        .with_context(|| format!("row {i}: cannot parse {s:?} as {lt:?}"))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::Decimal256 { values })
        }
        LogicalType::Uuid => {
            let values = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    protium::parse_uuid(s.trim())
                        .with_context(|| format!("row {i}: cannot parse {s:?} as a UUID"))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(LogicalColumn::Uuid(values))
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse_bools(values: &StringColumn) -> anyhow::Result<LogicalColumn> {
    let bools: Vec<bool> = values
        .iter()
        .enumerate()
        .map(|(i, s)| match s {
            "true" | "True" | "TRUE" | "1" => Ok(true),
            "false" | "False" | "FALSE" | "0" => Ok(false),
            _ => bail!("row {i}: expected true or false, got {s:?}"),
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(LogicalColumn::Bool(bools))
}

/// Split nullable: return `(present_bitmap, non_null_values)`.
///
/// `present[i] = true` means row `i` is not null; the non-null values are
/// collected in order into `non_null_values` (same contract as `LogicalColumn`
/// nullable variants).
fn split_nullable(
    values: &StringColumn,
    nulls: &[String],
) -> anyhow::Result<(Vec<bool>, StringColumn)> {
    let mut present = Vec::with_capacity(values.len());
    let mut non_null = StringColumn::with_capacity(values.len(), values.data().len());
    for value in values {
        let is_null = nulls.iter().any(|null| null == value);
        present.push(!is_null);
        if !is_null {
            non_null.push(value)?;
        }
    }
    Ok((present, non_null))
}

/// Whether `text` is only digits, after an optional sign.
fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    digits.bytes().all(|b| b.is_ascii_digit())
}

/// Whether an integer is written the way that numbers are printed, without leading
/// zeros or a plus sign.
fn is_canonical(integer: &str) -> bool {
    integer == "0" || !integer.trim_start_matches('-').starts_with(['0', '+'])
}

/// Whether a float is the number that `text` says. Text with fewer digits than the type
/// has is, such as `0.1`; integers must be exact, and other numbers in the range of the
/// type. `printed` gives the digits of types with fewer than an `f64`.
fn is_exact(text: &str, value: f64, printed: Option<&dyn Fn() -> String>) -> bool {
    if is_integer(text) {
        let same = match text.parse::<i64>() {
            // Below 2^63, where the cast does not saturate.
            Ok(n) => value.abs() < i64::MAX as f64 && value as i64 == n,
            Err(_) => value.to_string() == text,
        };
        return is_canonical(text) && same;
    }
    if !protium::schema::csv::is_in_range(text, value) {
        return false;
    }
    let Some(printed) = printed else {
        return true;
    };
    let exact = text.parse::<f64>();
    exact == Ok(value) || value.is_nan() || printed().parse() == exact
}

/// Parse a slice of string values into a [`ColumnData`] of the requested type. Values
/// that the type would change are an error.
fn parse_primitive_vec(values: &StringColumn, dt: DataType) -> anyhow::Result<ColumnData> {
    macro_rules! parse {
        ($rust_ty:ty, $ctor:ident, $exact:expr) => {{
            let v: Vec<$rust_ty> = values
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let value = s.parse::<$rust_ty>().with_context(|| {
                        format!("row {i}: cannot parse {:?} as {}", s, stringify!($rust_ty))
                    })?;
                    if !$exact(s, value) {
                        bail!("row {i}: {} would change {s:?}", stringify!($rust_ty));
                    }
                    Ok(value)
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(ColumnData::$ctor(v))
        }};
    }

    match dt {
        DataType::I8 => parse!(i8, I8, |s: &str, _| is_canonical(s)),
        DataType::I16 => parse!(i16, I16, |s: &str, _| is_canonical(s)),
        DataType::I32 => parse!(i32, I32, |s: &str, _| is_canonical(s)),
        DataType::I64 => parse!(i64, I64, |s: &str, _| is_canonical(s)),
        DataType::U8 => parse!(u8, U8, |s: &str, _| is_canonical(s)),
        DataType::U16 => parse!(u16, U16, |s: &str, _| is_canonical(s)),
        DataType::U32 => parse!(u32, U32, |s: &str, _| is_canonical(s)),
        DataType::U64 => parse!(u64, U64, |s: &str, _| is_canonical(s)),
        DataType::F16 => {
            parse!(f16, F16, |s: &str, v: f16| {
                is_exact(s, v.into(), Some(&|| v.to_string()))
            })
        }
        DataType::F32 => {
            parse!(f32, F32, |s: &str, v: f32| {
                is_exact(s, v.into(), Some(&|| v.to_string()))
            })
        }
        DataType::F64 => parse!(f64, F64, |s: &str, v: f64| is_exact(s, v, None)),
        DataType::Bytes => bail!("DataType::Bytes is an internal type and cannot be loaded"),
    }
}

// ---------------------------------------------------------------------------
// Raw size estimate (used by the compare subcommand)
// ---------------------------------------------------------------------------

/// Estimate the uncompressed byte size of a [`LogicalColumn`].
///
/// Used by the `compare` subcommand to compute compression ratios.
/// The estimate counts payload bytes only (values + offsets for variable-length
/// columns); framing overhead is excluded.
pub fn raw_bytes(lc: &LogicalColumn) -> usize {
    match lc {
        LogicalColumn::Primitive(cd) => column_data_bytes(cd),
        LogicalColumn::Utf8(v) => v.data().len() + v.len() * 4,
        LogicalColumn::Binary(v) => v.data().len() + v.len() * 4,
        // Recursive types: recurse into physical sub-columns via a rough estimate.
        LogicalColumn::Struct { fields } => fields.iter().map(|(_, lc)| raw_bytes(lc)).sum(),
        LogicalColumn::List { offsets, values } => offsets.len() * 4 + raw_bytes(values),
        LogicalColumn::Map {
            offsets,
            keys,
            values,
        } => offsets.len() * 4 + raw_bytes(keys) + raw_bytes(values),
        LogicalColumn::Nullable { present, value } => present.len().div_ceil(8) + raw_bytes(value),
        LogicalColumn::Union { tags, variants } => {
            tags.len() + variants.iter().map(|(_, lc)| raw_bytes(lc)).sum::<usize>()
        }
        LogicalColumn::Bool(v) => v.len(),
        // Semantic types: fixed-width payloads.
        LogicalColumn::Decimal128 { values } => values.len() * 16,
        LogicalColumn::Date32 { values } => values.len() * 4,
        LogicalColumn::Date64 { values }
        | LogicalColumn::Datetime { values }
        | LogicalColumn::Time { values }
        | LogicalColumn::Duration { values } => values.len() * 8,
        LogicalColumn::Decimal256 { values } => values.len() * 32,
        LogicalColumn::Uuid(v) => v.len() * 16,
        // Dictionary{inner}: dictionary bytes + 4 bytes per index.
        LogicalColumn::Dictionary {
            dictionary,
            indices,
        } => raw_bytes(dictionary) + indices.len() * 4,
    }
}

fn column_data_bytes(cd: &ColumnData) -> usize {
    match cd {
        ColumnData::I8(v) => v.len(),
        ColumnData::U8(v) => v.len(),
        ColumnData::I16(v) => v.len() * 2,
        ColumnData::F16(v) => v.len() * 2,
        ColumnData::U16(v) => v.len() * 2,
        ColumnData::I32(v) => v.len() * 4,
        ColumnData::U32(v) => v.len() * 4,
        ColumnData::I64(v) => v.len() * 8,
        ColumnData::U64(v) => v.len() * 8,
        ColumnData::F32(v) => v.len() * 4,
        ColumnData::F64(v) => v.len() * 8,
        ColumnData::Bytes(b) => b.len(),
    }
}

// ---------------------------------------------------------------------------
// Semantic type parse helpers (Decimal128, Date, Datetime)
// ---------------------------------------------------------------------------

/// Parse a decimal number (`"12.345"`, `"-0.01"`, `"42"`, `"1e-7"`) as the
/// integer that a decimal with `scale` fractional digits stores for it.
///
/// `None` if the text is not a number, has more digits than `precision`, or has more
/// fractional digits than `scale` that are not zero. Integers must be written the way
/// numbers are printed, like those in [`parse_primitive_vec`], but `-0` is 0.
fn parse_decimal128_str(s: &str, precision: u8, scale: u8) -> Option<i128> {
    parse_decimal256_str(s, precision, scale).and_then(|v| i128::try_from(v).ok())
}

/// Like [`parse_decimal128_str`], for 256 bits.
fn parse_decimal256_str(s: &str, precision: u8, scale: u8) -> Option<I256> {
    let s = s.trim();
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    if is_integer(unsigned) && !is_canonical(unsigned) {
        return None;
    }
    let (mantissa, exponent) = match s.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (s, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut digits = format!("{int}{frac}");
    if digits.parse::<I256>().ok()? == I256::default() {
        return Some(I256::default());
    }
    let shift = i32::from(scale)
        .checked_add(exponent)?
        .checked_sub(i32::try_from(frac.len()).ok()?)?;
    // No 256-bit integer has more than 77 digits.
    let zeros = usize::try_from(shift.unsigned_abs())
        .ok()
        .filter(|&n| n <= 100)?;
    if shift >= 0 {
        digits.push_str(&"0".repeat(zeros));
    } else {
        let end = digits.len().checked_sub(zeros)?;
        if digits.split_off(end).bytes().any(|b| b != b'0') {
            return None;
        }
    }
    if digits.trim_start_matches(['-', '+', '0']).len() > usize::from(precision) {
        return None;
    }
    digits.parse().ok()
}

/// A whole number that is written the way numbers are printed, where `-0` is 0. `0830` is
/// not one, for example: it is a time of day, and not 830 seconds.
fn parse_whole_number(s: &str) -> Option<i64> {
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    s.parse().ok().filter(|_| is_canonical(unsigned))
}

/// A number of at most `len` digits, without a sign.
fn parse_digits(s: &str, len: usize) -> Option<i64> {
    let digits = s.len() <= len && s.bytes().all(|b| b.is_ascii_digit());
    s.parse().ok().filter(|_| digits)
}

/// Parse a time of day or a duration (`HH:MM:SS`, optionally with a fraction and,
/// for durations, a minus sign and more hours) as a count of `unit`s.
///
/// `None` if the text has another form, does not fit, or has fractional digits
/// that `unit` cannot hold. A leap second, `23:59:60`, does not fit either.
fn parse_time(s: &str, unit: TimeUnit) -> Option<i64> {
    let (sign, s) = match s.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, s),
    };
    let (clock, fraction) = s.split_once('.').unwrap_or((s, ""));
    let mut parts = clock.split(':');
    let hours = parse_digits(parts.next()?, usize::MAX)?;
    let mut below_60 = || parse_digits(parts.next()?, 2).filter(|&n| n < 60);
    let (minutes, seconds) = (below_60()?, below_60()?);
    if parts.next().is_some() {
        return None;
    }
    let digits = usize::from(unit_digits(unit));
    let fraction = fraction.trim_end_matches('0');
    let fraction = parse_digits(&format!("0{fraction:0<digits$}"), 1 + digits)?;
    let seconds = i128::from(hours) * 3600 + i128::from(minutes * 60 + seconds);
    let ticks = seconds * i128::from(ticks_per_second(unit)) + i128::from(fraction);
    i64::try_from(sign * ticks).ok()
}

/// How many decimal digits `unit` has after the second.
fn unit_digits(unit: TimeUnit) -> u8 {
    match unit {
        TimeUnit::Seconds => 0,
        TimeUnit::Millis => 3,
        TimeUnit::Micros => 6,
        TimeUnit::Nanos => 9,
    }
}

fn ticks_per_second(unit: TimeUnit) -> i64 {
    10_i64.pow(u32::from(unit_digits(unit)))
}

fn ticks_per_day(unit: TimeUnit) -> i64 {
    86_400 * ticks_per_second(unit)
}

const MILLIS_PER_DAY: i64 = 86_400_000;

/// Days since 1970-01-01 as a column of dates.
fn dates(days: Vec<i64>, unit: DateUnit) -> LogicalColumn {
    let days = days.into_iter();
    match unit {
        DateUnit::Days => LogicalColumn::Date32 {
            values: days.map(|day| day as i32).collect(),
        },
        DateUnit::Millis => LogicalColumn::Date64 {
            values: days.map(|day| day * MILLIS_PER_DAY).collect(),
        },
    }
}

/// The days since 1970-01-01 for a number of `unit`s. `None` outside of the years 0 to
/// 9999, because such numbers mean something else: `20240501` is a date, but not a number
/// of days.
fn days_since_1970(number: &str, unit: DateUnit) -> Option<i64> {
    let number: i64 = number.parse().ok()?;
    let days = match unit {
        DateUnit::Days => number,
        DateUnit::Millis if number % MILLIS_PER_DAY != 0 => return None,
        DateUnit::Millis => number / MILLIS_PER_DAY,
    };
    (-719_528..=2_932_896).contains(&days).then_some(days)
}

/// Parse a UTC datetime (ISO 8601 `YYYY-MM-DDTHH:MM:SS`, optionally with a
/// fraction and `Z`) as a count of `unit`s since the Unix epoch.
///
/// `None` if the text has another form, does not fit, or has fractional digits
/// that `unit` cannot hold.
fn parse_datetime(s: &str, unit: TimeUnit) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let day = ticks_per_day(unit);
    let time = parse_time(time.strip_suffix('Z').unwrap_or(time), unit)?;
    if !(0..day).contains(&time) {
        return None;
    }
    // In i128, because the start of the earliest day in nanoseconds does not fit.
    let ticks = i128::from(date_string_to_days(date)?) * i128::from(day) + i128::from(time);
    i64::try_from(ticks).ok()
}

/// Convert an ISO 8601 `YYYY-MM-DD` date string to days since Unix epoch.
/// Uses the proleptic Gregorian calendar (inverse of `days_to_date_string`).
///
/// `None` for days that do not exist, and for years with fewer than four characters:
/// `24-05-01` is not in the year 24.
fn date_string_to_days(s: &str) -> Option<i64> {
    // From the right, because a year before 0 starts with a minus sign.
    let mut parts = s.rsplitn(3, '-');
    let day = parse_digits(parts.next()?, 2)?;
    let month = parse_digits(parts.next()?, 2)?;
    let year: i64 = parts.next().filter(|y| y.len() >= 4)?.parse().ok()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1..=days).contains(&day) || !(-1_000_000..=1_000_000).contains(&year) {
        return None;
    }
    // Days since 0000-03-01, with the leap day at the end of each year.
    let y = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let leap_days = y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
    Some(365 * y + leap_days + day_of_year - 719_468)
}

// ---------------------------------------------------------------------------
// Unit tests for json_values_to_logical_column
// ---------------------------------------------------------------------------

#[cfg(test)]
mod text_tests {
    use super::*;

    #[test]
    fn json_columns_keep_the_rows_of_their_values() {
        let mut column = JsonColumn::default();
        let rows = [None, Some(1), None, None, Some(4), Some(5), None];
        for (row, value) in rows.iter().enumerate() {
            column.set(row, (*value).into());
        }
        // The last row has no value and is not known yet.
        assert_eq!(column.present.len(), 6);
        column.present.resize(rows.len(), false);
        for start in 0..=rows.len() {
            for end in start..=rows.len() {
                let part = column.slice(start..end).unwrap();
                let got: Vec<_> = part.rows().iter().map(|value| value.as_i64()).collect();
                assert_eq!(got, rows[start..end], "{start}..{end}");
            }
        }
        assert!(column.slice(3..8).is_none());
    }

    #[test]
    fn decimals_are_read_at_their_scale() {
        for (text, scale, want) in [
            ("12.34", 2, Some(1234)),
            ("12.3", 2, Some(1230)),
            ("12", 2, Some(1200)),
            ("-0.05", 2, Some(-5)),
            ("-.5", 1, Some(-5)),
            ("1e-7", 8, Some(10)),
            ("1.5E3", 0, Some(1500)),
            ("1.230", 2, Some(123)),
            ("1.234", 2, None),
            ("1.-2", 2, None),
            ("", 2, None),
            ("abc", 2, None),
            ("1e99", 2, None),
        ] {
            assert_eq!(parse_decimal128_str(text, 38, scale), want, "{text:?}");
        }
    }

    #[test]
    fn decimals_have_at_most_their_precision() {
        for (text, precision, scale, want) in [
            ("999.99", 5, 2, Some(99_999)),
            ("-999.99", 5, 2, Some(-99_999)),
            ("000999.99000", 5, 2, Some(99_999)),
            ("0.01", 1, 2, Some(1)),
            ("99999e-2", 5, 2, Some(99_999)),
            ("0", 1, 2, Some(0)),
            ("1000", 5, 2, None),
            ("-1000.00", 5, 2, None),
            ("1e3", 5, 2, None),
            ("100000e-2", 5, 2, None),
        ] {
            let text = (text, precision, scale);
            assert_eq!(
                parse_decimal128_str(text.0, precision, scale),
                want,
                "{text:?}"
            );
        }
        let nines = "9".repeat(76);
        assert!(parse_decimal256_str(&nines, 76, 0).is_some());
        assert_eq!(parse_decimal256_str(&nines, 75, 0), None);
        assert_eq!(parse_decimal256_str(&nines, 76, 1), None);
    }

    /// As in columns of integers, where `007` is not 7.
    #[test]
    fn decimals_are_written_like_numbers() {
        for (text, want) in [
            ("0", Some(0)),
            // The same number, as floats are printed.
            ("-0", Some(0)),
            ("-0.00", Some(0)),
            ("-7", Some(-700)),
            ("7.5", Some(750)),
            (".5", Some(50)),
            ("5.", Some(500)),
            ("007", None),
            ("-07", None),
            ("00", None),
            ("-00", None),
            ("+7", None),
            (" 7", Some(700)),
            ("7.5 ", Some(750)),
            ("7 .5", None),
            ("1e 2", None),
        ] {
            assert_eq!(parse_decimal128_str(text, 5, 2), want, "{text:?}");
        }
    }

    #[test]
    fn dates_must_exist() {
        for (text, want) in [
            ("1970-01-01", Some(0)),
            ("1969-12-31", Some(-1)),
            ("2024-02-29", Some(19_782)),
            ("2000-02-29", Some(11_016)),
            ("2024-12-31", Some(20_088)),
            ("2024-5-1", Some(19_844)),
            ("0000-01-01", Some(-719_528)),
            // As the exports write them.
            ("-001-12-31", Some(-719_529)),
            ("10000-01-01", Some(2_932_897)),
            ("2023-02-29", None),
            ("1900-02-29", None),
            ("2024-02-30", None),
            ("2024-04-31", None),
            ("2024-01-32", None),
            ("2024-01-00", None),
            ("2024-13-01", None),
            ("2024-00-01", None),
            // The year is missing, or its century.
            ("05-01", None),
            ("24-05-01", None),
            ("5-1-24", None),
            ("2024-+5-01", None),
            ("2024-005-01", None),
            ("2024--5-01", None),
            ("20240501", None),
            ("", None),
        ] {
            assert_eq!(date_string_to_days(text), want, "{text:?}");
        }
    }

    #[test]
    fn times_and_durations_are_read_in_their_unit() {
        for (text, unit, want) in [
            ("23:59:59", TimeUnit::Seconds, Some(86_399)),
            ("1:2:3", TimeUnit::Seconds, Some(3_723)),
            ("1:02:03.5", TimeUnit::Millis, Some(3_723_500)),
            ("-100:00:00", TimeUnit::Seconds, Some(-360_000)),
            ("-2562047788015:12:55.808", TimeUnit::Millis, Some(i64::MIN)),
            ("00:00:00.5", TimeUnit::Seconds, None),
            // No number is a leap second.
            ("23:59:60", TimeUnit::Seconds, None),
            ("23:60:00", TimeUnit::Seconds, None),
            ("12:30:005", TimeUnit::Seconds, None),
            ("12:30:05.5e1", TimeUnit::Seconds, None),
            ("12:30:+5", TimeUnit::Seconds, None),
            ("12:30", TimeUnit::Seconds, None),
            ("1:12:30:05", TimeUnit::Seconds, None),
        ] {
            assert_eq!(parse_time(text, unit), want, "{text:?}");
        }
    }

    #[test]
    fn datetimes_are_read_in_their_unit() {
        let day = 1_714_521_600;
        for (text, unit, want) in [
            ("2024-05-01T00:00:00Z", TimeUnit::Seconds, Some(day)),
            (
                "2024-05-01T00:00:00",
                TimeUnit::Micros,
                Some(day * 1_000_000),
            ),
            (
                "2024-05-01T00:00:00.5Z",
                TimeUnit::Millis,
                Some(day * 1_000 + 500),
            ),
            ("1969-12-31T23:59:59.999999Z", TimeUnit::Micros, Some(-1)),
            (
                "1677-09-21T00:12:43.145224192Z",
                TimeUnit::Nanos,
                Some(i64::MIN),
            ),
            ("2024-05-01T00:00:00.0001Z", TimeUnit::Millis, None),
            ("2024-05-01T00:00:00+02:00", TimeUnit::Millis, None),
            ("2024-05-01T25:00:00Z", TimeUnit::Millis, None),
            ("9999-01-01T00:00:00Z", TimeUnit::Nanos, None),
            ("2024-05-01T1:2:3Z", TimeUnit::Seconds, Some(day + 3_723)),
            ("2024-13-01T00:00:00Z", TimeUnit::Millis, None),
            ("2024-02-30T00:00:00Z", TimeUnit::Millis, None),
            ("2024-05-01T24:00:00Z", TimeUnit::Millis, None),
            ("2024-05-01T-1:00:00Z", TimeUnit::Millis, None),
            ("2024-05-01T 1:00:00Z", TimeUnit::Millis, None),
            ("2016-12-31T23:59:60Z", TimeUnit::Millis, None),
            ("2024-05-01T00:00:00.5e1Z", TimeUnit::Millis, None),
            ("日期日期日期日期T00:00:00Z", TimeUnit::Millis, None),
        ] {
            assert_eq!(parse_datetime(text, unit), want, "{text:?}");
        }
    }
}

#[cfg(test)]
mod nested_json_loader_tests {
    use super::*;
    use protium::{ColumnData, DataType, FieldSpec, LogicalColumn, LogicalType};
    use serde_json::json;

    fn v(values: impl IntoIterator<Item = serde_json::Value>) -> Vec<serde_json::Value> {
        values.into_iter().collect()
    }

    // 1. Struct { id: I32, name: Utf8 } over 3 rows.
    #[test]
    fn struct_id_name_three_rows() {
        let lt = LogicalType::Struct {
            fields: vec![
                FieldSpec::new(
                    "id",
                    LogicalType::Primitive {
                        data_type: DataType::I32,
                    },
                    vec![],
                ),
                FieldSpec::new("name", LogicalType::Utf8, vec![]),
            ],
        };
        let rows = v([
            json!({"id": 1, "name": "alice"}),
            json!({"id": 2, "name": "bob"}),
            json!({"id": 3, "name": "carol"}),
        ]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        match lc {
            LogicalColumn::Struct { fields } => {
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].0, "id");
                assert!(
                    matches!(&fields[0].1, LogicalColumn::Primitive(ColumnData::I32(v)) if *v == vec![1, 2, 3])
                );
                assert_eq!(fields[1].0, "name");
                assert!(
                    matches!(&fields[1].1, LogicalColumn::Utf8(v) if *v == vec!["alice", "bob", "carol"])
                );
            }
            other => panic!("expected Struct, got {other:?}"),
        }
    }

    // 2. List<I32> over 3 rows including an empty list.
    #[test]
    fn list_i32_with_empty_row() {
        let lt = LogicalType::List {
            inner: Box::new(LogicalType::Primitive {
                data_type: DataType::I32,
            }),
        };
        let rows = v([json!([1, 2, 3]), json!([]), json!([4, 5])]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        match lc {
            LogicalColumn::List { offsets, values } => {
                assert_eq!(offsets, vec![0, 3, 3, 5]);
                assert!(
                    matches!(values.as_ref(), LogicalColumn::Primitive(ColumnData::I32(v)) if *v == vec![1, 2, 3, 4, 5])
                );
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    // 3. Map<Utf8, I32> over 2 rows.
    #[test]
    fn map_utf8_to_i32_two_rows() {
        let lt = LogicalType::Map {
            key: Box::new(LogicalType::Utf8),
            value: Box::new(LogicalType::Primitive {
                data_type: DataType::I32,
            }),
        };
        let rows = v([json!({"a": 1, "b": 2}), json!({"c": 3})]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        match lc {
            LogicalColumn::Map {
                offsets,
                keys,
                values,
            } => {
                assert_eq!(offsets.len(), 3); // N+1
                assert_eq!(offsets[0], 0);
                assert_eq!(offsets[2], 3); // 2+1=3 total key-value pairs
                // Keys should be strings.
                assert!(matches!(keys.as_ref(), LogicalColumn::Utf8(_)));
                // Values should be I32.
                assert!(matches!(
                    values.as_ref(),
                    LogicalColumn::Primitive(ColumnData::I32(_))
                ));
            }
            other => panic!("expected Map, got {other:?}"),
        }
    }

    // 4. Nullable<List<Utf8>>: one null row and one non-null 2-element list.
    #[test]
    fn nullable_list_of_utf8() {
        let lt = LogicalType::Nullable {
            inner: Box::new(LogicalType::List {
                inner: Box::new(LogicalType::Utf8),
            }),
        };
        let rows = v([serde_json::Value::Null, json!(["hello", "world"])]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        match lc {
            LogicalColumn::Nullable { present, value } => {
                assert_eq!(present, vec![false, true]);
                match value.as_ref() {
                    LogicalColumn::List { offsets, values } => {
                        assert_eq!(offsets, &vec![0, 2]);
                        assert!(
                            matches!(values.as_ref(), LogicalColumn::Utf8(v) if *v == vec!["hello", "world"])
                        );
                    }
                    other => panic!("expected List inside Nullable, got {other:?}"),
                }
            }
            other => panic!("expected Nullable, got {other:?}"),
        }
    }

    // 5. Struct { tags: List<Utf8>, score: Nullable<F64> } — composition test.
    #[test]
    fn struct_with_list_and_nullable_f64() {
        let lt = LogicalType::Struct {
            fields: vec![
                FieldSpec::new(
                    "tags",
                    LogicalType::List {
                        inner: Box::new(LogicalType::Utf8),
                    },
                    vec![],
                ),
                FieldSpec::new(
                    "score",
                    LogicalType::Nullable {
                        inner: Box::new(LogicalType::Primitive {
                            data_type: DataType::F64,
                        }),
                    },
                    vec![],
                ),
            ],
        };
        let rows = v([
            json!({"tags": ["rust", "fast"], "score": 9.5}),
            json!({"tags": [], "score": null}),
            json!({"tags": ["slow"], "score": 3.15}),
        ]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        match lc {
            LogicalColumn::Struct { fields } => {
                // Check tags field.
                assert!(matches!(&fields[0].1, LogicalColumn::List { .. }));
                // Check score field.
                match &fields[1].1 {
                    LogicalColumn::Nullable { present, value } => {
                        assert_eq!(present, &vec![true, false, true]);
                        assert!(
                            matches!(value.as_ref(), LogicalColumn::Primitive(ColumnData::F64(v)) if v.len() == 2)
                        );
                    }
                    other => panic!("expected Nullable<F64>, got {other:?}"),
                }
            }
            other => panic!("expected Struct, got {other:?}"),
        }
    }

    // 6. Schema mismatch error: feed a Number where Schema says Struct.
    #[test]
    fn mismatch_number_for_struct_is_error() {
        let lt = LogicalType::Struct {
            fields: vec![FieldSpec::new(
                "x",
                LogicalType::Primitive {
                    data_type: DataType::I32,
                },
                vec![],
            )],
        };
        let rows = v([json!(42)]);
        let result = json_values_to_logical_column(&rows, &lt);
        assert!(
            result.is_err(),
            "expected error for number where Struct required"
        );
        let msg = result.unwrap_err().to_string();
        // Error bubbles up from the field projection — "inside Struct field" context.
        assert!(
            msg.contains("Primitive")
                || msg.contains("null")
                || msg.contains("Struct")
                || msg.contains("inside"),
            "error should mention the type mismatch: {msg}"
        );
    }

    // 7. Flat Primitive round-trip.
    #[test]
    fn flat_primitive_json_values() {
        let lt = LogicalType::Primitive {
            data_type: DataType::I64,
        };
        let rows = v([json!(1), json!(2), json!(3)]);
        let lc = json_values_to_logical_column(&rows, &lt).unwrap();
        assert!(matches!(lc, LogicalColumn::Primitive(ColumnData::I64(v)) if v == vec![1, 2, 3]));
    }
}
