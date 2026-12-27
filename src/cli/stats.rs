//! `protium stats` — file size and value statistics for a `.protium` file.
//!
//! Everything comes from the metadata of the file, so this is fast for large files too. Only
//! the data of files that were written without statistics is read. Supports markdown table
//! output (default) and machine-readable JSON output.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use anyhow::Context;
use protium::{ColumnSpec, LogicalType, MinMaxValue, ProtiumReader};

use super::stdout::print;
use super::widen::is_flat;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Run the `stats` subcommand.
///
/// Reads `path` and prints either a markdown table (default) or JSON to stdout.
/// With `no_values`, the smallest and largest values are left out. `catalog_dir` is only
/// needed for files in catalog mode.
pub fn run(
    path: &Path,
    no_values: bool,
    as_json: bool,
    catalog_dir: Option<&Path>,
) -> anyhow::Result<()> {
    let mut reader = super::reader::open(path, catalog_dir)?;

    // Gather structural metadata. This does not read any column data.
    let reading = || format!("reading '{}'", path.display());
    let bloom_filter_bytes = reader.bloom_filter_bytes().with_context(reading)?;
    let shared_bytes = reader.shared_bytes().with_context(reading)?;
    let col_byte_sizes = reader.column_byte_sizes().with_context(reading)?;
    let meta = FileMeta {
        path: path.display().to_string(),
        format_version: reader.version_str().to_string(),
        written_by: reader.written_by().to_string(),
        row_count: reader.row_count(),
        stripe_count: reader.stripe_count(),
        region: reader.region_sizes(),
        bloom_filter_bytes,
        shared_bytes,
        group_bytes: reader.group_bytes(),
        groups: column_groups(&reader),
    };
    let mut schema = reader.schema().clone();
    schema.columns.retain(|spec| match &spec.logical_type {
        LogicalType::Unknown { reason } => {
            let name = &spec.name;
            eprintln!("warning: column '{name}' has a type that is not known: {reason}");
            false
        }
        _ => true,
    });

    if meta.row_count == 0 || meta.stripe_count == 0 {
        return if as_json {
            print_json(&meta, &[])
        } else {
            print(|out| write_empty(out, &meta))
        };
    }

    let columns = col_byte_sizes.into_iter().zip(&schema.columns);
    let col_stats: Vec<ColumnStats> = columns
        .map(|((name, bytes), spec)| {
            // Only JSON output shows how many rows are not null.
            let values = match no_values && !as_json {
                true => Ok(ColumnValues::default()),
                false => column_values(&mut reader, spec, !no_values),
            };
            let values = values.unwrap_or_else(|e| {
                eprintln!("warning: the values of column '{name}' are not known: {e}");
                ColumnValues::default()
            });
            ColumnStats {
                type_str: fmt_logical_type(&spec.logical_type),
                name,
                bytes,
                values,
            }
        })
        .collect();

    // Render output.
    if as_json {
        print_json(&meta, &col_stats)
    } else {
        print(|out| write_markdown(out, &meta, &col_stats))
    }
}

// ---------------------------------------------------------------------------
// File metadata bundle (reduces argument counts on rendering functions)
// ---------------------------------------------------------------------------

/// File-level metadata gathered at open time, used by rendering functions.
struct FileMeta {
    path: String,
    format_version: String,
    written_by: String,
    row_count: u64,
    stripe_count: usize,
    /// `(header_bytes, body_bytes, footer_bytes)` from [`ProtiumReader::region_sizes`].
    region: (u64, u64, u64),
    /// Bloom filters, which [`ProtiumReader::region_sizes`] counts as body.
    bloom_filter_bytes: u64,
    /// See [`ProtiumReader::shared_bytes`].
    shared_bytes: u64,
    /// See [`ProtiumReader::group_bytes`].
    group_bytes: u64,
    /// The columns of every group, and in how many stripes it is used.
    groups: Vec<(Vec<String>, usize)>,
}

