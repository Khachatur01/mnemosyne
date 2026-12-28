use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use mnemosyne_core::{AttachmentRef, EntryId, encode_ulid_26, normalize_ulid_26};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::error::TableError;
use crate::schema::{ColumnDef, ColumnName, ColumnType, CurrencyCode, TableSchema, TableSlug};

const ROW_ID_PREFIX: &str = "row_";

/// Stable identifier for a table row (`row_<26-char-ulid>` Crockford Base32).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RowId(String);

impl RowId {
    pub fn new(raw: &str) -> Result<Self, TableError> {
        let trimmed = raw.trim();
        let Some(ulid_part) = trimmed.strip_prefix(ROW_ID_PREFIX) else {
            return Err(TableError::InvalidRowId(raw.to_owned()));
        };
        let Some(normalized) = normalize_ulid_26(ulid_part) else {
            return Err(TableError::InvalidRowId(raw.to_owned()));
        };
        Ok(Self(format!("{ROW_ID_PREFIX}{normalized}")))
    }

    pub fn from_parts(timestamp_ms: u64, random: [u8; 10]) -> Self {
        let encoded = encode_ulid_26(timestamp_ms, random);
        Self(format!("{ROW_ID_PREFIX}{encoded}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RowId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for RowId {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for RowId {
    type Error = TableError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<RowId> for String {
    fn from(id: RowId) -> Self {
        id.0
    }
}

impl AsRef<str> for RowId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    #[default]
    Active,
    Archived,
}

impl RowStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

impl FromStr for RowStatus {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "active" => Ok(Self::Active),
            "archived" => Ok(Self::Archived),
            other => Err(TableError::InvalidSchema(format!(
                "unknown row status `{other}`"
            ))),
        }
    }
}

/// Strongly typed value stored in one cell of a [`TableRow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CellValue {
    Text(String),
    Integer(i64),
    Decimal(f64),
    Money { amount: f64, currency: CurrencyCode },
    Bool(bool),
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
    Enum(String),
    EntityRef(EntryId),
    RowRef(RowId),
    MultiEntityRef(Vec<EntryId>),
    Attachment(AttachmentRef),
}

