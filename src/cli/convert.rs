//! `protium convert` — bidirectional conversion between `.protium` and external formats.
//!
//! # Supported formats
//!
//! | Name | Extensions | Read | Write |
//! |---|---|---|---|
//! | `csv` | `.csv` | Yes | Yes |
//! | `json` | `.json`, `.ndjson` | Yes | Yes |
//! | `parquet` | `.parquet` | Yes | Yes |
//! | `avro` | `.avro` | Yes | Yes |
//! | `avsc` | `.avsc` | Yes (schema-only) | No |
//! | `ber` | `.ber`, `.der` | Yes, with `--asn1` | No |
//! | `protium` | `.protium` | Yes | Yes |
//!
//! # Direction inference
//!
//! Direction is determined by the `--from` / `--to` flag pair, or inferred from
//! file extensions when the flags are omitted.
//!
//! - `from == protium, to != protium` → export (`.protium` → external format)
//! - `from != protium, to == protium` → import (external format → `.protium`)
//! - Both `protium` → error
//! - Neither `protium` → error

use std::collections::HashMap;
use std::fs::File;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, bail};
use protium::catalog::{Catalog, schema_hash};
use protium::schema::asn1::BerDecoder;
use protium::{
    CoderRegistry, ColumnData, DEFAULT_STRIPE_ROWS, LogicalColumn, LogicalType, ProtiumWriter,
    Schema,
};

// ---------------------------------------------------------------------------
// Format enum
// ---------------------------------------------------------------------------

/// A recognised format name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fmt {
    Csv,
    Json,
    Parquet,
    /// Avro schema (`.avsc`). Import only; export produces a clear error.
    AvroSchema,
    /// Avro Object Container Format (`.avro`). Both import and export supported.
    Avro,
    /// Records in BER or DER. Import only, with the ASN.1 modules that describe them.
    Ber,
    Protium,
}

impl Fmt {
    /// Parse a user-supplied format string (case-insensitive).
    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "json" | "ndjson" => Ok(Self::Json),
            "parquet" => Ok(Self::Parquet),
            "avsc" => Ok(Self::AvroSchema),
            "avro" => Ok(Self::Avro),
            "ber" | "der" => Ok(Self::Ber),
            "protium" => Ok(Self::Protium),
            other => bail!(
                "convert: unknown format '{other}'; \
                 supported formats are: csv, json, ndjson, parquet, avro, ber, der, protium"
            ),
        }
    }

    /// Infer format from a file extension.
    fn from_path(path: &Path) -> anyhow::Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "csv" => Ok(Self::Csv),
            "json" | "ndjson" => Ok(Self::Json),
            "parquet" => Ok(Self::Parquet),
            "avsc" => Ok(Self::AvroSchema),
            "avro" => Ok(Self::Avro),
            "ber" | "der" => Ok(Self::Ber),
            "protium" => Ok(Self::Protium),
            other => bail!(
                "convert: cannot infer format from extension '.{other}'; \
                 use --from or --to to specify the format. \
                 Supported formats: csv, json, ndjson, parquet, avro, ber, der, protium"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Options for the `convert` subcommand.
///
/// Bundled to keep [`run`]'s argument count within clippy's limit.
#[derive(Clone, Copy)]
pub struct ConvertOptions<'a> {
    pub input: &'a Path,
    pub schema_path: Option<&'a Path>,
    /// Fail if the input does not fit the schema of `schema_path`, instead of changing
    /// the types in it.
    pub strict_schema: bool,
    /// Measure encodings on a sample instead of using the defaults (import only).
    pub optimize: bool,
    pub output: &'a Path,
    pub from_flag: Option<&'a str>,
    pub to_flag: Option<&'a str>,
    pub catalog_dir: Option<&'a Path>,
    /// CSV-only: error on List/Map/Union types instead of JSON-stringifying them.
    pub csv_strict: bool,
    /// Split the output into stripes of at most this many rows (0 = single stripe)
    /// instead of [`DEFAULT_STRIPE_ROWS`].
    pub stripe_rows: Option<usize>,
    /// Columns to write Bloom filters for (import only).
    pub bloom: &'a [String],
    /// Groups of columns that repeat together, instead of those of the schema (import
    /// only).
    pub groups: &'a [Vec<String>],
    /// CSV field delimiter byte. Default: `b','`. Ignored for non-CSV inputs.
    pub delimiter: u8,
    /// Texts that mean null instead of the usual ones (CSV import only).
    pub null_values: &'a [String],
    /// ASN.1 modules, as files and directories (BER import only).
    pub asn1: &'a [PathBuf],
    /// The ASN.1 type of the records (BER import only).
    pub type_name: Option<&'a str>,
    /// Leave out values that the modules do not define (BER import only).
    pub skip_unknown: bool,
    /// ASN.1 types of times and numbers to keep as bytes (BER import only).
    pub raw: &'a [String],
    /// Write a file for every kind of record (BER import only).
    pub split: bool,
}