fn column_groups(reader: &ProtiumReader<File>) -> Vec<(Vec<String>, usize)> {
    let mut out: Vec<(Vec<String>, usize)> = Vec::new();
    for stripe in 0..reader.stripe_count() {
        for (names, _) in reader.stripe_column_groups(stripe) {
            match out.iter_mut().find(|(known, _)| *known == names) {
                Some((_, stripes)) => *stripes += 1,
                None => out.push((names.into_iter().map(str::to_owned).collect(), 1)),
            }
        }
    }
    out
}

fn groups_to_json(meta: &FileMeta) -> serde_json::Value {
    let groups = meta.groups.iter();
    groups
        .map(|(columns, stripes)| serde_json::json!({ "columns": columns, "stripes": stripes }))
        .collect()
}

impl FileMeta {
    fn size_bytes(&self) -> u64 {
        self.region.0 + self.region.1 + self.region.2
    }
    fn header_bytes(&self) -> u64 {
        self.region.0
    }
    /// Encoded column data.
    fn body_bytes(&self) -> u64 {
        self.region.1.saturating_sub(self.bloom_filter_bytes)
    }
    fn footer_bytes(&self) -> u64 {
        self.region.2
    }
}

// ---------------------------------------------------------------------------
// Column statistics computation
// ---------------------------------------------------------------------------

/// What is known about a column.
struct ColumnStats {
    name: String,
    type_str: String,
    bytes: u64,
    values: ColumnValues,
}

/// What is known about the values of a column.
#[derive(Default)]
struct ColumnValues {
    /// Rows that are not null. `None` if they cannot be counted.
    non_null: Option<u64>,
    /// `None` if there is no such value, or if it is left out.
    min: Option<MinMaxValue>,
    max: Option<MinMaxValue>,
}

/// Count the rows of a column that are not null and, if `min_max` is set, find its smallest
/// and largest value.
fn column_values(
    reader: &mut ProtiumReader<File>,
    spec: &ColumnSpec,
    min_max: bool,
) -> protium::Result<ColumnValues> {
    let nullable = matches!(spec.logical_type, LogicalType::Nullable { .. });
    let min_max = min_max && !is_nested(&spec.logical_type);
    let stripes = match nullable || min_max {
        true => reader.stripe_count(),
        false => 0,
    };
    let mut nulls = 0u64;
    let (mut min, mut max) = (None, None);
    for stripe in 0..stripes {
        let mut leaves = reader.stripe_column_stats(stripe, &spec.name)?;
        if leaves.iter().any(|leaf| leaf.null_count.is_none()) {
            leaves = reader.compute_stripe_column_stats(stripe, &spec.name)?;
        }
        if nullable {
            // The null flags come first. Nulls in other leaves are inside of a value.
            let flags = leaves.first().and_then(|flags| flags.null_count);
            nulls = nulls.saturating_add(flags.unwrap_or(0));
        }
        if min_max {
            // Only one leaf has a smallest and a largest value.
            for leaf in leaves {
                let smaller = min.into_iter().chain(leaf.min);
                min = smaller.min_by(MinMaxValue::total_cmp);
                let larger = max.into_iter().chain(leaf.max);
                max = larger.max_by(MinMaxValue::total_cmp);
            }
        }
    }
    Ok(ColumnValues {
        non_null: Some(reader.row_count().saturating_sub(nulls)),
        min,
        max,
    })
}

/// Whether the values of a column have several parts, so that none is the smallest one.
fn is_nested(lt: &LogicalType) -> bool {
    match lt {
        LogicalType::Nullable { inner } | LogicalType::Dictionary { inner } => is_nested(inner),
        lt => !is_flat(lt),
    }
}

/// A smallest or largest value as it is printed.
enum StatValue {
    /// An integer, or a date or time as a number of units.
    Integer(i128),
    Float(f64),
    Bool(bool),
    Str(String),
}

