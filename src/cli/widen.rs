//! Types for data that does not fit its schema.
//!
//! A schema that was made from one file is used for others of the same kind. Those can
//! have what the first did not: a null, a fraction among integers, or text.

use std::path::Path;

use protium::schema::encodings::default_encodings;
use protium::{ColumnSpec, DataType, FieldSpec, LogicalType, Schema};

use super::loader::{Format, LoadOptions, Values, infer_schema_for_fmt, read_chunks};
use super::stats::fmt_logical_type;

const CHUNK_ROWS: usize = 100_000;

/// Change the types in `schema` that do not fit the values of `input`, and print which.
/// Other columns stay as they are. `None` if all types fit.
pub fn widen(
    input: &Path,
    fmt: Format,
    opts: &LoadOptions<'_>,
    schema: &Schema,
) -> anyhow::Result<Option<Schema>> {
    // Why a column does not fit, and whether nulls are the only reason.
    let mut misfits: Vec<Option<String>> = vec![None; schema.columns.len()];
    let mut only_nulls = vec![true; schema.columns.len()];
    read_chunks(input, fmt, schema, CHUNK_ROWS, opts, &mut |chunk| {
        for (i, (spec, values)) in schema.columns.iter().zip(&chunk.columns).enumerate() {
            let lt = &spec.logical_type;
            if !only_nulls[i] || values.read(lt).is_ok() {
                continue;
            }
            if misfits[i].is_none() {
                let misfit = values.misfit(lt, chunk.first_row);
                misfits[i] = Some(misfit.unwrap_or("too much data".into()));
            }
            only_nulls[i] = values.read(&nullable(lt.clone())).is_ok();
        }
        Ok(())
    })?;
    if misfits.iter().all(Option::is_none) {
        return Ok(None);
    }

    // For the others, the types of this input, which all of its values fit. `better` has
    // types that are closer to those of the schema, but may not fit.
    let mut wider = schema.clone();
    let mut better = Vec::new();
    let inferred = match only_nulls.iter().all(|&only| only) {
        true => None,
        false => Some(infer_schema_for_fmt(input, fmt, opts)?),
    };
    for (i, spec) in wider.columns.iter_mut().enumerate() {
        let of_input = inferred.as_ref().and_then(|s| s.column(&spec.name));
        if misfits[i].is_none() {
            continue;
        }
        match of_input.map(|c| &c.logical_type) {
            Some(lt) if !only_nulls[i] => {
                let mut types = Vec::new();
                if let Some(decimal) = longest_decimal(&spec.logical_type, lt) {
                    types.push(decimal);
                } else if !is_flat(lt) {
                    types.extend([true, false].map(|trust| merge(&spec.logical_type, lt, trust)));
                }
                // Some files have decimals with more digits than they declare.
                let longest = with_longest_decimals(lt);
                if longest != *lt {
                    types.extend([lt.clone(), longest]);
                }
                if !types.is_empty() {
                    better.push((i, types));
                }
                spec.logical_type = lt.clone();
                spec.encodings = default_encodings(lt);
            }
            _ => {
                let lt = nullable(spec.logical_type.clone());
                // The flags for nulls come first.
                let flags = default_encodings(&lt).into_iter().take(1);
                spec.encodings = flags.chain(std::mem::take(&mut spec.encodings)).collect();
                spec.logical_type = lt;
            }
        }
    }
    for (i, lt) in fitting(input, fmt, opts, schema, better)? {
        wider.columns[i] = ColumnSpec::new(
            schema.columns[i].name.clone(),
            lt.clone(),
            default_encodings(&lt),
        );
    }

    // Nested columns cannot be in a group.
    let mut groups = std::mem::take(&mut wider.column_groups);
    for group in &mut groups {
        group.retain(|name| wider.column(name).is_some_and(|c| is_flat(&c.logical_type)));
    }
    groups.retain(|group| group.len() > 1);
    let wider = wider.with_column_groups(groups);
    wider.validate()?;

    for ((from, to), misfit) in schema.columns.iter().zip(&wider.columns).zip(misfits) {
        if let Some(misfit) = misfit {
            let mut changes = Vec::new();
            changed_types(
                &from.logical_type,
                &to.logical_type,
                &from.name,
                &mut changes,
            );
            eprintln!("warning: {}: {misfit}", changes.join(", "));
        }
    }
    Ok(Some(wider))
}