impl ConvertOptions<'_> {
    /// The rows of a stripe. All rows are in one stripe if there are fewer.
    pub fn rows_per_stripe(&self) -> usize {
        match self.stripe_rows {
            None => DEFAULT_STRIPE_ROWS,
            Some(0) => usize::MAX,
            Some(rows) => rows,
        }
    }
}

/// Run the `convert` subcommand.
///
/// Resolves direction from `--from` / `--to` flags or file extensions, then
/// dispatches to the appropriate import or export path.
///
/// When `opts.catalog_dir` is `Some`:
/// - If converting external → `.protium`, writes a catalog-mode file and adds its schema to
///   the catalog, which is created if it does not exist.
/// - If converting `.protium` → external, looks for the schemas of catalog-mode inputs there.
/// - If neither side is `.protium`, prints a warning and continues without using the
///   catalog.
///
/// `opts.csv_strict` applies only when `to == Csv`. When `true`, List/Map/Union
/// columns produce an error instead of being JSON-stringified. Struct columns
/// always flatten to dotted sub-columns regardless of this flag.
pub fn run(opts: ConvertOptions<'_>) -> anyhow::Result<()> {
    let ConvertOptions {
        input,
        schema_path,
        strict_schema,
        optimize,
        output,
        from_flag,
        to_flag,
        catalog_dir,
        csv_strict,
        stripe_rows,
        bloom,
        groups,
        delimiter,
        null_values,
        asn1,
        type_name,
        skip_unknown,
        raw,
        split,
    } = opts;

    // Resolve from / to formats.
    let from = if let Some(f) = from_flag {
        Fmt::from_str(f)?
    } else {
        Fmt::from_path(input)?
    };

    let to = if let Some(t) = to_flag {
        Fmt::from_str(t)?
    } else {
        Fmt::from_path(output)?
    };

    let ber_options =
        !asn1.is_empty() || type_name.is_some() || skip_unknown || !raw.is_empty() || split;
    if from != Fmt::Ber && ber_options {
        bail!(
            "--asn1, --type, --skip-unknown, --raw and --split are only for BER inputs (--from ber)"
        );
    }

    // Validate direction.
    match (from, to) {
        (Fmt::Protium, Fmt::Protium) => {
            bail!("convert: both --from and --to resolve to .protium; nothing to do")
        }
        (f, t) if f != Fmt::Protium && t != Fmt::Protium => {
            // Neither side is .protium — warn about --catalog if provided.
            if catalog_dir.is_some() {
                eprintln!("warning: --catalog has no effect when neither side is .protium");
            }
            bail!(
                "convert: neither --from nor --to is .protium; convert to .protium first, and \
                 then to the other format"
            )
        }
        (Fmt::Protium, to_fmt) => {
            // Export: .protium → external format.
            if schema_path.is_some() {
                eprintln!(
                    "warning: --schema is ignored when exporting from .protium: \
                     the file has its own schema"
                );
            }
            if strict_schema {
                eprintln!("warning: --strict-schema has no effect when exporting from .protium");
            }
            if optimize {
                eprintln!("warning: --optimize has no effect when exporting from .protium");
            }
            if stripe_rows.is_some() {
                eprintln!("warning: --stripe-rows has no effect when exporting from .protium");
            }
            if !bloom.is_empty() {
                eprintln!("warning: --bloom has no effect when exporting from .protium");
            }
            if !groups.is_empty() {
                eprintln!("warning: --group has no effect when exporting from .protium");
            }
            if !null_values.is_empty() {
                eprintln!("warning: --null-value has no effect when exporting from .protium");
            }
            export_protium(input, to_fmt, output, catalog_dir, csv_strict, delimiter)
        }
        (from_fmt, Fmt::Protium) => {
            // Import: external format → .protium.
            import_to_protium(opts, from_fmt)
        }
        _ => unreachable!(),
    }
}

