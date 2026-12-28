use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use mnemosyne_core::{EntryTypeName, Line};
use serde::{Deserialize, Serialize};

use crate::error::TableError;
use crate::row::CellValue;

const MAX_IDENT_LEN: usize = 63;
pub const MAX_DECIMAL_SCALE: u8 = 18;

/// Complete list of SQLite reserved keywords + SQLite special rowid aliases,
/// sorted uppercase for binary search.
const SQLITE_RESERVED_KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FALSE",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "OID",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWID",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "TRUE",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

pub fn is_sqlite_reserved_keyword(ident: &str) -> bool {
    let upper = ident.to_ascii_uppercase();
    SQLITE_RESERVED_KEYWORDS
        .binary_search(&upper.as_str())
        .is_ok()
}

/// Checked relational table slug (`^[a-z][a-z0-9_-]{0,62}$`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TableSlug(String);

impl TableSlug {
    pub fn new(raw: &str) -> Result<Self, TableError> {
        let bytes = raw.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= MAX_IDENT_LEN
            && bytes[0].is_ascii_lowercase()
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(TableError::InvalidTableSlug(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Physical SQLite table name (`tbl_<slug_underscored>`).
    pub fn sql_table_name(&self) -> String {
        format!("tbl_{}", self.0.replace('-', "_"))
    }

    /// Quoted physical SQLite table name (`"tbl_<slug_underscored>"`).
    pub fn quoted_sql_table_name(&self) -> String {
        format!("\"{}\"", self.sql_table_name())
    }
}

impl fmt::Display for TableSlug {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for TableSlug {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for TableSlug {
    type Error = TableError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<TableSlug> for String {
    fn from(slug: TableSlug) -> Self {
        slug.0
    }
}

impl AsRef<str> for TableSlug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Checked user column name (`^[a-z][a-z0-9_]{0,62}$`, rejecting `_`-prefixed
/// system columns and SQLite reserved keywords).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ColumnName(String);

impl ColumnName {
    pub fn new(raw: &str) -> Result<Self, TableError> {
        if raw.is_empty() {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name cannot be empty",
            });
        }
        if raw.starts_with('_') {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "`_`-prefixed names are reserved for system columns",
            });
        }
        let bytes = raw.as_bytes();
        if bytes.len() > MAX_IDENT_LEN {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name exceeds 63 characters",
            });
        }
        if !bytes[0].is_ascii_lowercase() {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name must start with a lowercase ASCII letter a-z",
            });
        }
        if !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
        {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name may only contain lowercase ASCII letters, digits, and `_`",
            });
        }
        if is_sqlite_reserved_keyword(raw) {
            return Err(TableError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "SQLite reserved keyword cannot be used as a column name",
            });
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sql_ident(&self) -> String {
        format!("\"{}\"", self.0)
    }

    /// Auxiliary SQL column storing the currency code for a `Money` column.
    pub fn currency_sql_col(&self) -> String {
        format!("_curr_{}", self.0)
    }

    pub fn currency_sql_ident(&self) -> String {
        format!("\"{}\"", self.currency_sql_col())
    }
}