/// For every column, the first of its candidates that all values fit, if there is one.
fn fitting(
    input: &Path,
    fmt: Format,
    opts: &LoadOptions<'_>,
    schema: &Schema,
    columns: Vec<(usize, Vec<LogicalType>)>,
) -> anyhow::Result<Vec<(usize, LogicalType)>> {
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let mut fits: Vec<Vec<bool>> = columns.iter().map(|(_, c)| vec![true; c.len()]).collect();
    read_chunks(input, fmt, schema, CHUNK_ROWS, opts, &mut |chunk| {
        for ((i, candidates), fits) in columns.iter().zip(&mut fits) {
            let values: &Values = &chunk.columns[*i];
            for (lt, fits) in candidates.iter().zip(fits) {
                *fits = *fits && values.read(lt).is_ok();
            }
        }
        Ok(())
    })?;
    let first = columns.into_iter().zip(fits);
    let first = first.filter_map(|((i, candidates), fits)| {
        let fitting = candidates.into_iter().zip(fits).find(|(_, fits)| *fits)?;
        Some((i, fitting.0))
    });
    Ok(first.collect())
}

/// For fractions with too many digits for the decimal `declared`, one that has room for as
/// many as possible. A float, the type that is found for them, could round them.
fn longest_decimal(declared: &LogicalType, found: &LogicalType) -> Option<LogicalType> {
    use LogicalType as T;
    let float = T::Primitive {
        data_type: DataType::F64,
    };
    match (declared, found) {
        (T::Nullable { inner: a }, b) => longest_decimal(a, b).map(nullable),
        (a, T::Nullable { inner: b }) => longest_decimal(a, b).map(nullable),
        (T::Decimal128 { scale, .. }, b) if *b == float => Some(T::Decimal128 {
            precision: 38,
            scale: *scale,
        }),
        (T::Decimal256 { scale, .. }, b) if *b == float => Some(T::Decimal256 {
            precision: 76,
            scale: *scale,
        }),
        _ => None,
    }
}

/// `lt` with room for as many digits as possible in all of its decimals.
fn with_longest_decimals(lt: &LogicalType) -> LogicalType {
    use LogicalType as T;
    let inside = |lt: &T| Box::new(with_longest_decimals(lt));
    match lt {
        T::Decimal128 { scale, .. } => T::Decimal128 {
            precision: 38,
            scale: *scale,
        },
        T::Decimal256 { scale, .. } => T::Decimal256 {
            precision: 76,
            scale: *scale,
        },
        T::Nullable { inner } => T::Nullable {
            inner: inside(inner),
        },
        T::Dictionary { inner } => T::Dictionary {
            inner: inside(inner),
        },
        T::List { inner } => T::List {
            inner: inside(inner),
        },
        T::Map { key, value } => T::Map {
            key: inside(key),
            value: inside(value),
        },
        T::Struct { fields } => {
            let fields = fields.iter().map(|field| {
                let lt = with_longest_decimals(&field.logical_type);
                let encodings = default_encodings(&lt);
                FieldSpec::new(field.name.clone(), lt, encodings)
            });
            T::Struct {
                fields: fields.collect(),
            }
        }
        T::Union { variants } => {
            let variants = variants.iter();
            T::Union {
                variants: variants
                    .map(|(name, lt)| (name.clone(), with_longest_decimals(lt)))
                    .collect(),
            }
        }
        lt => lt.clone(),
    }
}

/// Describe how `to` differs from `from`.
pub fn changed_types(from: &LogicalType, to: &LogicalType, path: &str, changes: &mut Vec<String>) {
    use LogicalType as T;
    match (from, to) {
        (from, to) if from == to => {}
        (T::Nullable { inner: a }, T::Nullable { inner: b }) => {
            changed_types(a, b, path, changes);
        }
        (T::Struct { fields: a }, T::Struct { fields: b }) if a.len() == b.len() => {
            for (a, b) in a.iter().zip(b) {
                let path = format!("{path}.{}", a.name);
                changed_types(&a.logical_type, &b.logical_type, &path, changes);
            }
        }
        (T::List { inner: a }, T::List { inner: b })
        | (T::Map { value: a, .. }, T::Map { value: b, .. })
            if !is_flat(a) =>
        {
            changed_types(a, b, path, changes);
        }
        (from, to) => changes.push(format!(
            "'{path}' is stored as {} instead of {}",
            fmt_logical_type(to),
            fmt_logical_type(from),
        )),
    }
}