// ---------------------------------------------------------------------------
// Import path (external → .protium)
// ---------------------------------------------------------------------------

fn import_to_protium(opts: ConvertOptions<'_>, from_fmt: Fmt) -> anyhow::Result<()> {
    let ConvertOptions {
        input,
        schema_path,
        strict_schema,
        optimize,
        output,
        catalog_dir,
        bloom,
        groups,
        delimiter,
        null_values,
        ..
    } = opts;
    let stripe_rows = opts.rows_per_stripe();

    // Validate that the input format can be imported.
    if from_fmt == Fmt::Protium {
        bail!("convert: --from protium with --to protium is not meaningful");
    }
    // The catalog is only needed at the end, which is late for finding a wrong path.
    if let Some(dir) = catalog_dir.filter(|dir| dir.exists()) {
        super::reader::open_catalog(dir)?;
    }

    // Map Fmt → the loader's Format.
    let loader_fmt = match from_fmt {
        Fmt::Csv => super::loader::Format::Csv,
        Fmt::Json => super::loader::Format::Json,
        Fmt::Parquet => super::loader::Format::Parquet,
        Fmt::AvroSchema => super::loader::Format::AvroSchema,
        Fmt::Avro => super::loader::Format::Avro,
        Fmt::Ber => super::loader::Format::Ber,
        Fmt::Protium => unreachable!(),
    };

    let decoder = match from_fmt {
        Fmt::Ber => Some(ber_decoder(&opts)?),
        _ => None,
    };
    super::loader::check_null_values(null_values, loader_fmt)?;
    if let (true, Some(decoder)) = (opts.split, &decoder) {
        return super::split::run(&opts, decoder);
    }

    // Finding types or encodings takes another pass, and typed files are opened twice.
    let advice = match from_fmt {
        Fmt::Csv | Fmt::Json if schema_path.is_some() => None,
        Fmt::Ber if !optimize => None,
        Fmt::Csv | Fmt::Json => Some(
            "Make a schema first with infer-schema or optimize-schema and pass it with --schema",
        ),
        _ => Some(super::loader::SAVE_INPUT),
    };
    if let Some(advice) = advice {
        super::loader::check_reads_again(input, advice)?;
    }

    // Resolve schema.
    let mut given = schema_path.map(load_schema_file).transpose()?;
    // What is given with the command is used instead of what the schema says.
    let null_values = match &mut given {
        Some(schema) if null_values.is_empty() => schema.null_values.clone(),
        Some(schema) => {
            schema.null_values = null_values.to_vec();
            null_values.to_vec()
        }
        None => null_values.to_vec(),
    };
    let load_opts = super::loader::LoadOptions {
        delimiter,
        null_values: &null_values,
        ber: decoder.as_ref(),
    };
    let schema = if let Some(schema) = given {
        schema
    } else if optimize {
        let rows = optimize_sample_rows(stripe_rows);
        super::optimize_schema::optimize(&[input], loader_fmt, &load_opts, rows, None)?
    } else {
        super::loader::infer_schema_for_fmt(input, loader_fmt, &load_opts)?
    };

    // Checked before the output file is created, so that a misspelled name does
    // not replace an existing file.
    if let Some(name) = bloom.iter().find(|n| schema.column_index(n).is_none()) {
        bail!("convert: --bloom column '{name}' is not in the schema");
    }
    let schema = match groups {
        [] => schema,
        groups => schema.with_column_groups(groups.to_vec()),
    };
    schema.validate().context("--group")?;

    let import = |schema: &Schema| {
        let mut left_out = Vec::new();
        write_output(output, |out| {
            let mut writer = open_writer(out, schema, catalog_dir, bloom)?;
            left_out = import_rows(
                &mut writer,
                input,
                loader_fmt,
                schema,
                stripe_rows,
                &load_opts,
            )
            .with_context(|| format!("loading data from '{}'", input.display()))?;
            if strict_schema && !left_out.is_empty() {
                bail!(
                    "'{}' has columns that the schema does not have: {}",
                    input.display(),
                    left_out.join(", ")
                );
            }
            writer.finish().context("finalising .protium file")?;
            add_to_catalog(schema, catalog_dir)
        })?;
        Ok(left_out)
    };
    let replaceable = Output::new(output).replaceable();
    let may_widen = !strict_schema
        && match from_fmt {
            // The types come from the ASN.1 modules, not from a sample.
            Fmt::Ber => false,
            // Decimals can have more digits than the file declares.
            Fmt::Avro | Fmt::Parquet => schema_path.is_some() || replaceable,
            _ => schema_path.is_some(),
        };
    // To find other types, the input is read again.
    let can_widen = may_widen && !super::loader::reads_once(input);
    let widen = || {
        super::widen::widen(input, loader_fmt, &load_opts, &schema)
            .with_context(|| format!("loading data from '{}'", input.display()))
    };
    let left_out = if can_widen && !replaceable {
        // What is written to a pipe cannot be taken back.
        import(&widen()?.unwrap_or(schema.clone()))?
    } else {
        match import(&schema) {
            Err(e) if can_widen => match widen()? {
                Some(wider) => import(&wider)?,
                None => return Err(e),
            },
            Err(e) if may_widen && e.is::<super::loader::Misfit>() => bail!(
                "{e:#}. The type cannot be changed, because '{}' can be read only once. \
                 Correct the schema, or save the input to a file first",
                input.display()
            ),
            result => result?,
        }
    };
    if !left_out.is_empty() {
        eprintln!(
            "warning: left out, because the schema does not have them: {}",
            left_out.join(", ")
        );
    }
    print_written(output, None);
    Ok(())
}

