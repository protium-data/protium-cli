//! The readers keep each input column in its original type until the target is known.

use std::collections::{BTreeSet, HashMap};
use std::io::BufReader;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, bail};
use protium::schema::asn1::{BerDecoder, BerReader};
use protium::schema::csv::CsvInferOptions;
use protium::schema::json::for_each_record;
use protium::{LogicalColumn, LogicalType, Schema, StringColumn};

use super::json::pick_union_variant;
use super::values::JsonColumn;
use super::{Format, LoadOptions, Values};

/// Rows of an input before they get the types of a schema.
pub struct RawChunk {
    /// How many rows are before these.
    pub first_row: usize,
    /// The columns of the schema, in its order.
    pub columns: Vec<Values>,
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
