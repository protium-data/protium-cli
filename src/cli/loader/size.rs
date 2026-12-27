//! Payload sizes for the compression report.

use protium::{ColumnData, LogicalColumn};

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