/// Write all rows of `input`. Returns the columns that `schema` does not have.
fn import_rows(
    writer: &mut ProtiumWriter<File>,
    input: &Path,
    fmt: super::loader::Format,
    schema: &Schema,
    stripe_rows: usize,
    opts: &super::loader::LoadOptions<'_>,
) -> anyhow::Result<Vec<String>> {
    let mut first_chunk = true;
    let mut write = |chunk| {
        if !first_chunk {
            writer.finish_stripe().context("finishing stripe")?;
        }
        first_chunk = false;
        write_columns(writer, chunk)
    };
    super::loader::load_data_chunked(input, fmt, schema, stripe_rows, opts, &mut write)
}

fn ber_decoder(opts: &ConvertOptions<'_>) -> anyhow::Result<BerDecoder> {
    if opts.asn1.is_empty() {
        bail!(super::loader::BER_NEEDS_MODULES);
    }
    let (mut modules, type_name) = super::asn1::load(opts.asn1, opts.type_name)?;
    for name in opts.raw {
        modules.keep_bytes(name).context("--raw")?;
    }
    Ok(modules
        .ber_decoder(&type_name)?
        .skip_unknown(opts.skip_unknown))
}

/// Rows on which `--optimize` measures encodings: about one stripe, because a
/// dictionary that pays off in a large stripe can cost space in a small one.
/// Fewer than 10,000 rows say too little about the data.
pub fn optimize_sample_rows(stripe_rows: usize) -> usize {
    stripe_rows.clamp(10_000, super::optimize_schema::SAMPLE_ROWS)
}

/// Let `write` create the output, and put it in its place when it is complete. After a
/// failure, a file that was there is as it was.
pub fn write_output(
    output: &Path,
    write: impl FnOnce(&Output) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let output = Output::new(output);
    write(&output)?;
    output.commit()
}

/// The temporary files of all outputs, for [`delete_temporary_files`].
static TEMPORARY_FILES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Delete what is not complete. A panic ends the program without dropping its [`Output`]s.
pub fn delete_temporary_files() {
    if let Ok(files) = TEMPORARY_FILES.try_lock() {
        for file in files.iter() {
            let _ = std::fs::remove_file(file);
            // `COPY` writes a large result under this name first.
            let mut part = file.clone().into_os_string();
            part.push("#1");
            let _ = std::fs::remove_file(part);
        }
    }
}

/// A file that is written under a temporary name next to its own, and moved there by
/// [`Output::commit`]. Without that, the temporary file is deleted.
pub struct Output {
    /// The name that the user gave.
    path: PathBuf,
    target: PathBuf,
    temporary: Option<PathBuf>,
}

impl Output {
    pub fn new(path: &Path) -> Self {
        // Write through symbolic links, not over them.
        let target = follow_links(path);
        // Pipes and devices cannot be replaced.
        let replaceable =
            !is_open(&target) && std::fs::metadata(&target).map_or(true, |m| m.is_file());
        let temporary = target.file_name().filter(|_| replaceable).map(|name| {
            // The name can be as long as the system allows, so nothing can be added to it.
            let hash = blake3::hash(name.as_encoded_bytes()).to_hex();
            let process = std::process::id();
            target.with_file_name(format!(".protium-{}-{process}.tmp", &hash[..16]))
        });
        if let Ok(mut files) = TEMPORARY_FILES.lock() {
            files.extend(temporary.clone());
        }
        Self {
            path: path.to_owned(),
            target,
            temporary,
        }
    }

