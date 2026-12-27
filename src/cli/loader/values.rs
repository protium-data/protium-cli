//! Values before conversion and diagnostics for the first row that does not fit.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use protium::optimizer::reshape_to_schema_type;
use protium::schema::text;
use protium::{ColumnSpec, I256, LogicalColumn, LogicalType, Schema, StringColumn};

use super::json::json_refs_to_logical_column;
use super::typed::{convert_column, missing_column, numbers_or_text, same_values};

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
            Self::Text(values, nulls) => Ok(text::parse_column(values, lt, nulls)?),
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
    pub(super) fn into_column(
        self,
        lt: &LogicalType,
    ) -> Result<LogicalColumn, (Self, anyhow::Error)> {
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
    pub(super) present: Vec<bool>,
    values: Vec<serde_json::Value>,
}

impl JsonColumn {
    /// Set the value of a row after those that have one.
    pub(super) fn set(&mut self, row: usize, value: serde_json::Value) {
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
}
