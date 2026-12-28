use mnemosyne_core::CheckedValueError;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TableError {
    #[error(
        "invalid table slug `{0}`: must match ^[a-z][a-z0-9_-]{{0,62}}$ (1-63 lowercase ASCII chars, starting with a-z)"
    )]
    InvalidTableSlug(String),

    #[error("invalid column name `{name}`: {reason}")]
    InvalidColumnName { name: String, reason: &'static str },

    #[error("invalid currency code `{0}`: expected 3 ASCII letters (e.g. USD, AMD, EUR)")]
    InvalidCurrencyCode(String),

    #[error("invalid row id `{0}`: expected `row_<26-char-ulid>`")]
    InvalidRowId(String),

    #[error("invalid table schema: {0}")]
    InvalidSchema(String),

    #[error("invalid cell `{column}`: {reason}")]
    InvalidCell { column: String, reason: String },

    #[error("invalid table query: {0}")]
    InvalidQuery(String),

    #[error(transparent)]
    Core(#[from] CheckedValueError),
}