impl fmt::Display for ColumnName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ColumnName {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for ColumnName {
    type Error = TableError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<ColumnName> for String {
    fn from(name: ColumnName) -> Self {
        name.0
    }
}

impl AsRef<str> for ColumnName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// 3-letter ISO currency code normalized to uppercase ASCII (`USD`, `AMD`, `EUR`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CurrencyCode(String);

impl CurrencyCode {
    pub fn new(raw: &str) -> Result<Self, TableError> {
        let trimmed = raw.trim();
        if trimmed.len() == 3 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
            Ok(Self(trimmed.to_ascii_uppercase()))
        } else {
            Err(TableError::InvalidCurrencyCode(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CurrencyCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for CurrencyCode {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for CurrencyCode {
    type Error = TableError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<CurrencyCode> for String {
    fn from(code: CurrencyCode) -> Self {
        code.0
    }
}

fn default_decimal_scale() -> u8 {
    2
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ColumnType {
    Text,
    Integer,
    Decimal {
        #[serde(default = "default_decimal_scale")]
        scale: u8,
    },
    Money {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_currency: Option<CurrencyCode>,
    },
    Bool,
    Date,
    DateTime,
    Enum {
        values: Vec<String>,
    },
    EntityRef {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_types: Vec<EntryTypeName>,
    },
    RowRef {
        target_table: TableSlug,
    },
    MultiEntityRef {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_types: Vec<EntryTypeName>,
    },
    Attachment,
}

impl ColumnType {
    pub fn sql_affinity(&self) -> &'static str {
        match self {
            Self::Integer | Self::Bool => "INTEGER",
            Self::Decimal { .. } | Self::Money { .. } => "REAL",
            Self::Text
            | Self::Date
            | Self::DateTime
            | Self::Enum { .. }
            | Self::EntityRef { .. }
            | Self::RowRef { .. }
            | Self::MultiEntityRef { .. }
            | Self::Attachment => "TEXT",
        }
    }

    pub fn should_index(&self) -> bool {
        matches!(
            self,
            Self::EntityRef { .. } | Self::RowRef { .. } | Self::Date | Self::DateTime
        )
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Integer | Self::Decimal { .. } | Self::Money { .. }
        )
    }

    pub fn is_orderable(&self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Integer
                | Self::Decimal { .. }
                | Self::Money { .. }
                | Self::Date
                | Self::DateTime
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableReviewPolicy {
    AutoApply,
    #[default]
    PendingReview,
}

impl TableReviewPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AutoApply => "auto_apply",
            Self::PendingReview => "pending_review",
        }
    }
}

impl FromStr for TableReviewPolicy {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "auto_apply" => Ok(Self::AutoApply),
            "pending_review" => Ok(Self::PendingReview),
            other => Err(TableError::InvalidSchema(format!(
                "unknown review policy `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableStatus {
    #[default]
    Active,
    Archived,
}

impl TableStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

impl FromStr for TableStatus {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "active" => Ok(Self::Active),
            "archived" => Ok(Self::Archived),
            other => Err(TableError::InvalidSchema(format!(
                "unknown table status `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnDef {
    pub name: ColumnName,
    pub column_type: ColumnType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ColumnDef {
    pub fn validate(&self) -> Result<(), TableError> {
        match &self.column_type {
            ColumnType::Decimal { scale } if *scale > MAX_DECIMAL_SCALE => {
                return Err(TableError::InvalidSchema(format!(
                    "column `{}` decimal scale {scale} exceeds maximum {MAX_DECIMAL_SCALE}",
                    self.name
                )));
            }
            ColumnType::Enum { values } => {
                if values.is_empty() {
                    return Err(TableError::InvalidSchema(format!(
                        "enum column `{}` must define at least one value",
                        self.name
                    )));
                }
                let mut seen = BTreeSet::new();
                for item in values {
                    let trimmed = item.trim();
                    if trimmed.is_empty() || trimmed != item {
                        return Err(TableError::InvalidSchema(format!(
                            "enum column `{}` contains empty or padded value `{item}`",
                            self.name
                        )));
                    }
                    if !seen.insert(item.as_str()) {
                        return Err(TableError::InvalidSchema(format!(
                            "enum column `{}` contains duplicate value `{item}`",
                            self.name
                        )));
                    }
                }
            }
            _ => {}
        }

        if let Some(default_val) = &self.default_value
            && !default_val.is_null()
        {
            CellValue::from_json(self, default_val)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TableSchemaFields", into = "TableSchemaFields")]
pub struct TableSchema {
    pub slug: TableSlug,
    pub title: Line,
    pub description: String,
    pub sensitive: bool,
    pub review_policy: TableReviewPolicy,
    pub columns: Vec<ColumnDef>,
    pub status: TableStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableSchemaFields {
    pub slug: TableSlug,
    pub title: Line,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub review_policy: TableReviewPolicy,
    pub columns: Vec<ColumnDef>,
    #[serde(default)]
    pub status: TableStatus,
}

impl TableSchema {
    pub fn from_fields(fields: TableSchemaFields) -> Result<Self, TableError> {
        Self::try_from(fields)
    }

    pub fn column(&self, name: &ColumnName) -> Option<&ColumnDef> {
        self.columns.iter().find(|column| &column.name == name)
    }

    pub fn validate(&self) -> Result<(), TableError> {
        if self.columns.is_empty() {
            return Err(TableError::InvalidSchema(format!(
                "table `{}` must define at least one column",
                self.slug
            )));
        }
        let mut seen = BTreeSet::new();
        for column in &self.columns {
            if !seen.insert(column.name.as_str()) {
                return Err(TableError::InvalidSchema(format!(
                    "table `{}` defines column `{}` more than once",
                    self.slug, column.name
                )));
            }
            column.validate()?;
        }
        Ok(())
    }
}

impl TryFrom<TableSchemaFields> for TableSchema {
    type Error = TableError;

    fn try_from(fields: TableSchemaFields) -> Result<Self, Self::Error> {
        let schema = Self {
            slug: fields.slug,
            title: fields.title,
            description: fields.description,
            sensitive: fields.sensitive,
            review_policy: fields.review_policy,
            columns: fields.columns,
            status: fields.status,
        };
        schema.validate()?;
        Ok(schema)
    }
}

impl From<TableSchema> for TableSchemaFields {
    fn from(schema: TableSchema) -> Self {
        Self {
            slug: schema.slug,
            title: schema.title,
            description: schema.description,
            sensitive: schema.sensitive,
            review_policy: schema.review_policy,
            columns: schema.columns,
            status: schema.status,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum AlterTableOp {
    AddColumn {
        column: ColumnDef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backfill: Option<serde_json::Value>,
    },
    RenameColumn {
        from: ColumnName,
        to: ColumnName,
    },
    DeprecateColumn {
        column: ColumnName,
    },
    DropColumn {
        column: ColumnName,
        #[serde(default)]
        allow_data_loss: bool,
    },
    UpdateMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sensitive: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_policy: Option<TableReviewPolicy>,
    },
}

/// In-memory catalog of table schemas used for pure query compilation and
/// validation without performing any I/O.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TableCatalog {
    tables: BTreeMap<TableSlug, TableSchema>,
}

impl TableCatalog {
    pub fn new(schemas: impl IntoIterator<Item = TableSchema>) -> Self {
        let mut tables = BTreeMap::new();
        for schema in schemas {
            tables.insert(schema.slug.clone(), schema);
        }
        Self { tables }
    }

    pub fn insert(&mut self, schema: TableSchema) {
        self.tables.insert(schema.slug.clone(), schema);
    }

    pub fn get(&self, slug: &TableSlug) -> Option<&TableSchema> {
        self.tables.get(slug)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&TableSlug, &TableSchema)> {
        self.tables.iter()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    #[test]
    fn validates_table_slugs_and_column_names() {
        assert!(TableSlug::new("salary-history").is_ok());
        assert!(TableSlug::new("a").is_ok());
        assert!(TableSlug::new("renovation_payments_2026").is_ok());

        for bad in [
            "",
            "1table",
            "-table",
            "_table",
            "Salary",
            "a b",
            "a.b",
            "a/b",
            "a;DROP TABLE entries",
            &"a".repeat(64),
        ] {
            assert!(TableSlug::new(bad).is_err(), "{bad:?}");
        }

        assert!(ColumnName::new("person_id").is_ok());
        assert!(ColumnName::new("valid_from").is_ok());
        for bad in [
            "",
            "_row_id",
            "_status",
            "_custom",
            "1col",
            "col-name",
            "ColName",
            "select",
            "SELECT",
            "from",
            "where",
            "join",
            "group",
            "order",
            "table",
            "rowid",
            "oid",
            "drop",
            "union",
            &"c".repeat(64),
        ] {
            assert!(ColumnName::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn schema_validation_checks_columns_enums_and_defaults() {
        let valid = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("renovation-payments").unwrap(),
            title: Line::new("Renovation Payments").unwrap(),
            description: "Expenses".to_owned(),
            sensitive: false,
            review_policy: TableReviewPolicy::PendingReview,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("amount").unwrap(),
                    column_type: ColumnType::Money {
                        default_currency: Some(CurrencyCode::new("usd").unwrap()),
                    },
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("phase").unwrap(),
                    column_type: ColumnType::Enum {
                        values: vec!["rough".to_owned(), "finish".to_owned()],
                    },
                    required: false,
                    deprecated: false,
                    default_value: Some(json!("rough")),
                    description: None,
                },
            ],
        });
        assert!(valid.is_ok());

        // Invalid default enum value rejected.
        let bad_default = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("test-tbl").unwrap(),
            title: Line::new("Test").unwrap(),
            description: String::new(),
            sensitive: false,
            review_policy: TableReviewPolicy::AutoApply,
            status: TableStatus::Active,
            columns: vec![ColumnDef {
                name: ColumnName::new("phase").unwrap(),
                column_type: ColumnType::Enum {
                    values: vec!["rough".to_owned()],
                },
                required: false,
                deprecated: false,
                default_value: Some(json!("invalid")),
                description: None,
            }],
        });
        assert!(bad_default.is_err());

        // Duplicate columns rejected.
        let dup_col = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("test-tbl").unwrap(),
            title: Line::new("Test").unwrap(),
            description: String::new(),
            sensitive: false,
            review_policy: TableReviewPolicy::AutoApply,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("note").unwrap(),
                    column_type: ColumnType::Text,
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("note").unwrap(),
                    column_type: ColumnType::Integer,
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
            ],
        });
        assert!(dup_col.is_err());
    }

    proptest! {
        #[test]
        fn prop_valid_and_invalid_table_slugs(raw in "\\PC{0,80}") {
            let parsed = TableSlug::new(&raw);
            let expected = !raw.is_empty()
                && raw.len() <= 63
                && raw.as_bytes()[0].is_ascii_lowercase()
                && raw.as_bytes()[1..].iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
            prop_assert_eq!(parsed.is_ok(), expected);
        }

        #[test]
        fn prop_valid_and_invalid_column_names(raw in "[a-zA-Z0-9_\\-;\"' ]{0,70}") {
            let parsed = ColumnName::new(&raw);
            let expected = !raw.is_empty()
                && raw.len() <= 63
                && raw.as_bytes()[0].is_ascii_lowercase()
                && raw.as_bytes()[1..].iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
                && !is_sqlite_reserved_keyword(&raw);
            prop_assert_eq!(parsed.is_ok(), expected);
        }
    }
}
