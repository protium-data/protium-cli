//! Convert nested JSON values while keeping the types of their fields.

use anyhow::{Context, bail};
use protium::optimizer::reshape_to_schema_type;
use protium::schema::text;
use protium::{DataType, LogicalColumn, LogicalType, StringColumn};

/// Build a recursive-shaped [`LogicalColumn`] directly from a slice of
/// [`serde_json::Value`]s — one per row — matching `lt` recursively.
///
/// This is the canonical JSON data loader for all recursive `LogicalType` variants.
fn json_values_to_logical_column(
    values: &[serde_json::Value],
    lt: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    json_refs_to_logical_column(&values.iter().collect::<Vec<_>>(), lt)
}

/// [`json_values_to_logical_column`] for values inside of others, which are not copied.
pub(super) fn json_refs_to_logical_column(
    values: &[&serde_json::Value],
    lt: &LogicalType,
) -> anyhow::Result<LogicalColumn> {
    match lt {
        LogicalType::Unknown { reason } => bail!("{reason}"),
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
            Ok(text::parse_column(&strings, lt, &[])?)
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
                    serde_json::Value::String(s) => text::hex_decode(s)
                        .with_context(|| format!("row {i}: invalid hex for Binary")),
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
            Ok(text::parse_column(&texts, lt, &[])?)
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
pub(super) fn pick_union_variant(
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