fn stat_value(value: &MinMaxValue) -> StatValue {
    match *value {
        MinMaxValue::I8(x) => StatValue::Integer(x.into()),
        MinMaxValue::I16(x) => StatValue::Integer(x.into()),
        MinMaxValue::I32(x) => StatValue::Integer(x.into()),
        MinMaxValue::I64(x) => StatValue::Integer(x.into()),
        MinMaxValue::U8(x) => StatValue::Integer(x.into()),
        MinMaxValue::U16(x) => StatValue::Integer(x.into()),
        MinMaxValue::U32(x) => StatValue::Integer(x.into()),
        MinMaxValue::U64(x) => StatValue::Integer(x.into()),
        MinMaxValue::Date { value, .. }
        | MinMaxValue::Datetime { value, .. }
        | MinMaxValue::Time { value, .. }
        | MinMaxValue::Duration { value, .. } => StatValue::Integer(value.into()),
        MinMaxValue::Bool(x) => StatValue::Bool(x),
        // As a float with 64 bits, 0.1 would be 0.10000000149011612.
        MinMaxValue::F16(x) | MinMaxValue::F32(x) => {
            StatValue::Float(x.to_string().parse().unwrap_or(x.into()))
        }
        MinMaxValue::F64(x) => StatValue::Float(x),
        MinMaxValue::Utf8(ref s) => StatValue::Str(s.clone()),
        MinMaxValue::Binary(ref b) => {
            let start = b.iter().take(12).map(|byte| format!("{byte:02x}"));
            StatValue::Str(format!("<hex:{}>", start.collect::<String>()))
        }
        MinMaxValue::Decimal128 {
            high, low, scale, ..
        } => {
            let v: i128 = ((high as i128) << 64) | (low as u64 as i128);
            StatValue::Str(protium::I256::from(v).to_decimal_string(scale))
        }
        MinMaxValue::Decimal256 { value, scale, .. } => {
            StatValue::Str(value.to_decimal_string(scale))
        }
        MinMaxValue::Uuid(v) => StatValue::Str(protium::format_uuid(v)),
    }
}

/// A float as an integer, if it is one.
fn as_integer(n: f64) -> Option<i64> {
    // i64::MAX as a float is one more, which does not fit.
    (n.trunc() == n && n.abs() < i64::MAX as f64).then_some(n as i64)
}

// ---------------------------------------------------------------------------
// Rendering — empty-file case
// ---------------------------------------------------------------------------

fn write_empty(out: &mut dyn Write, meta: &FileMeta) -> io::Result<()> {
    writeln!(out, "File:     {}", meta.path)?;
    writeln!(out, "Format:   {}", meta.format_version)?;
    writeln!(out, "Writer:   {}", meta.written_by)?;
    writeln!(out, "Size:     {}", fmt_bytes(meta.size_bytes()))?;
    writeln!(out, "  Schema header: {}", fmt_bytes(meta.header_bytes()))?;
    writeln!(out, "  Body:          {}", fmt_bytes(meta.body_bytes()))?;
    if meta.bloom_filter_bytes > 0 {
        writeln!(
            out,
            "  Bloom filters: {}",
            fmt_bytes(meta.bloom_filter_bytes)
        )?;
    }
    writeln!(out, "  Footer:        {}", fmt_bytes(meta.footer_bytes()))?;
    writeln!(out, "Stripes:  {}", meta.stripe_count)?;
    writeln!(out, "Rows:     {}", fmt_number(meta.row_count))?;
    writeln!(out, "\n0 rows; no per-column stats.")
}

// ---------------------------------------------------------------------------
// Rendering — markdown
// ---------------------------------------------------------------------------