    /// Whether a failure leaves what was there before.
    fn replaceable(&self) -> bool {
        self.temporary.is_some()
    }

    /// The file to write to until [`Self::commit`], if there is one.
    #[cfg(feature = "datafusion")]
    pub fn temporary(&self) -> Option<&Path> {
        self.temporary.as_deref()
    }

    pub fn create(&self) -> anyhow::Result<File> {
        self.open()
            .with_context(|| format!("creating output file '{}'", self.path.display()))
    }

    fn open(&self) -> std::io::Result<File> {
        if self.target == Path::new("/dev/stdout") {
            // Opened by its name, the file behind it would be emptied.
            return Ok(std::io::stdout().as_fd().try_clone_to_owned()?.into());
        }
        let Some(temporary) = &self.temporary else {
            return File::create(&self.target);
        };
        // A write-protected file can be replaced, but should not be.
        match File::options().write(true).open(&self.target) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => File::create(temporary),
        }
    }

    pub fn commit(mut self) -> anyhow::Result<()> {
        let Some(temporary) = &self.temporary else {
            return Ok(());
        };
        if let Ok(existing) = std::fs::metadata(&self.target) {
            std::fs::set_permissions(temporary, existing.permissions())?;
        }
        let moved = match std::fs::rename(temporary, &self.target) {
            // The file is mounted there, as containers do it. Only its content can change.
            Err(e) if e.kind() == ErrorKind::ResourceBusy => {
                std::fs::copy(temporary, &self.target).and_then(|_| std::fs::remove_file(temporary))
            }
            result => result,
        };
        moved.with_context(|| format!("creating output file '{}'", self.path.display()))?;
        self.temporary = None;
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(temporary) = &self.temporary {
            // The error that led here is the one to report.
            let _ = std::fs::remove_file(temporary);
        }
    }
}

/// The file to which the symbolic links of `path` lead. It does not have to exist yet.
fn follow_links(path: &Path) -> PathBuf {
    let mut target = path.to_owned();
    // Links can lead in a circle. Linux gives up after 40 as well.
    for _ in 0..40 {
        match target.read_link() {
            Ok(link) if !is_open(&target) => target.set_file_name(link),
            _ => break,
        }
    }
    target
}

/// Whether `path` stands for a device or for what is open already, such as `/dev/stdout`. The
/// shell can have opened a file for that, to which other programs write as well.
fn is_open(path: &Path) -> bool {
    path.starts_with("/proc") || path.starts_with("/dev") && !path.starts_with("/dev/shm")
}

pub fn print_written(path: &Path, rows: Option<usize>) {
    match rows {
        Some(rows) => eprintln!("wrote '{}' ({rows} rows)", path.display()),
        None => eprintln!("wrote '{}'", path.display()),
    }
}

/// A writer for `output`. With a catalog, the file has only the hash of its schema, and
/// [`add_to_catalog`] must follow.
pub fn open_writer(
    output: &Output,
    schema: &Schema,
    catalog_dir: Option<&Path>,
    bloom: &[String],
) -> anyhow::Result<ProtiumWriter<File>> {
    let registry = CoderRegistry::default();
    let file = output.create()?;
    let writer = match catalog_dir {
        Some(_) => schema_hash(schema).and_then(|hash| {
            ProtiumWriter::with_catalog_ref(file, schema.clone(), hash, &registry)
        }),
        None => ProtiumWriter::new(file, schema.clone(), &registry),
    };
    let writer = writer.with_context(|| format!("writing '{}'", output.path.display()))?;
    writer.with_bloom_filters(bloom).context("--bloom")
}

/// Add the schema of a file to the catalog, if there is one: after the file is complete, so
/// that a failure leaves the catalog as it was, and before [`Output::commit`], so that
/// nobody sees a file without its schema.
pub fn add_to_catalog(schema: &Schema, catalog_dir: Option<&Path>) -> anyhow::Result<()> {
    if let Some(dir) = catalog_dir {
        Catalog::open(dir)
            .and_then(|catalog| catalog.add_schema(schema))
            .with_context(|| format!("adding the schema to the catalog '{}'", dir.display()))?;
    }
    Ok(())
}

