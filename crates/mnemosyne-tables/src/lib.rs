//! Pure relational table schemas, strict row validation, and parameterized
//! SQL query compilation. Zero I/O and zero web/DB dependencies live here.

mod error;
mod query;
mod row;
mod schema;

pub use error::TableError;
pub use query::{
    ColumnOrSystem, ColumnRef, CompiledColumn, CompiledQuery, FilterSpec, JoinKind, JoinSpec,
    MAX_QUERY_LIMIT, MAX_QUERY_OFFSET, OrderBySpec, OrderTarget, ProjectedValueKind, QueryLimit,
    QuerySpec, SelectExpr, SortDirection, SqlValue, SystemColumn,
};
pub use row::{
    CellValue, RowId, RowStatus, TableRow, parse_and_validate_row_cells, validate_typed_row_cells,
};
pub use schema::{
    AlterTableOp, ColumnDef, ColumnName, ColumnType, CurrencyCode, MAX_DECIMAL_SCALE, TableCatalog,
    TableReviewPolicy, TableSchema, TableSchemaFields, TableSlug, TableStatus,
    is_sqlite_reserved_keyword,
};