fn write_markdown(
    out: &mut dyn Write,
    meta: &FileMeta,
    col_stats: &[ColumnStats],
) -> io::Result<()> {
    writeln!(out, "File:     {}", meta.path)?;
    writeln!(out, "Format:   {}", meta.format_version)?;
    writeln!(out, "Writer:   {}", meta.written_by)?;
    writeln!(out, "Size:     {} total", fmt_bytes(meta.size_bytes()))?;
    writeln!(out, "  Schema header: {}", fmt_bytes(meta.header_bytes()))?;
    writeln!(out, "  Body:          {}", fmt_bytes(meta.body_bytes()))?;
    if meta.bloom_filter_bytes > 0 {
        writeln!(
            out,
            "  Bloom filters: {}",
            fmt_bytes(meta.bloom_filter_bytes)
        )?;
    }
    if meta.shared_bytes > 0 {
        writeln!(
            out,
            "  Shared:        {} counted for several columns or stripes, stored once",
            fmt_bytes(meta.shared_bytes)
        )?;
    }
    writeln!(out, "  Footer:        {}", fmt_bytes(meta.footer_bytes()))?;
    writeln!(out, "Stripes:  {}", meta.stripe_count)?;
    for (columns, stripes) in &meta.groups {
        let columns: Vec<String> = columns.iter().map(|name| cell(name)).collect();
        writeln!(
            out,
            "Group:    {} (in {stripes} of {} stripes)",
            columns.join(", "),
            meta.stripe_count
        )?;
    }
    if !meta.groups.is_empty() {
        writeln!(
            out,
            "          {} for row numbers, not counted for any column below",
            fmt_bytes(meta.group_bytes)
        )?;
    }
    writeln!(out, "Rows:     {}", fmt_number(meta.row_count))?;
    writeln!(out)?;
    writeln!(out, "Per-column statistics:")?;
    writeln!(out)?;

    let total_body = meta.body_bytes();
    let header = ["Column", "Type", "Bytes", "%", "Min", "Max"];
    let row = |c: &ColumnStats| {
        [
            cell(&c.name),
            cell(&c.type_str),
            fmt_bytes(c.bytes),
            fmt_pct(c.bytes, total_body),
            cell(&stat_display(&c.values.min)),
            cell(&stat_display(&c.values.max)),
        ]
    };
    let rows: Vec<[String; 6]> = col_stats.iter().map(row).collect();

    let mut widths = header.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = cell.chars().count().max(*width);
        }
    }
    let dashes = widths.map(|width| "-".repeat(width + 2));
    let [w1, w2, w3, w4, w5, w6] = widths;
    let line = |[name, type_, bytes, pct, min, max]: [&str; 6]| {
        format!(
            "| {name:<w1$} | {type_:<w2$} | {bytes:>w3$} | {pct:>w4$} | {min:<w5$} | {max:<w6$} |"
        )
    };
    writeln!(out, "{}", line(header))?;
    writeln!(out, "|{}|", dashes.join("|"))?;
    for row in &rows {
        writeln!(out, "{}", line(row.each_ref().map(String::as_str)))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rendering — JSON
// ---------------------------------------------------------------------------

fn print_json(meta: &FileMeta, col_stats: &[ColumnStats]) -> anyhow::Result<()> {
    let total_body = meta.body_bytes();
    let columns: Vec<serde_json::Value> = col_stats
        .iter()
        .map(|c| {
            let bytes_pct = if total_body > 0 {
                (c.bytes as f64 / total_body as f64) * 100.0
            } else {
                0.0
            };
            serde_json::json!({
                "name": c.name,
                "type": c.type_str,
                "bytes": c.bytes,
                "bytes_pct": (bytes_pct * 10.0).round() / 10.0,
                "min": stat_to_json(&c.values.min),
                "max": stat_to_json(&c.values.max),
                "rows_total": meta.row_count,
                "rows_non_null": c.values.non_null,
            })
        })
        .collect();

    let out = serde_json::json!({
        "file": meta.path,
        "format": meta.format_version,
        "written_by": meta.written_by,
        "size_bytes": meta.size_bytes(),
        "schema_header_bytes": meta.header_bytes(),
        "body_bytes": meta.body_bytes(),
        "bloom_filter_bytes": meta.bloom_filter_bytes,
        "shared_bytes": meta.shared_bytes,
        "group_bytes": meta.group_bytes,
        "column_groups": groups_to_json(meta),
        "footer_bytes": meta.footer_bytes(),
        "stripes": meta.stripe_count,
        "rows": meta.row_count,
        "columns": columns,
    });
    let json = serde_json::to_string_pretty(&out)?;
    print(|out| writeln!(out, "{json}"))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A text on one line, without characters that end a cell or that a terminal obeys.
fn cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '|' => out.push_str("\\|"),
            c if c.is_control() => out.extend(c.escape_default()),
            c => out.push(c),
        }
    }
    out
}