pub fn write_columns(
    writer: &mut ProtiumWriter<File>,
    data: Vec<(String, LogicalType, LogicalColumn)>,
) -> anyhow::Result<()> {
    let (names, columns): (Vec<_>, Vec<_>) = data.into_iter().map(|(n, _, c)| (n, c)).unzip();
    let columns = names.iter().zip(columns);
    let columns = columns.map(|(name, column)| (name.as_str(), || Ok(column)));
    writer
        .write_columns(columns.collect())
        .context("writing columns")
}

// ---------------------------------------------------------------------------
// Export path (.protium → external)
// ---------------------------------------------------------------------------

fn export_protium(
    input: &Path,
    to_fmt: Fmt,
    output: &Path,
    catalog_dir: Option<&Path>,
    csv_strict: bool,
    delimiter: u8,
) -> anyhow::Result<()> {
    let mut reader = super::reader::open(input, catalog_dir)?;

    let schema = reader.schema().clone();
    let columns: HashMap<String, protium::LogicalColumn> = reader
        .read_all()
        .with_context(|| format!("reading columns from '{}'", input.display()))?;

    write_output(output, |out| {
        match to_fmt {
            Fmt::Csv => {
                let out_file = out.create()?;
                let opts = protium::schema::csv::CsvWriteOptions {
                    strict: csv_strict,
                    delimiter,
                };
                protium::schema::csv::write_csv_with_options(&schema, &columns, out_file, &opts)
                    .with_context(|| format!("writing CSV to '{}'", output.display()))?;
            }
            Fmt::Json => {
                let out_file = out.create()?;
                protium::schema::json::write_json(&schema, &columns, out_file)
                    .with_context(|| format!("writing JSON to '{}'", output.display()))?;
            }
            Fmt::Parquet => {
                let out_file = out.create()?;
                protium::schema::parquet::write_parquet(&schema, &columns, out_file)
                    .with_context(|| format!("writing Parquet to '{}'", output.display()))?;
            }
            Fmt::AvroSchema => {
                bail!("convert: .avsc files have only a schema and no rows; use --to avro");
            }
            Fmt::Avro => {
                let out_file = out.create()?;
                protium::schema::write_avro(&schema, &columns, out_file)
                    .with_context(|| format!("writing Avro to '{}'", output.display()))?;
            }
            Fmt::Ber => bail!("convert: writing BER is not supported"),
            Fmt::Protium => unreachable!(),
        }
        Ok(())
    })?;

    if matches!(to_fmt, Fmt::Csv | Fmt::Json) {
        let is_json = to_fmt == Fmt::Json;
        let names = schema.columns.iter().map(|spec| spec.name.as_str());
        let names = names.filter(|&name| columns.get(name).is_some_and(|c| loses_nan(c, is_json)));
        let names: Vec<&str> = names.collect();
        if !names.is_empty() {
            eprintln!(
                "warning: null instead of NaN and infinity, which JSON does not have: {}",
                names.join(", ")
            );
        }
    }
    eprintln!("wrote '{}'", output.display());
    Ok(())
}

/// Whether `column` has NaN or infinity in a place where the output has JSON: everywhere if
/// `is_json`, otherwise in the lists, maps and unions of a CSV file.
fn loses_nan(column: &LogicalColumn, is_json: bool) -> bool {
    use LogicalColumn as C;
    let any = |columns: &[(String, C)], is_json| columns.iter().any(|(_, c)| loses_nan(c, is_json));
    match column {
        C::Primitive(ColumnData::F16(v)) => is_json && v.iter().any(|x| !x.is_finite()),
        C::Primitive(ColumnData::F32(v)) => is_json && v.iter().any(|x| !x.is_finite()),
        C::Primitive(ColumnData::F64(v)) => is_json && v.iter().any(|x| !x.is_finite()),
        C::Nullable { value, .. } => loses_nan(value, is_json),
        C::Dictionary { dictionary, .. } => loses_nan(dictionary, is_json),
        C::Struct { fields } => any(fields, is_json),
        C::List { values, .. } => loses_nan(values, true),
        C::Map { keys, values, .. } => loses_nan(keys, true) || loses_nan(values, true),
        C::Union { variants, .. } => any(variants, true),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Load a schema from a JSON file on disk.
fn load_schema_file(path: &Path) -> anyhow::Result<Schema> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading schema file '{}'", path.display()))?;
    Schema::from_json(&bytes)
        .with_context(|| format!("parsing schema JSON from '{}'", path.display()))
}
