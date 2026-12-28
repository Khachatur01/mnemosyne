use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use chrono::{NaiveDate, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::TableError;
use crate::row::CellValue;
use crate::schema::{
    ColumnDef, ColumnName, ColumnType, TableCatalog, TableSchema, TableSlug, TableStatus,
};

pub const MAX_QUERY_LIMIT: u16 = 500;
pub const MAX_QUERY_OFFSET: u32 = 100_000;

/// Checked `1..=500` limit for [`QuerySpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct QueryLimit(u16);

impl QueryLimit {
    pub fn new(value: u16) -> Result<Self, TableError> {
        if (1..=MAX_QUERY_LIMIT).contains(&value) {
            Ok(Self(value))
        } else {
            Err(TableError::InvalidQuery(format!(
                "limit must be between 1 and {MAX_QUERY_LIMIT}, got {value}"
            )))
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

impl Default for QueryLimit {
    fn default() -> Self {
        Self(100)
    }
}

impl TryFrom<u16> for QueryLimit {
    type Error = TableError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<QueryLimit> for u16 {
    fn from(limit: QueryLimit) -> Self {
        limit.0
    }
}

/// Built-in system columns present on every `tbl_<slug>` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SystemColumn {
    #[serde(rename = "_row_id")]
    RowId,
    #[serde(rename = "_status")]
    Status,
    #[serde(rename = "_created_at")]
    CreatedAt,
    #[serde(rename = "_updated_at")]
    UpdatedAt,
    #[serde(rename = "_source")]
    Source,
}

impl SystemColumn {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RowId => "_row_id",
            Self::Status => "_status",
            Self::CreatedAt => "_created_at",
            Self::UpdatedAt => "_updated_at",
            Self::Source => "_source",
        }
    }

    pub fn sql_ident(self) -> &'static str {
        match self {
            Self::RowId => "\"_row_id\"",
            Self::Status => "\"_status\"",
            Self::CreatedAt => "\"_created_at\"",
            Self::UpdatedAt => "\"_updated_at\"",
            Self::Source => "\"_source\"",
        }
    }

    pub fn value_kind(self) -> ProjectedValueKind {
        match self {
            Self::RowId => ProjectedValueKind::RowRef,
            Self::Status | Self::Source => ProjectedValueKind::Text,
            Self::CreatedAt | Self::UpdatedAt => ProjectedValueKind::DateTime,
        }
    }

    pub fn is_orderable(self) -> bool {
        true
    }
}

/// Reference to either a built-in system column (`_row_id`, etc.) or a checked user [`ColumnName`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ColumnOrSystem {
    System(SystemColumn),
    User(ColumnName),
}

impl ColumnOrSystem {
    pub fn new(raw: &str) -> Result<Self, TableError> {
        match raw {
            "_row_id" => Ok(Self::System(SystemColumn::RowId)),
            "_status" => Ok(Self::System(SystemColumn::Status)),
            "_created_at" => Ok(Self::System(SystemColumn::CreatedAt)),
            "_updated_at" => Ok(Self::System(SystemColumn::UpdatedAt)),
            "_source" => Ok(Self::System(SystemColumn::Source)),
            _ => Ok(Self::User(ColumnName::new(raw)?)),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::System(sys) => sys.as_str(),
            Self::User(col) => col.as_str(),
        }
    }

    pub fn sql_ident(&self) -> String {
        match self {
            Self::System(sys) => sys.sql_ident().to_owned(),
            Self::User(col) => col.sql_ident(),
        }
    }
}