/// Format a value for the table.
fn stat_display(value: &Option<MinMaxValue>) -> String {
    let Some(value) = value else {
        return "\u{2014}".to_string(); // "—"
    };
    match stat_value(value) {
        StatValue::Integer(n) => n.to_string(),
        StatValue::Float(n) => match as_integer(n) {
            Some(n) => n.to_string(),
            None => n.to_string(),
        },
        StatValue::Bool(b) => b.to_string(),
        StatValue::Str(s) if s.len() > 64 => {
            let end = (0..=64).rev().find(|&end| s.is_char_boundary(end));
            format!("{}...", &s[..end.unwrap_or(0)])
        }
        StatValue::Str(s) => s,
    }
}

/// Convert a value to JSON.
fn stat_to_json(value: &Option<MinMaxValue>) -> serde_json::Value {
    match value.as_ref().map(stat_value) {
        None => serde_json::Value::Null,
        Some(StatValue::Integer(n)) => serde_json::json!(n),
        Some(StatValue::Float(n)) => match as_integer(n) {
            Some(n) => n.into(),
            None => n.into(),
        },
        Some(StatValue::Bool(b)) => b.into(),
        Some(StatValue::Str(s)) => s.into(),
    }
}

/// Format a byte count as raw bytes with thousands separators
/// (e.g. `97_898_765` → `"97,898,765 bytes"`). Uniform unit makes
/// columns sortable and comparable; auto-scaling KB/MB is friendlier
/// to the eye but loses precision and breaks copy-paste-into-spreadsheet
/// workflows.
pub fn fmt_bytes(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 6);
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*b as char);
    }
    out.push_str(" bytes");
    out
}

/// Format a percentage to one decimal place.
fn fmt_pct(bytes: u64, total: u64) -> String {
    if total == 0 {
        return "  0.0%".to_string();
    }
    format!("{:.1}%", (bytes as f64 / total as f64) * 100.0)
}

/// Format a u64 with thousands separators (e.g., `1000000` → `"1,000,000"`).
fn fmt_number(n: u64) -> String {
    let s = n.to_string();
    let mut result = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result.chars().rev().collect()
}

/// Produce a short display string for a `LogicalType`.
pub fn fmt_logical_type(lt: &LogicalType) -> String {
    match lt {
        LogicalType::Unknown { .. } => "unknown".to_string(),
        LogicalType::Primitive { data_type } => format!("{data_type:?}"),
        LogicalType::Bool => "Bool".to_string(),
        LogicalType::Utf8 => "Utf8".to_string(),
        LogicalType::Binary => "Binary".to_string(),
        LogicalType::Dictionary { inner } => format!("Dictionary<{}>", fmt_logical_type(inner)),
        LogicalType::Struct { .. } => "Struct".to_string(),
        LogicalType::List { inner } => format!("List<{}>", fmt_logical_type(inner)),
        LogicalType::Map { key, value } => {
            format!("Map<{},{}>", fmt_logical_type(key), fmt_logical_type(value))
        }
        LogicalType::Nullable { inner } => format!("Nullable<{}>", fmt_logical_type(inner)),
        LogicalType::Union { variants } => {
            let names: Vec<&str> = variants.iter().map(|(n, _)| n.as_str()).collect();
            format!("Union<{}>", names.join(","))
        }
        LogicalType::Decimal128 { precision, scale } => {
            format!("Decimal128({precision},{scale})")
        }
        LogicalType::Decimal256 { precision, scale } => {
            format!("Decimal256({precision},{scale})")
        }
        LogicalType::Uuid => "Uuid".to_string(),
        LogicalType::Time { unit } => format!("Time<{unit:?}>"),
        LogicalType::Duration { unit } => format!("Duration<{unit:?}>"),
        LogicalType::Date { unit } => format!("Date<{unit:?}>"),
        LogicalType::Datetime { unit, timezone } => {
            if let Some(tz) = timezone {
                format!("Datetime<{unit:?},{tz}>")
            } else {
                format!("Datetime<{unit:?}>")
            }
        }
    }
}