impl CellValue {
    pub fn from_json(column: &ColumnDef, raw: &Value) -> Result<Option<Self>, TableError> {
        if raw.is_null() {
            return Ok(None);
        }
        let col_name = column.name.as_str();
        let err = |reason: String| TableError::InvalidCell {
            column: col_name.to_owned(),
            reason,
        };

        let parsed = match &column.column_type {
            ColumnType::Text => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected string".to_owned()))?;
                Self::Text(text.to_owned())
            }
            ColumnType::Integer => {
                let integer = raw
                    .as_i64()
                    .ok_or_else(|| err("expected 64-bit integer".to_owned()))?;
                Self::Integer(integer)
            }
            ColumnType::Decimal { scale } => {
                let number = raw
                    .as_f64()
                    .ok_or_else(|| err("expected finite number".to_owned()))?;
                let normalized = normalize_decimal(number, *scale).map_err(&err)?;
                Self::Decimal(normalized)
            }
            ColumnType::Money { default_currency } => match raw {
                Value::Number(number) => {
                    let amount = number
                        .as_f64()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| err("expected finite money amount".to_owned()))?;
                    let currency = default_currency.clone().ok_or_else(|| {
                        err(
                            "expected `{ \"amount\": ..., \"currency\": \"...\" }` because column has no default_currency"
                                .to_owned(),
                        )
                    })?;
                    Self::Money { amount, currency }
                }
                Value::Object(map) => {
                    for key in map.keys() {
                        if key != "amount" && key != "currency" {
                            return Err(err(format!("unexpected money field `{key}`")));
                        }
                    }
                    let amount = map
                        .get("amount")
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| err("money object requires finite `amount`".to_owned()))?;
                    let currency = match map.get("currency") {
                        Some(Value::String(code)) => {
                            CurrencyCode::new(code).map_err(|e| err(format!("currency: {e}")))?
                        }
                        Some(_) => return Err(err("money `currency` must be a string".to_owned())),
                        None => default_currency
                            .clone()
                            .ok_or_else(|| err("money object requires `currency`".to_owned()))?,
                    };
                    Self::Money { amount, currency }
                }
                _ => {
                    return Err(err(
                        "expected money object `{ amount, currency }` or number".to_owned(),
                    ));
                }
            },
            ColumnType::Bool => {
                let flag = raw
                    .as_bool()
                    .ok_or_else(|| err("expected boolean".to_owned()))?;
                Self::Bool(flag)
            }
            ColumnType::Date => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected YYYY-MM-DD date string".to_owned()))?;
                let date = parse_strict_date(text).map_err(&err)?;
                Self::Date(date)
            }
            ColumnType::DateTime => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected RFC3339 date-time string".to_owned()))?;
                let dt = DateTime::parse_from_rfc3339(text)
                    .map_err(|e| err(format!("invalid RFC3339 date-time `{text}`: {e}")))?
                    .with_timezone(&Utc);
                Self::DateTime(dt)
            }
            ColumnType::Enum { values } => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected enum string".to_owned()))?;
                if !values.iter().any(|allowed| allowed == text) {
                    return Err(err(format!(
                        "value `{text}` is not in allowed enum values: {}",
                        values.join(", ")
                    )));
                }
                Self::Enum(text.to_owned())
            }
            ColumnType::EntityRef { .. } => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected `ent_<ulid>` string".to_owned()))?;
                let entry_id = EntryId::new(text).map_err(|e| err(e.to_string()))?;
                Self::EntityRef(entry_id)
            }
            ColumnType::RowRef { .. } => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected `row_<ulid>` string".to_owned()))?;
                let row_id = RowId::new(text).map_err(|e| err(e.to_string()))?;
                Self::RowRef(row_id)
            }
            ColumnType::MultiEntityRef { .. } => {
                let items = raw
                    .as_array()
                    .ok_or_else(|| err("expected array of `ent_<ulid>` strings".to_owned()))?;
                let mut seen = BTreeSet::new();
                let mut ids = Vec::with_capacity(items.len());
                for item in items {
                    let text = item
                        .as_str()
                        .ok_or_else(|| err("expected string inside multi_entity_ref".to_owned()))?;
                    let entry_id = EntryId::new(text).map_err(|e| err(e.to_string()))?;
                    if seen.insert(entry_id.clone()) {
                        ids.push(entry_id);
                    }
                }
                Self::MultiEntityRef(ids)
            }
            ColumnType::Attachment => {
                let text = raw
                    .as_str()
                    .ok_or_else(|| err("expected `attachment:<64-hex-sha256>`".to_owned()))?;
                let attachment = AttachmentRef::new(text).map_err(|e| err(e.to_string()))?;
                Self::Attachment(attachment)
            }
        };

        Ok(Some(parsed))
    }

    pub fn validate_for_column(&self, column: &ColumnDef) -> Result<(), TableError> {
        let col_name = column.name.as_str();
        let err = |reason: String| TableError::InvalidCell {
            column: col_name.to_owned(),
            reason,
        };
        match (&column.column_type, self) {
            (ColumnType::Text, Self::Text(_)) => Ok(()),
            (ColumnType::Integer, Self::Integer(_)) => Ok(()),
            (ColumnType::Decimal { scale }, Self::Decimal(val)) => {
                let _ = normalize_decimal(*val, *scale).map_err(&err)?;
                Ok(())
            }
            (ColumnType::Money { .. }, Self::Money { amount, .. }) => {
                if !amount.is_finite() {
                    return Err(err("money amount must be finite".to_owned()));
                }
                Ok(())
            }
            (ColumnType::Bool, Self::Bool(_)) => Ok(()),
            (ColumnType::Date, Self::Date(_)) => Ok(()),
            (ColumnType::DateTime, Self::DateTime(_)) => Ok(()),
            (ColumnType::Enum { values }, Self::Enum(text)) => {
                if values.iter().any(|allowed| allowed == text) {
                    Ok(())
                } else {
                    Err(err(format!("value `{text}` is not in enum values")))
                }
            }
            (ColumnType::EntityRef { .. }, Self::EntityRef(_)) => Ok(()),
            (ColumnType::RowRef { .. }, Self::RowRef(_)) => Ok(()),
            (ColumnType::MultiEntityRef { .. }, Self::MultiEntityRef(_)) => Ok(()),
            (ColumnType::Attachment, Self::Attachment(_)) => Ok(()),
            _ => Err(err("cell value type does not match column type".to_owned())),
        }
    }

    pub fn to_json_value(&self) -> Value {
        match self {
            Self::Text(s) => Value::String(s.clone()),
            Self::Integer(i) => Value::Number(Number::from(*i)),
            Self::Decimal(d) => Number::from_f64(*d)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Self::Money { amount, currency } => {
                let mut map = Map::new();
                if let Some(num) = Number::from_f64(*amount) {
                    map.insert("amount".to_owned(), Value::Number(num));
                }
                map.insert(
                    "currency".to_owned(),
                    Value::String(currency.as_str().to_owned()),
                );
                Value::Object(map)
            }
            Self::Bool(b) => Value::Bool(*b),
            Self::Date(d) => Value::String(d.format("%Y-%m-%d").to_string()),
            Self::DateTime(dt) => Value::String(dt.to_rfc3339_opts(SecondsFormat::Secs, true)),
            Self::Enum(s) => Value::String(s.clone()),
            Self::EntityRef(id) => Value::String(id.as_str().to_owned()),
            Self::RowRef(id) => Value::String(id.as_str().to_owned()),
            Self::MultiEntityRef(ids) => Value::Array(
                ids.iter()
                    .map(|id| Value::String(id.as_str().to_owned()))
                    .collect(),
            ),
            Self::Attachment(att) => Value::String(att.as_str().to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableRow {
    pub row_id: RowId,
    pub table_slug: TableSlug,
    pub status: RowStatus,
    pub cells: BTreeMap<ColumnName, CellValue>,
    pub source: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TableRow {
    pub fn cells_as_json(&self) -> BTreeMap<String, Value> {
        self.cells
            .iter()
            .map(|(col, val)| (col.as_str().to_owned(), val.to_json_value()))
            .collect()
    }
}

/// Parses and validates a JSON cell map against `schema`, applying column
/// `default_value` for omitted columns and enforcing all required columns.
pub fn parse_and_validate_row_cells(
    schema: &TableSchema,
    raw: &BTreeMap<ColumnName, Value>,
) -> Result<BTreeMap<ColumnName, CellValue>, TableError> {
    for col_name in raw.keys() {
        if schema.column(col_name).is_none() {
            return Err(TableError::InvalidCell {
                column: col_name.as_str().to_owned(),
                reason: format!("unknown column on table `{}`", schema.slug),
            });
        }
    }

    let mut validated = BTreeMap::new();
    for column in &schema.columns {
        if let Some(raw_val) = raw.get(&column.name) {
            if let Some(cell) = CellValue::from_json(column, raw_val)? {
                validated.insert(column.name.clone(), cell);
            }
        } else if let Some(default_val) = &column.default_value
            && let Some(cell) = CellValue::from_json(column, default_val)?
        {
            validated.insert(column.name.clone(), cell);
        }

        if column.required && !column.deprecated && !validated.contains_key(&column.name) {
            return Err(TableError::InvalidCell {
                column: column.name.as_str().to_owned(),
                reason: "required column cannot be null or omitted".to_owned(),
            });
        }
    }

    Ok(validated)
}

/// Validates an already-typed cell map against `schema`.
pub fn validate_typed_row_cells(
    schema: &TableSchema,
    cells: &BTreeMap<ColumnName, CellValue>,
) -> Result<(), TableError> {
    for (col_name, value) in cells {
        let Some(column) = schema.column(col_name) else {
            return Err(TableError::InvalidCell {
                column: col_name.as_str().to_owned(),
                reason: format!("unknown column on table `{}`", schema.slug),
            });
        };
        value.validate_for_column(column)?;
    }

    for column in &schema.columns {
        if column.required && !column.deprecated && !cells.contains_key(&column.name) {
            return Err(TableError::InvalidCell {
                column: column.name.as_str().to_owned(),
                reason: "required column cannot be omitted".to_owned(),
            });
        }
    }

    Ok(())
}

pub(crate) fn parse_strict_date(text: &str) -> Result<NaiveDate, String> {
    let parsed = NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|e| format!("invalid YYYY-MM-DD date `{text}`: {e}"))?;
    if parsed.format("%Y-%m-%d").to_string() != text {
        return Err(format!("date `{text}` must use exact YYYY-MM-DD format"));
    }
    Ok(parsed)
}

fn normalize_decimal(value: f64, scale: u8) -> Result<f64, String> {
    if !value.is_finite() {
        return Err("decimal value must be finite".to_owned());
    }
    let factor = 10_f64.powi(i32::from(scale));
    let scaled = value * factor;
    if !scaled.is_finite() {
        return Err("decimal value out of range".to_owned());
    }
    let rounded = scaled.round();
    if (scaled - rounded).abs() > 1e-6 {
        return Err(format!("decimal exceeds allowed scale of {scale}"));
    }
    let normalized = rounded / factor;
    Ok(if normalized == 0.0 { 0.0 } else { normalized })
}

#[cfg(test)]
mod tests {
    use mnemosyne_core::Line;
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;
    use crate::schema::{TableReviewPolicy, TableSchemaFields, TableStatus};

    fn sample_schema() -> TableSchema {
        TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("salary-history").unwrap(),
            title: Line::new("Salary History").unwrap(),
            description: String::new(),
            sensitive: true,
            review_policy: TableReviewPolicy::PendingReview,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("person_id").unwrap(),
                    column_type: ColumnType::EntityRef {
                        target_types: vec![mnemosyne_core::EntryTypeName::new("person").unwrap()],
                    },
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("amount").unwrap(),
                    column_type: ColumnType::Money {
                        default_currency: Some(CurrencyCode::new("USD").unwrap()),
                    },
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("bonus_ratio").unwrap(),
                    column_type: ColumnType::Decimal { scale: 2 },
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("valid_from").unwrap(),
                    column_type: ColumnType::Date,
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("active").unwrap(),
                    column_type: ColumnType::Bool,
                    required: false,
                    deprecated: false,
                    default_value: Some(json!(true)),
                    description: None,
                },
            ],
        })
        .unwrap()
    }

    #[test]
    fn row_id_validates_crockford_base32_ulid() {
        let generated = RowId::from_parts(1_735_000_000_000, [0x11; 10]);
        assert!(generated.as_str().starts_with("row_"));
        assert_eq!(generated.as_str().len(), 30);
        assert_eq!(RowId::new(generated.as_str()).unwrap(), generated);

        for bad in [
            "",
            "ent_01arz3ndektsv4rrffq69g5fav",
            "row_short",
            "row_80000000000000000000000000",
            "row_01arz3ndektsv4rrffq69g5fai",
            "row_01arz3ndektsv4rrffq69g5fal",
            "row_01arz3ndektsv4rrffq69g5fao",
            "row_01arz3ndektsv4rrffq69g5fau",
        ] {
            assert!(RowId::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn strict_cell_validation_catches_bad_types_and_missing_required() {
        let schema = sample_schema();
        let person = EntryId::from_parts(1_735_000_000_000, [0x22; 10]);

        let valid = parse_and_validate_row_cells(
            &schema,
            &BTreeMap::from([
                (
                    ColumnName::new("person_id").unwrap(),
                    json!(person.as_str()),
                ),
                (ColumnName::new("amount").unwrap(), json!(120_000)),
                (ColumnName::new("bonus_ratio").unwrap(), json!(0.15)),
                (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
            ]),
        )
        .unwrap();
        // Default value applied for `active`.
        assert_eq!(
            valid.get(&ColumnName::new("active").unwrap()),
            Some(&CellValue::Bool(true))
        );

        // Scale violation rejected.
        assert!(
            parse_and_validate_row_cells(
                &schema,
                &BTreeMap::from([
                    (
                        ColumnName::new("person_id").unwrap(),
                        json!(person.as_str())
                    ),
                    (ColumnName::new("amount").unwrap(), json!(100)),
                    (ColumnName::new("bonus_ratio").unwrap(), json!(0.123)),
                    (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
                ]),
            )
            .is_err()
        );

        // Missing required column rejected.
        assert!(
            parse_and_validate_row_cells(
                &schema,
                &BTreeMap::from([
                    (
                        ColumnName::new("person_id").unwrap(),
                        json!(person.as_str())
                    ),
                    (ColumnName::new("amount").unwrap(), json!(100)),
                ]),
            )
            .is_err()
        );

        // Unknown column rejected.
        assert!(
            parse_and_validate_row_cells(
                &schema,
                &BTreeMap::from([
                    (
                        ColumnName::new("person_id").unwrap(),
                        json!(person.as_str())
                    ),
                    (ColumnName::new("amount").unwrap(), json!(100)),
                    (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
                    (ColumnName::new("bogus").unwrap(), json!("x")),
                ]),
            )
            .is_err()
        );
    }

    proptest! {
        #[test]
        fn prop_row_id_round_trips_from_parts(ts in 0u64..(1u64 << 48), random in any::<[u8; 10]>()) {
            let id = RowId::from_parts(ts, random);
            prop_assert!(id.as_str().starts_with("row_"));
            prop_assert_eq!(id.as_str().len(), 30);
            prop_assert_eq!(RowId::new(id.as_str()).unwrap(), id.clone());
            let upper_ulid = format!(
                "row_{}",
                id.as_str().strip_prefix("row_").unwrap().to_ascii_uppercase()
            );
            prop_assert_eq!(RowId::new(&upper_ulid).unwrap(), id);
        }
    }
}