pub fn nullable(lt: LogicalType) -> LogicalType {
    match lt {
        LogicalType::Nullable { .. } => lt,
        lt => LogicalType::Nullable {
            inner: Box::new(lt),
        },
    }
}

pub fn is_flat(lt: &LogicalType) -> bool {
    match lt {
        LogicalType::Nullable { inner } => is_flat(inner),
        LogicalType::Struct { .. }
        | LogicalType::List { .. }
        | LogicalType::Map { .. }
        | LogicalType::Union { .. } => false,
        _ => true,
    }
}

/// A nested type for data of the types `declared` and `found`, with the fields of
/// `declared` only. With `trust`, types that cannot be found by looking at the data, such
/// as dates, are taken from `declared`. They may not fit.
fn merge(declared: &LogicalType, found: &LogicalType, trust: bool) -> LogicalType {
    use LogicalType as T;
    let merged = |a, b| Box::new(merge(a, b, trust));
    match (declared, found) {
        (T::Nullable { inner: a }, b) => nullable(merge(a, b, trust)),
        (a, T::Nullable { inner: b }) => nullable(merge(a, b, trust)),
        (T::List { inner: a }, T::List { inner: b }) => T::List {
            inner: merged(a, b),
        },
        // The type of objects that are all empty. They fit any map.
        (T::Map { .. }, T::Map { value, .. }) if trust && **value == T::Utf8 => declared.clone(),
        (T::Map { key, value: a }, T::Map { value: b, .. }) => T::Map {
            key: key.clone(),
            value: merged(a, b),
        },
        // JSON has objects for both.
        (T::Map { key, value }, T::Struct { fields }) => {
            let merge = |a: T, field: &FieldSpec| merge(&a, &field.logical_type, trust);
            T::Map {
                key: key.clone(),
                value: Box::new(fields.iter().fold(value.as_ref().clone(), merge)),
            }
        }
        (T::Struct { fields: a }, T::Struct { fields: b }) => {
            let fields = a.iter().map(|field| {
                let found = b.iter().find(|f| f.name == field.name);
                let lt = match found {
                    Some(found) => merge(&field.logical_type, &found.logical_type, trust),
                    None => nullable(field.logical_type.clone()),
                };
                if lt == field.logical_type {
                    return field.clone();
                }
                let encodings = default_encodings(&lt);
                FieldSpec::new(field.name.clone(), lt, encodings)
            });
            T::Struct {
                fields: fields.collect(),
            }
        }
        // The type of objects that are all empty.
        (T::Struct { .. }, T::Map { .. }) => {
            merge(declared, &T::Struct { fields: Vec::new() }, trust)
        }
        (a, b) if holds(a, b) || (trust && !can_be_found(a) && is_flat(a)) => a.clone(),
        (_, b) => b.clone(),
    }
}

/// Whether all values of type `b` fit type `a`.
fn holds(a: &LogicalType, b: &LogicalType) -> bool {
    use LogicalType as T;
    match (a, b) {
        (T::Dictionary { inner }, b) => holds(inner, b),
        (T::Utf8, T::Primitive { .. } | T::Uuid | T::Bool) => true,
        (
            T::Primitive {
                data_type: DataType::F64,
            },
            T::Primitive {
                data_type: DataType::I64,
            },
        ) => true,
        (a, b) => a == b,
    }
}

/// Whether [`infer_schema_for_fmt`] gives this type to CSV and JSON data.
fn can_be_found(lt: &LogicalType) -> bool {
    use LogicalType as T;
    match lt {
        T::Dictionary { inner } => can_be_found(inner),
        T::Primitive { data_type } => matches!(data_type, DataType::I64 | DataType::F64),
        T::Utf8 | T::Bool | T::Uuid => true,
        _ => false,
    }
}