impl fmt::Display for ColumnOrSystem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ColumnOrSystem {
    type Err = TableError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for ColumnOrSystem {
    type Error = TableError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<ColumnOrSystem> for String {
    fn from(value: ColumnOrSystem) -> Self {
        value.as_str().to_owned()
    }
}

impl From<ColumnName> for ColumnOrSystem {
    fn from(col: ColumnName) -> Self {
        Self::User(col)
    }
}

impl From<SystemColumn> for ColumnOrSystem {
    fn from(sys: SystemColumn) -> Self {
        Self::System(sys)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableSlug>,
    pub column: ColumnOrSystem,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinKind {
    #[default]
    Inner,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinSpec {
    #[serde(default)]
    pub kind: JoinKind,
    pub table: TableSlug,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<TableSlug>,
    pub on_left: ColumnRef,
    pub on_right: ColumnRef,
}

fn default_true() -> bool {
    true
}

fn default_valid_from() -> ColumnName {
    ColumnName::new("valid_from").expect("valid_from is valid ColumnName")
}

fn default_valid_to() -> ColumnName {
    ColumnName::new("valid_to").expect("valid_to is valid ColumnName")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum FilterSpec {
    Eq {
        column: ColumnRef,
        value: Value,
    },
    Ne {
        column: ColumnRef,
        value: Value,
    },
    Gt {
        column: ColumnRef,
        value: Value,
    },
    Gte {
        column: ColumnRef,
        value: Value,
    },
    Lt {
        column: ColumnRef,
        value: Value,
    },
    Lte {
        column: ColumnRef,
        value: Value,
    },
    In {
        column: ColumnRef,
        values: Vec<Value>,
    },
    Contains {
        column: ColumnRef,
        text: String,
    },
    IsNull {
        column: ColumnRef,
        #[serde(default = "default_true")]
        is_null: bool,
    },
    AsOfDate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        table: Option<TableSlug>,
        date: NaiveDate,
        #[serde(default = "default_valid_from")]
        valid_from_column: ColumnName,
        #[serde(default = "default_valid_to")]
        valid_to_column: ColumnName,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "agg", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum SelectExpr {
    Col {
        column: ColumnRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
    Sum {
        column: ColumnRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
    Avg {
        column: ColumnRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
    Min {
        column: ColumnRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
    Max {
        column: ColumnRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
    Count {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        column: Option<ColumnRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<ColumnName>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OrderTarget {
    Column(ColumnRef),
    Alias(ColumnName),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderBySpec {
    pub target: OrderTarget,
    #[serde(default)]
    pub direction: SortDirection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySpec {
    pub from: TableSlug,
    #[serde(default)]
    pub joins: Vec<JoinSpec>,
    #[serde(default)]
    pub filters: Vec<FilterSpec>,
    #[serde(default)]
    pub group_by: Vec<ColumnRef>,
    #[serde(default)]
    pub select: Vec<SelectExpr>,
    #[serde(default)]
    pub order_by: Vec<OrderBySpec>,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub limit: QueryLimit,
    #[serde(default)]
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectedValueKind {
    Text,
    Integer,
    Decimal,
    Money,
    Bool,
    Date,
    DateTime,
    Enum,
    EntityRef,
    RowRef,
    MultiEntityRef,
    Attachment,
    AggregateFloat,
    AggregateInteger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledColumn {
    pub name: String,
    pub kind: ProjectedValueKind,
    /// Number of SQL columns consumed in the result row (2 for `Money` `Col`, 1 otherwise).
    pub sql_columns: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledQuery {
    pub sql: String,
    pub params: Vec<SqlValue>,
    pub columns: Vec<CompiledColumn>,
}

struct TableBinding<'a> {
    sql_alias: String,
    logical_name: TableSlug,
    schema: &'a TableSchema,
}

enum ResolvedColumn<'a> {
    System {
        sql_alias: String,
        sys: SystemColumn,
    },
    User {
        sql_alias: String,
        def: &'a ColumnDef,
    },
}

impl<'a> ResolvedColumn<'a> {
    fn sql_expr(&self) -> String {
        match self {
            Self::System { sql_alias, sys } => format!("{sql_alias}.{}", sys.sql_ident()),
            Self::User { sql_alias, def } => format!("{sql_alias}.{}", def.name.sql_ident()),
        }
    }

    fn currency_sql_expr(&self) -> Option<String> {
        match self {
            Self::User { sql_alias, def }
                if matches!(def.column_type, ColumnType::Money { .. }) =>
            {
                Some(format!("{sql_alias}.{}", def.name.currency_sql_ident()))
            }
            _ => None,
        }
    }

    fn projected_kind(&self) -> ProjectedValueKind {
        match self {
            Self::System { sys, .. } => sys.value_kind(),
            Self::User { def, .. } => projected_kind_for_type(&def.column_type),
        }
    }

    fn is_orderable(&self) -> bool {
        match self {
            Self::System { sys, .. } => sys.is_orderable(),
            Self::User { def, .. } => def.column_type.is_orderable(),
        }
    }
}

fn projected_kind_for_type(column_type: &ColumnType) -> ProjectedValueKind {
    match column_type {
        ColumnType::Text => ProjectedValueKind::Text,
        ColumnType::Integer => ProjectedValueKind::Integer,
        ColumnType::Decimal { .. } => ProjectedValueKind::Decimal,
        ColumnType::Money { .. } => ProjectedValueKind::Money,
        ColumnType::Bool => ProjectedValueKind::Bool,
        ColumnType::Date => ProjectedValueKind::Date,
        ColumnType::DateTime => ProjectedValueKind::DateTime,
        ColumnType::Enum { .. } => ProjectedValueKind::Enum,
        ColumnType::EntityRef { .. } => ProjectedValueKind::EntityRef,
        ColumnType::RowRef { .. } => ProjectedValueKind::RowRef,
        ColumnType::MultiEntityRef { .. } => ProjectedValueKind::MultiEntityRef,
        ColumnType::Attachment => ProjectedValueKind::Attachment,
    }
}

impl QuerySpec {
    pub fn compile(&self, catalog: &TableCatalog) -> Result<CompiledQuery, TableError> {
        if self.offset > MAX_QUERY_OFFSET {
            return Err(TableError::InvalidQuery(format!(
                "offset {} exceeds maximum {MAX_QUERY_OFFSET}",
                self.offset
            )));
        }

        let from_schema = require_table(catalog, &self.from, self.include_archived)?;
        let mut bindings = vec![TableBinding {
            sql_alias: "t0".to_owned(),
            logical_name: self.from.clone(),
            schema: from_schema,
        }];
        let mut seen_logical_names = BTreeSet::from([self.from.clone()]);

        let mut join_clauses = Vec::with_capacity(self.joins.len());
        for (join_idx, join) in self.joins.iter().enumerate() {
            let join_schema = require_table(catalog, &join.table, self.include_archived)?;
            let logical_name = join.alias.clone().unwrap_or_else(|| join.table.clone());
            if !seen_logical_names.insert(logical_name.clone()) {
                return Err(TableError::InvalidQuery(format!(
                    "table or alias `{logical_name}` appears more than once in query; provide a distinct join alias"
                )));
            }
            let right_binding = TableBinding {
                sql_alias: format!("t{}", join_idx + 1),
                logical_name,
                schema: join_schema,
            };

            // One side of the join condition must belong to `bindings` (prior tables)
            // and the other side to `right_binding`.
            let left_in_prior = resolve_column(&bindings, &join.on_left);
            let right_in_prior = resolve_column(&bindings, &join.on_right);
            let left_in_new = resolve_column(std::slice::from_ref(&right_binding), &join.on_left);
            let right_in_new = resolve_column(std::slice::from_ref(&right_binding), &join.on_right);

            let (left_expr, right_expr) = match (left_in_prior, right_in_new) {
                (Ok(left_col), Ok(right_col)) => (left_col.sql_expr(), right_col.sql_expr()),
                _ => match (right_in_prior, left_in_new) {
                    (Ok(left_col), Ok(right_col)) => (left_col.sql_expr(), right_col.sql_expr()),
                    _ => {
                        return Err(TableError::InvalidQuery(format!(
                            "join on `{}` must connect a prior table column to a column on `{}`",
                            join.table, right_binding.logical_name
                        )));
                    }
                },
            };

            let join_kw = match join.kind {
                JoinKind::Inner => "INNER JOIN",
                JoinKind::Left => "LEFT JOIN",
            };
            let status_guard = if self.include_archived {
                String::new()
            } else {
                format!(" AND {}.\"_status\" = 'active'", right_binding.sql_alias)
            };
            join_clauses.push(format!(
                "{join_kw} {} AS {} ON {left_expr} = {right_expr}{status_guard}",
                join_schema.slug.quoted_sql_table_name(),
                right_binding.sql_alias
            ));
            bindings.push(right_binding);
        }

        let mut params: Vec<SqlValue> = Vec::new();
        let mut where_parts: Vec<String> = Vec::new();
        if !self.include_archived {
            where_parts.push("t0.\"_status\" = 'active'".to_owned());
        }

        for filter in &self.filters {
            let clause = compile_filter(&bindings, filter, &mut params)?;
            where_parts.push(clause);
        }

        let mut group_by_sql = Vec::new();
        for group_col in &self.group_by {
            let resolved = resolve_column(&bindings, group_col)?;
            group_by_sql.push(resolved.sql_expr());
        }

        let mut select_sql = Vec::new();
        let mut compiled_columns = Vec::new();
        let mut output_names = BTreeSet::new();

        if self.select.is_empty() {
            if !self.group_by.is_empty() {
                return Err(TableError::InvalidQuery(
                    "`select` cannot be empty when `group_by` is used".to_owned(),
                ));
            }
            for sys in [
                SystemColumn::RowId,
                SystemColumn::Status,
                SystemColumn::CreatedAt,
                SystemColumn::UpdatedAt,
                SystemColumn::Source,
            ] {
                let name = sys.as_str().to_owned();
                output_names.insert(name.clone());
                select_sql.push(format!("t0.{} AS \"{}\"", sys.sql_ident(), name));
                compiled_columns.push(CompiledColumn {
                    name,
                    kind: sys.value_kind(),
                    sql_columns: 1,
                });
            }
            for col in &from_schema.columns {
                let name = col.name.as_str().to_owned();
                output_names.insert(name.clone());
                let kind = projected_kind_for_type(&col.column_type);
                select_sql.push(format!("t0.{} AS \"{}\"", col.name.sql_ident(), name));
                if matches!(col.column_type, ColumnType::Money { .. }) {
                    select_sql.push(format!(
                        "t0.{} AS \"{}\"",
                        col.name.currency_sql_ident(),
                        col.name.currency_sql_col()
                    ));
                    compiled_columns.push(CompiledColumn {
                        name,
                        kind,
                        sql_columns: 2,
                    });
                } else {
                    compiled_columns.push(CompiledColumn {
                        name,
                        kind,
                        sql_columns: 1,
                    });
                }
            }
        } else {
            for expr in &self.select {
                compile_select_expr(
                    &bindings,
                    expr,
                    &mut output_names,
                    &mut select_sql,
                    &mut compiled_columns,
                )?;
            }
        }

        let mut order_by_sql = Vec::new();
        for order in &self.order_by {
            let dir = match order.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            let target_expr = match &order.target {
                OrderTarget::Column(col_ref) => {
                    let resolved = resolve_column(&bindings, col_ref)?;
                    if !resolved.is_orderable() {
                        return Err(TableError::InvalidQuery(format!(
                            "column `{}` is not orderable",
                            col_ref.column
                        )));
                    }
                    resolved.sql_expr()
                }
                OrderTarget::Alias(alias_name) => {
                    if output_names.contains(alias_name.as_str()) {
                        alias_name.sql_ident()
                    } else {
                        let col_ref = ColumnRef {
                            table: None,
                            column: ColumnOrSystem::User(alias_name.clone()),
                        };
                        let resolved = resolve_column(&bindings, &col_ref)?;
                        if !resolved.is_orderable() {
                            return Err(TableError::InvalidQuery(format!(
                                "column `{}` is not orderable",
                                alias_name
                            )));
                        }
                        resolved.sql_expr()
                    }
                }
            };
            order_by_sql.push(format!("{target_expr} {dir}"));
        }

        let mut sql = format!(
            "SELECT {} FROM {} AS t0",
            select_sql.join(", "),
            from_schema.slug.quoted_sql_table_name()
        );
        if !join_clauses.is_empty() {
            sql.push(' ');
            sql.push_str(&join_clauses.join(" "));
        }
        if !where_parts.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_parts.join(" AND "));
        }
        if !group_by_sql.is_empty() {
            sql.push_str(" GROUP BY ");
            sql.push_str(&group_by_sql.join(", "));
        }
        if !order_by_sql.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(&order_by_sql.join(", "));
        }

        let limit_idx = push_param(&mut params, SqlValue::Integer(i64::from(self.limit.get())));
        let offset_idx = push_param(&mut params, SqlValue::Integer(i64::from(self.offset)));
        sql.push_str(&format!(" LIMIT {limit_idx} OFFSET {offset_idx}"));

        Ok(CompiledQuery {
            sql,
            params,
            columns: compiled_columns,
        })
    }
}

fn require_table<'a>(
    catalog: &'a TableCatalog,
    slug: &TableSlug,
    include_archived: bool,
) -> Result<&'a TableSchema, TableError> {
    let schema = catalog
        .get(slug)
        .ok_or_else(|| TableError::InvalidQuery(format!("unknown table `{slug}`")))?;
    if schema.status == TableStatus::Archived && !include_archived {
        return Err(TableError::InvalidQuery(format!(
            "table `{slug}` is archived"
        )));
    }
    Ok(schema)
}

fn resolve_column<'a>(
    bindings: &[TableBinding<'a>],
    col_ref: &ColumnRef,
) -> Result<ResolvedColumn<'a>, TableError> {
    let candidates: Vec<&TableBinding<'a>> = match &col_ref.table {
        Some(target_table) => {
            let binding = bindings
                .iter()
                .find(|binding| &binding.logical_name == target_table)
                .ok_or_else(|| {
                    TableError::InvalidQuery(format!(
                        "table `{target_table}` is not in this query's FROM or JOIN clauses"
                    ))
                })?;
            vec![binding]
        }
        None => bindings.iter().collect(),
    };

    let mut matches = Vec::new();
    for binding in candidates {
        match &col_ref.column {
            ColumnOrSystem::System(sys) => {
                matches.push(ResolvedColumn::System {
                    sql_alias: binding.sql_alias.clone(),
                    sys: *sys,
                });
            }
            ColumnOrSystem::User(col_name) => {
                if let Some(def) = binding.schema.column(col_name) {
                    matches.push(ResolvedColumn::User {
                        sql_alias: binding.sql_alias.clone(),
                        def,
                    });
                }
            }
        }
    }

    match matches.len() {
        0 => Err(TableError::InvalidQuery(format!(
            "unknown column `{}`{}",
            col_ref.column,
            col_ref
                .table
                .as_ref()
                .map(|t| format!(" on table `{t}`"))
                .unwrap_or_default()
        ))),
        1 => Ok(matches.remove(0)),
        _ => Err(TableError::InvalidQuery(format!(
            "ambiguous column `{}`; qualify it with `table`",
            col_ref.column
        ))),
    }
}

fn compile_select_expr(
    bindings: &[TableBinding<'_>],
    expr: &SelectExpr,
    output_names: &mut BTreeSet<String>,
    select_sql: &mut Vec<String>,
    compiled_columns: &mut Vec<CompiledColumn>,
) -> Result<(), TableError> {
    let mut reserve_name = |name: String| -> Result<String, TableError> {
        if !output_names.insert(name.clone()) {
            return Err(TableError::InvalidQuery(format!(
                "duplicate output column `{name}`; provide a distinct `alias`"
            )));
        }
        Ok(name)
    };

    match expr {
        SelectExpr::Col { column, alias } => {
            let resolved = resolve_column(bindings, column)?;
            let out_name = reserve_name(
                alias
                    .as_ref()
                    .map(|a| a.as_str().to_owned())
                    .unwrap_or_else(|| column.column.as_str().to_owned()),
            )?;
            let kind = resolved.projected_kind();
            select_sql.push(format!("{} AS \"{out_name}\"", resolved.sql_expr()));
            if let Some(curr_expr) = resolved.currency_sql_expr() {
                select_sql.push(format!("{curr_expr} AS \"_curr_{out_name}\""));
                compiled_columns.push(CompiledColumn {
                    name: out_name,
                    kind,
                    sql_columns: 2,
                });
            } else {
                compiled_columns.push(CompiledColumn {
                    name: out_name,
                    kind,
                    sql_columns: 1,
                });
            }
        }
        SelectExpr::Sum { column, alias } => {
            let resolved = resolve_column(bindings, column)?;
            let is_integer = matches!(
                resolved,
                ResolvedColumn::User {
                    def: ColumnDef {
                        column_type: ColumnType::Integer,
                        ..
                    },
                    ..
                }
            );
            let is_numeric = matches!(
                resolved,
                ResolvedColumn::User { def, .. } if def.column_type.is_numeric()
            );
            if !is_numeric {
                return Err(TableError::InvalidQuery(format!(
                    "`sum` requires a numeric column, got `{}`",
                    column.column
                )));
            }
            let out_name = reserve_name(
                alias
                    .as_ref()
                    .map(|a| a.as_str().to_owned())
                    .unwrap_or_else(|| format!("sum_{}", column.column.as_str())),
            )?;
            select_sql.push(format!("SUM({}) AS \"{out_name}\"", resolved.sql_expr()));
            compiled_columns.push(CompiledColumn {
                name: out_name,
                kind: if is_integer {
                    ProjectedValueKind::AggregateInteger
                } else {
                    ProjectedValueKind::AggregateFloat
                },
                sql_columns: 1,
            });
        }
        SelectExpr::Avg { column, alias } => {
            let resolved = resolve_column(bindings, column)?;
            let is_numeric = matches!(
                resolved,
                ResolvedColumn::User { def, .. } if def.column_type.is_numeric()
            );
            if !is_numeric {
                return Err(TableError::InvalidQuery(format!(
                    "`avg` requires a numeric column, got `{}`",
                    column.column
                )));
            }
            let out_name = reserve_name(
                alias
                    .as_ref()
                    .map(|a| a.as_str().to_owned())
                    .unwrap_or_else(|| format!("avg_{}", column.column.as_str())),
            )?;
            select_sql.push(format!("AVG({}) AS \"{out_name}\"", resolved.sql_expr()));
            compiled_columns.push(CompiledColumn {
                name: out_name,
                kind: ProjectedValueKind::AggregateFloat,
                sql_columns: 1,
            });
        }
        SelectExpr::Min { column, alias } | SelectExpr::Max { column, alias } => {
            let is_min = matches!(expr, SelectExpr::Min { .. });
            let fn_name = if is_min { "MIN" } else { "MAX" };
            let prefix = if is_min { "min" } else { "max" };
            let resolved = resolve_column(bindings, column)?;
            if !resolved.is_orderable() {
                return Err(TableError::InvalidQuery(format!(
                    "`{prefix}` requires an orderable column, got `{}`",
                    column.column
                )));
            }
            let out_name = reserve_name(
                alias
                    .as_ref()
                    .map(|a| a.as_str().to_owned())
                    .unwrap_or_else(|| format!("{prefix}_{}", column.column.as_str())),
            )?;
            let kind = match resolved.projected_kind() {
                ProjectedValueKind::Money => ProjectedValueKind::AggregateFloat,
                other => other,
            };
            select_sql.push(format!(
                "{fn_name}({}) AS \"{out_name}\"",
                resolved.sql_expr()
            ));
            compiled_columns.push(CompiledColumn {
                name: out_name,
                kind,
                sql_columns: 1,
            });
        }
        SelectExpr::Count { column, alias } => {
            let (expr_sql, default_name) = match column {
                Some(col_ref) => {
                    let resolved = resolve_column(bindings, col_ref)?;
                    (
                        format!("COUNT({})", resolved.sql_expr()),
                        format!("count_{}", col_ref.column.as_str()),
                    )
                }
                None => ("COUNT(*)".to_owned(), "count".to_owned()),
            };
            let out_name = reserve_name(
                alias
                    .as_ref()
                    .map(|a| a.as_str().to_owned())
                    .unwrap_or(default_name),
            )?;
            select_sql.push(format!("{expr_sql} AS \"{out_name}\""));
            compiled_columns.push(CompiledColumn {
                name: out_name,
                kind: ProjectedValueKind::AggregateInteger,
                sql_columns: 1,
            });
        }
    }
    Ok(())
}

fn compile_filter(
    bindings: &[TableBinding<'_>],
    filter: &FilterSpec,
    params: &mut Vec<SqlValue>,
) -> Result<String, TableError> {
    match filter {
        FilterSpec::Eq { column, value } => {
            compile_comparison(bindings, column, "=", value, params)
        }
        FilterSpec::Ne { column, value } => {
            compile_comparison(bindings, column, "!=", value, params)
        }
        FilterSpec::Gt { column, value } => {
            compile_ordered_comparison(bindings, column, ">", value, params)
        }
        FilterSpec::Gte { column, value } => {
            compile_ordered_comparison(bindings, column, ">=", value, params)
        }
        FilterSpec::Lt { column, value } => {
            compile_ordered_comparison(bindings, column, "<", value, params)
        }
        FilterSpec::Lte { column, value } => {
            compile_ordered_comparison(bindings, column, "<=", value, params)
        }
        FilterSpec::In { column, values } => {
            let resolved = resolve_column(bindings, column)?;
            if let ResolvedColumn::User { def, .. } = &resolved
                && matches!(
                    def.column_type,
                    ColumnType::MultiEntityRef { .. } | ColumnType::Money { .. }
                )
            {
                return Err(TableError::InvalidQuery(format!(
                    "`in` filter is not supported on `{}`",
                    column.column
                )));
            }
            if values.is_empty() {
                return Ok("1 = 0".to_owned());
            }
            let mut placeholders = Vec::with_capacity(values.len());
            for val in values {
                let sql_val = bind_value_for_column(&resolved, val)?;
                placeholders.push(push_param(params, sql_val));
            }
            Ok(format!(
                "{} IN ({})",
                resolved.sql_expr(),
                placeholders.join(", ")
            ))
        }
        FilterSpec::Contains { column, text } => {
            let resolved = resolve_column(bindings, column)?;
            match &resolved {
                ResolvedColumn::User { def, .. }
                    if matches!(def.column_type, ColumnType::MultiEntityRef { .. }) =>
                {
                    let entry_id = mnemosyne_core::EntryId::new(text).map_err(|e| {
                        TableError::InvalidQuery(format!(
                            "`contains` on multi_entity_ref `{}` requires valid entry id: {e}",
                            column.column
                        ))
                    })?;
                    let pattern = format!("%\"{}\"%", entry_id.as_str());
                    let idx = push_param(params, SqlValue::Text(pattern));
                    Ok(format!("{} LIKE {idx} ESCAPE '\\'", resolved.sql_expr()))
                }
                ResolvedColumn::User { def, .. }
                    if matches!(def.column_type, ColumnType::Text | ColumnType::Enum { .. }) =>
                {
                    let escaped = escape_like_literal(&text.to_lowercase());
                    let idx = push_param(params, SqlValue::Text(format!("%{escaped}%")));
                    Ok(format!(
                        "LOWER({}) LIKE {idx} ESCAPE '\\'",
                        resolved.sql_expr()
                    ))
                }
                ResolvedColumn::System {
                    sys: SystemColumn::Source,
                    ..
                } => {
                    let escaped = escape_like_literal(&text.to_lowercase());
                    let idx = push_param(params, SqlValue::Text(format!("%{escaped}%")));
                    Ok(format!(
                        "LOWER({}) LIKE {idx} ESCAPE '\\'",
                        resolved.sql_expr()
                    ))
                }
                _ => Err(TableError::InvalidQuery(format!(
                    "`contains` is only supported on text, enum, or multi_entity_ref columns (`{}`)",
                    column.column
                ))),
            }
        }
        FilterSpec::IsNull { column, is_null } => {
            let resolved = resolve_column(bindings, column)?;
            Ok(if *is_null {
                format!("{} IS NULL", resolved.sql_expr())
            } else {
                format!("{} IS NOT NULL", resolved.sql_expr())
            })
        }
        FilterSpec::AsOfDate {
            table,
            date,
            valid_from_column,
            valid_to_column,
        } => {
            let from_ref = ColumnRef {
                table: table.clone(),
                column: ColumnOrSystem::User(valid_from_column.clone()),
            };
            let to_ref = ColumnRef {
                table: table.clone(),
                column: ColumnOrSystem::User(valid_to_column.clone()),
            };
            let from_col = resolve_column(bindings, &from_ref)?;
            let to_col = resolve_column(bindings, &to_ref)?;

            let from_expr = date_comparable_expr(&from_col, valid_from_column.as_str())?;
            let to_expr = date_comparable_expr(&to_col, valid_to_column.as_str())?;

            let date_str = date.format("%Y-%m-%d").to_string();
            let p_from = push_param(params, SqlValue::Text(date_str.clone()));
            let p_to = push_param(params, SqlValue::Text(date_str));
            Ok(format!(
                "({from_expr} IS NULL OR {from_expr} <= {p_from}) AND ({to_expr} IS NULL OR {to_expr} > {p_to})"
            ))
        }
    }
}

fn date_comparable_expr(
    resolved: &ResolvedColumn<'_>,
    col_name: &str,
) -> Result<String, TableError> {
    match resolved {
        ResolvedColumn::User { def, .. } => match def.column_type {
            ColumnType::Date => Ok(resolved.sql_expr()),
            ColumnType::DateTime => Ok(format!("substr({}, 1, 10)", resolved.sql_expr())),
            _ => Err(TableError::InvalidQuery(format!(
                "`as_of_date` requires date or date_time column, `{col_name}` is not"
            ))),
        },
        ResolvedColumn::System { .. } => Err(TableError::InvalidQuery(format!(
            "`as_of_date` cannot use system column `{col_name}`"
        ))),
    }
}

fn compile_ordered_comparison(
    bindings: &[TableBinding<'_>],
    column: &ColumnRef,
    op: &str,
    value: &Value,
    params: &mut Vec<SqlValue>,
) -> Result<String, TableError> {
    let resolved = resolve_column(bindings, column)?;
    if !resolved.is_orderable() {
        return Err(TableError::InvalidQuery(format!(
            "operator `{op}` is not supported on non-orderable column `{}`",
            column.column
        )));
    }
    compile_resolved_comparison(&resolved, column, op, value, params)
}

fn compile_comparison(
    bindings: &[TableBinding<'_>],
    column: &ColumnRef,
    op: &str,
    value: &Value,
    params: &mut Vec<SqlValue>,
) -> Result<String, TableError> {
    let resolved = resolve_column(bindings, column)?;
    if let ResolvedColumn::User { def, .. } = &resolved
        && matches!(def.column_type, ColumnType::MultiEntityRef { .. })
    {
        return Err(TableError::InvalidQuery(format!(
            "use `contains` instead of `{op}` on multi_entity_ref column `{}`",
            column.column
        )));
    }
    compile_resolved_comparison(&resolved, column, op, value, params)
}

fn compile_resolved_comparison(
    resolved: &ResolvedColumn<'_>,
    column: &ColumnRef,
    op: &str,
    value: &Value,
    params: &mut Vec<SqlValue>,
) -> Result<String, TableError> {
    if let ResolvedColumn::User { def, .. } = resolved
        && matches!(def.column_type, ColumnType::Money { .. })
    {
        match value {
            Value::Number(num) => {
                let amount = num.as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                    TableError::InvalidQuery(format!(
                        "filter value for `{}` must be finite",
                        column.column
                    ))
                })?;
                let idx = push_param(params, SqlValue::Real(amount));
                return Ok(format!("{} {op} {idx}", resolved.sql_expr()));
            }
            Value::Object(_) => {
                let Some(CellValue::Money { amount, currency }) = CellValue::from_json(def, value)?
                else {
                    return Err(TableError::InvalidQuery(
                        "null value requires is_null".to_owned(),
                    ));
                };
                let p_amt = push_param(params, SqlValue::Real(amount));
                let p_curr = push_param(params, SqlValue::Text(currency.as_str().to_owned()));
                let curr_expr = resolved
                    .currency_sql_expr()
                    .expect("Money column has currency expr");
                return Ok(format!(
                    "({} {op} {p_amt} AND {curr_expr} = {p_curr})",
                    resolved.sql_expr()
                ));
            }
            _ => {
                return Err(TableError::InvalidQuery(format!(
                    "money filter on `{}` expects number or {{ amount, currency }}",
                    column.column
                )));
            }
        }
    }

    let sql_val = bind_value_for_column(resolved, value)?;
    let idx = push_param(params, sql_val);
    Ok(format!("{} {op} {idx}", resolved.sql_expr()))
}

fn bind_value_for_column(
    resolved: &ResolvedColumn<'_>,
    value: &Value,
) -> Result<SqlValue, TableError> {
    if value.is_null() {
        return Err(TableError::InvalidQuery(
            "null comparison values must use `is_null` filter".to_owned(),
        ));
    }
    match resolved {
        ResolvedColumn::System { sys, .. } => match sys {
            SystemColumn::RowId => {
                let text = value.as_str().ok_or_else(|| {
                    TableError::InvalidQuery("_row_id filter must be a string".to_owned())
                })?;
                let row_id = crate::row::RowId::new(text)?;
                Ok(SqlValue::Text(row_id.as_str().to_owned()))
            }
            SystemColumn::Status => {
                let text = value.as_str().ok_or_else(|| {
                    TableError::InvalidQuery("_status filter must be a string".to_owned())
                })?;
                let status: crate::row::RowStatus = text.parse()?;
                Ok(SqlValue::Text(status.as_str().to_owned()))
            }
            SystemColumn::CreatedAt | SystemColumn::UpdatedAt => {
                let text = value.as_str().ok_or_else(|| {
                    TableError::InvalidQuery("timestamp filter must be RFC3339 string".to_owned())
                })?;
                let dt = chrono::DateTime::parse_from_rfc3339(text)
                    .map_err(|e| TableError::InvalidQuery(format!("invalid timestamp: {e}")))?
                    .with_timezone(&chrono::Utc);
                Ok(SqlValue::Text(
                    dt.to_rfc3339_opts(SecondsFormat::Secs, true),
                ))
            }
            SystemColumn::Source => {
                let text = value.as_str().ok_or_else(|| {
                    TableError::InvalidQuery("_source filter must be a string".to_owned())
                })?;
                Ok(SqlValue::Text(text.to_owned()))
            }
        },
        ResolvedColumn::User { def, .. } => {
            let Some(cell) = CellValue::from_json(def, value)? else {
                return Err(TableError::InvalidQuery(
                    "null comparison values must use `is_null` filter".to_owned(),
                ));
            };
            Ok(cell_to_sql_scalar(&cell))
        }
    }
}

fn cell_to_sql_scalar(cell: &CellValue) -> SqlValue {
    match cell {
        CellValue::Text(s) | CellValue::Enum(s) => SqlValue::Text(s.clone()),
        CellValue::Integer(i) => SqlValue::Integer(*i),
        CellValue::Decimal(d) => SqlValue::Real(*d),
        CellValue::Money { amount, .. } => SqlValue::Real(*amount),
        CellValue::Bool(b) => SqlValue::Integer(i64::from(*b)),
        CellValue::Date(d) => SqlValue::Text(d.format("%Y-%m-%d").to_string()),
        CellValue::DateTime(dt) => SqlValue::Text(dt.to_rfc3339_opts(SecondsFormat::Secs, true)),
        CellValue::EntityRef(id) => SqlValue::Text(id.as_str().to_owned()),
        CellValue::RowRef(id) => SqlValue::Text(id.as_str().to_owned()),
        CellValue::Attachment(att) => SqlValue::Text(att.as_str().to_owned()),
        CellValue::MultiEntityRef(ids) => SqlValue::Text(
            serde_json::to_string(&ids.iter().map(|id| id.as_str()).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_owned()),
        ),
    }
}

fn push_param(params: &mut Vec<SqlValue>, value: SqlValue) -> String {
    params.push(value);
    format!("?{}", params.len())
}

fn escape_like_literal(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use mnemosyne_core::{EntryTypeName, Line};
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;
    use crate::schema::{CurrencyCode, TableReviewPolicy, TableSchemaFields};

    fn test_catalog() -> TableCatalog {
        let budget = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("renovation-budget").unwrap(),
            title: Line::new("Renovation Budget").unwrap(),
            description: String::new(),
            sensitive: false,
            review_policy: TableReviewPolicy::PendingReview,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("category").unwrap(),
                    column_type: ColumnType::Text,
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("budgeted").unwrap(),
                    column_type: ColumnType::Money {
                        default_currency: Some(CurrencyCode::new("USD").unwrap()),
                    },
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
            ],
        })
        .unwrap();

        let payments = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("renovation-payments").unwrap(),
            title: Line::new("Renovation Payments").unwrap(),
            description: String::new(),
            sensitive: false,
            review_policy: TableReviewPolicy::AutoApply,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("budget_id").unwrap(),
                    column_type: ColumnType::RowRef {
                        target_table: TableSlug::new("renovation-budget").unwrap(),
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
                    name: ColumnName::new("paid_on").unwrap(),
                    column_type: ColumnType::Date,
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
            ],
        })
        .unwrap();

        let salary = TableSchema::from_fields(TableSchemaFields {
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
                        target_types: vec![EntryTypeName::new("person").unwrap()],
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
                    name: ColumnName::new("valid_from").unwrap(),
                    column_type: ColumnType::Date,
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("valid_to").unwrap(),
                    column_type: ColumnType::Date,
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
            ],
        })
        .unwrap();

        TableCatalog::new([budget, payments, salary])
    }

    #[test]
    fn compiles_join_group_by_sum_safely() {
        let catalog = test_catalog();
        let spec: QuerySpec = serde_json::from_value(json!({
            "from": "renovation-payments",
            "joins": [{
                "kind": "inner",
                "table": "renovation-budget",
                "on_left": { "table": "renovation-payments", "column": "budget_id" },
                "on_right": { "table": "renovation-budget", "column": "_row_id" }
            }],
            "group_by": [{ "table": "renovation-budget", "column": "category" }],
            "select": [
                { "agg": "col", "column": { "table": "renovation-budget", "column": "category" } },
                { "agg": "sum", "column": { "table": "renovation-payments", "column": "amount" }, "alias": "total_spent" }
            ],
            "order_by": [{ "target": "total_spent", "direction": "desc" }],
            "limit": 50
        }))
        .unwrap();

        let compiled = spec.compile(&catalog).unwrap();
        assert_eq!(
            compiled.sql,
            "SELECT t1.\"category\" AS \"category\", SUM(t0.\"amount\") AS \"total_spent\" \
             FROM \"tbl_renovation_payments\" AS t0 \
             INNER JOIN \"tbl_renovation_budget\" AS t1 ON t0.\"budget_id\" = t1.\"_row_id\" AND t1.\"_status\" = 'active' \
             WHERE t0.\"_status\" = 'active' \
             GROUP BY t1.\"category\" \
             ORDER BY \"total_spent\" DESC \
             LIMIT ?1 OFFSET ?2"
        );
        assert_eq!(
            compiled.params,
            vec![SqlValue::Integer(50), SqlValue::Integer(0)]
        );
    }

    #[test]
    fn compiles_as_of_date_filter_with_bound_parameters() {
        let catalog = test_catalog();
        let spec: QuerySpec = serde_json::from_value(json!({
            "from": "salary-history",
            "filters": [
                { "op": "as_of_date", "date": "2025-06-01" }
            ]
        }))
        .unwrap();

        let compiled = spec.compile(&catalog).unwrap();
        assert!(compiled.sql.contains(
            "(t0.\"valid_from\" IS NULL OR t0.\"valid_from\" <= ?1) AND (t0.\"valid_to\" IS NULL OR t0.\"valid_to\" > ?2)"
        ));
        assert_eq!(compiled.params[0], SqlValue::Text("2025-06-01".to_owned()));
        assert_eq!(compiled.params[1], SqlValue::Text("2025-06-01".to_owned()));
    }

    #[test]
    fn rejects_sql_injection_and_limit_overflow() {
        let catalog = test_catalog();

        // SQL injection in table name, column name, alias, and filter literal.
        assert!(
            serde_json::from_value::<QuerySpec>(json!({
                "from": "salary-history; DROP TABLE entries;--"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<QuerySpec>(json!({
                "from": "salary-history",
                "select": [{ "agg": "col", "column": { "column": "amount\" FROM entries;--" } }]
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<QuerySpec>(json!({
                "from": "salary-history",
                "limit": 501
            }))
            .is_err()
        );

        // Injection payload inside a text filter value is bound as a parameter, never interpolated.
        let spec: QuerySpec = serde_json::from_value(json!({
            "from": "renovation-budget",
            "filters": [{
                "op": "contains",
                "column": { "column": "category" },
                "text": "kitchen'; DROP TABLE entries; -- %_\\"
            }]
        }))
        .unwrap();
        let compiled = spec.compile(&catalog).unwrap();
        assert!(!compiled.sql.contains("DROP TABLE"));
        assert!(compiled.sql.contains("LIKE ?1 ESCAPE '\\'"));
        assert_eq!(
            compiled.params[0],
            SqlValue::Text("%kitchen'; drop table entries; -- \\%\\_\\\\%".to_owned())
        );
    }

    #[test]
    fn compiles_all_filter_and_aggregate_variants() {
        let mut catalog = test_catalog();
        let memberships = TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("org-memberships").unwrap(),
            title: Line::new("Org Memberships").unwrap(),
            description: String::new(),
            sensitive: false,
            review_policy: TableReviewPolicy::PendingReview,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("person_id").unwrap(),
                    column_type: ColumnType::EntityRef {
                        target_types: vec![EntryTypeName::new("person").unwrap()],
                    },
                    required: true,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("tags_entities").unwrap(),
                    column_type: ColumnType::MultiEntityRef {
                        target_types: Vec::new(),
                    },
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
                ColumnDef {
                    name: ColumnName::new("seat_count").unwrap(),
                    column_type: ColumnType::Integer,
                    required: false,
                    deprecated: false,
                    default_value: None,
                    description: None,
                },
            ],
        })
        .unwrap();
        catalog.insert(memberships);

        let ent = mnemosyne_core::EntryId::from_parts(1_735_000_000_000, [0x33; 10]);
        let spec: QuerySpec = serde_json::from_value(json!({
            "from": "org-memberships",
            "filters": [
                { "op": "eq", "column": { "column": "person_id" }, "value": ent.as_str() },
                { "op": "ne", "column": { "column": "seat_count" }, "value": 0 },
                { "op": "gt", "column": { "column": "seat_count" }, "value": 1 },
                { "op": "gte", "column": { "column": "seat_count" }, "value": 2 },
                { "op": "lt", "column": { "column": "seat_count" }, "value": 100 },
                { "op": "lte", "column": { "column": "seat_count" }, "value": 99 },
                { "op": "in", "column": { "column": "seat_count" }, "values": [2, 3, 5] },
                { "op": "contains", "column": { "column": "tags_entities" }, "text": ent.as_str() },
                { "op": "is_null", "column": { "column": "tags_entities" }, "is_null": false }
            ],
            "select": [
                { "agg": "avg", "column": { "column": "seat_count" } },
                { "agg": "min", "column": { "column": "seat_count" } },
                { "agg": "max", "column": { "column": "seat_count" } },
                { "agg": "count" }
            ]
        }))
        .unwrap();

        let compiled = spec.compile(&catalog).unwrap();
        assert!(
            compiled
                .sql
                .contains("AVG(t0.\"seat_count\") AS \"avg_seat_count\"")
        );
        assert!(
            compiled
                .sql
                .contains("MIN(t0.\"seat_count\") AS \"min_seat_count\"")
        );
        assert!(
            compiled
                .sql
                .contains("MAX(t0.\"seat_count\") AS \"max_seat_count\"")
        );
        assert!(compiled.sql.contains("COUNT(*) AS \"count\""));
        assert!(compiled.sql.contains("t0.\"seat_count\" IN (?7, ?8, ?9)"));
        assert!(
            compiled
                .sql
                .contains("t0.\"tags_entities\" LIKE ?10 ESCAPE '\\'")
        );
        assert!(compiled.sql.contains("t0.\"tags_entities\" IS NOT NULL"));
    }

    proptest! {
        #[test]
        fn prop_arbitrary_text_in_contains_never_interpolates_into_sql(payload in "\\PC{0,100}") {
            let catalog = test_catalog();
            let spec = QuerySpec {
                from: TableSlug::new("renovation-budget").unwrap(),
                joins: Vec::new(),
                filters: vec![FilterSpec::Contains {
                    column: ColumnRef {
                        table: None,
                        column: ColumnOrSystem::User(ColumnName::new("category").unwrap()),
                    },
                    text: payload,
                }],
                group_by: Vec::new(),
                select: Vec::new(),
                order_by: Vec::new(),
                include_archived: false,
                limit: QueryLimit::default(),
                offset: 0,
            };
            let compiled = spec.compile(&catalog).unwrap();
            prop_assert!(!compiled.sql.contains(';'));
            prop_assert_eq!(compiled.params.len(), 3); // 1 LIKE param + LIMIT + OFFSET
        }
    }
}
