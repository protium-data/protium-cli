//! Apply the requested schema to typed input, including field selection and missing columns.

use anyhow::{Context, bail};
use protium::optimizer::reshape_to_schema_type;
use protium::schema::text;
use protium::{
    ColumnData, DataType, DateUnit, FieldSpec, LogicalColumn, LogicalType, StringColumn, TimeUnit,
};

/// A column that the input does not have, as nulls.
pub(super) fn missing_column(rows: usize, lt: &LogicalType) -> anyhow::Result<LogicalColumn> {
    let LogicalType::Nullable { inner } = lt else {
        bail!("the input does not have this column, and its type does not allow nulls");
    };
    Ok(LogicalColumn::Nullable {
        present: vec![false; rows],
        value: Box::new(LogicalColumn::empty(inner)?),
    })
}

/// Change a column of type `from` to type `to`, for a schema other than the
/// one inferred from the file. Values that do not fit are an error.
pub(super) fn convert_column(
    column: LogicalColumn,
    from: &LogicalType,
    to: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    use LogicalType as T;
    if same_values(from, to) {
        return Ok(reshape_to_schema_type(column, to)?);
    }
    Ok(match (column, from, to) {
        (LogicalColumn::Primitive(values), T::Primitive { .. }, T::Primitive { data_type }) => {
            LogicalColumn::Primitive(values.cast_exact(*data_type)?)
        }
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
        (LogicalColumn::Primitive(numbers), T::Primitive { .. }, T::Date { unit }) => {
            epoch_dates(numbers, *unit)?
        }
        (LogicalColumn::Utf8(strings), _, T::Binary) => LogicalColumn::Binary(strings.into()),
        (LogicalColumn::Decimal128 { values }, T::Decimal128 { scale, .. }, to)
            if !matches!(to, T::Utf8) =>
        {
            text::parse_column(&decimals_as_text(&values, *scale, to)?, to, &[])?
        }
        (LogicalColumn::Decimal256 { values }, T::Decimal256 { scale, .. }, to)
            if !matches!(to, T::Utf8) =>
        {
            text::parse_column(&decimals_as_text(&values, *scale, to)?, to, &[])?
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
            text::parse_column(&strings, to, &[])?
        }
    })
}

fn change_unit(mut values: Vec<i64>, from: TimeUnit, to: TimeUnit) -> anyhow::Result<Vec<i64>> {
    for value in &mut values {
        *value = from
            .convert_exact(*value, to)
            .context("the unit cannot hold the time")?;
    }
    Ok(values)
}

/// Whether `to` is `from`, or stores the same values with dictionaries.
pub(super) fn same_values(from: &LogicalType, to: &LogicalType) -> bool {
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

/// The values as text that [`text::parse_column`] can read.
pub(super) fn numbers_or_text(column: &LogicalColumn) -> Option<StringColumn> {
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

/// Decimals as text that [`text::parse_column`] can read as type `to`. They have an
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

// The CLI treats numbers outside years 0 to 9999 as other data, such as 20240501.
fn epoch_dates(numbers: ColumnData, unit: DateUnit) -> anyhow::Result<LogicalColumn> {
    let ColumnData::I64(values) = numbers.cast_exact(DataType::I64)? else {
        bail!("expected a column of integers");
    };
    let factor = match unit {
        DateUnit::Days => 1,
        DateUnit::Millis => 86_400_000,
    };
    if values
        .iter()
        .any(|&v| v % factor != 0 || !(-719_528..=2_932_896).contains(&(v / factor)))
    {
        bail!("the numbers are not dates");
    }
    Ok(match unit {
        DateUnit::Days => LogicalColumn::Date32 {
            values: values
                .into_iter()
                .map(i32::try_from)
                .collect::<Result<_, _>>()?,
        },
        DateUnit::Millis => LogicalColumn::Date64 { values },
    })
}
