use anyhow::Result;

use super::cells::{RenderCell, ResultCells};
use super::sync_typed_batch_from_legacy;
use crate::connection::DbConnection;
use crate::executor::{QueryResult, SqlResult};
use crate::import_export::{ExportConfig, ExportProgressEvent};
use crate::{
    ColumnInfo, DatabasePlugin, PaginatedQuery,
    query_result_normalization::normalize_query_result_binary_semantics,
};
use one_core::storage::DatabaseType;

const SQL_EXPORT_PAGE_SIZE: usize = 1000;

/// 单条 `INSERT ... VALUES` 的字节上限。行数上限管不住宽表大字段，超过这个量
/// 就先落一条语句，避免一批数据在内存里无限膨胀。
const MAX_INSERT_STATEMENT_BYTES: usize = 4 * 1024 * 1024;

/// 导出在分页边界被取消时返回的错误消息；调用方据此停止后续表而不是当作失败。
pub(super) const EXPORT_CANCELLED_MESSAGE: &str = "Execution cancelled";

pub(super) async fn export_table_data_in_pages(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ExportConfig,
    table: &str,
    is_streaming: bool,
    output: &mut String,
    send_progress: &(dyn Fn(ExportProgressEvent) + Sync),
) -> Result<u64> {
    let table_ident =
        plugin.format_export_table_reference(&config.database, config.schema.as_deref(), table);
    let rows_per_statement = effective_rows_per_statement(plugin, config.rows_per_statement);
    let mut offset = 0usize;
    let mut total_rows = 0u64;
    let mut remaining = config.limit;
    let mut wrote_header = false;
    let mut schema_columns: Option<Vec<ColumnInfo>> = None;
    // 列元数据用于给驱动不解码的类型生成文本取值表达式（见 `export_select_columns`），
    // 并让方言剔除生成列等不可写入的列。
    let column_meta = if plugin.export_uses_column_expressions() || config.columns.is_some() {
        match plugin
            .list_columns(connection, &config.database, config.schema.clone(), table)
            .await
        {
            Ok(columns) => plugin
                .export_data_columns(
                    connection,
                    &config.database,
                    config.schema.as_deref(),
                    table,
                    columns,
                )
                .await
                .ok(),
            Err(_) => None,
        }
    } else {
        None
    };
    // 每页独立 OFFSET 查询必须带稳定排序，否则并发写入或计划变化会让行重复/丢失。
    let order_clause = plugin
        .export_pagination_order_clause(
            connection,
            &config.database,
            config.schema.as_deref(),
            table,
            config.columns.as_deref(),
        )
        .await
        .unwrap_or_default();
    // 有主键时用 keyset 游标翻页，深分页不再依赖 OFFSET。
    let primary_keys: Vec<(String, String)> = column_meta
        .as_deref()
        .map(|meta| {
            meta.iter()
                .filter(|column| column.is_primary_key)
                .map(|column| (column.name.clone(), plugin.quote_identifier(&column.name)))
                .collect()
        })
        .unwrap_or_default();
    let mut keyset_literals: Option<Vec<String>> = None;
    let mut keyset_active = false;
    // 分页查询全部走这条连接：PostgreSQL 用独立连接开 READ ONLY 快照，
    // 保证多页读到同一时刻的数据。
    let snapshot = plugin
        .export_snapshot_connection(connection)
        .await
        .ok()
        .flatten();
    let page_connection: &dyn DbConnection = snapshot
        .as_deref()
        .map(|connection| connection as &dyn DbConnection)
        .unwrap_or(connection);

    // 分页循环整体包在 async 块里，保证成功、失败、取消三种出口都会结束快照事务。
    let export_result: Result<u64> = async {
        loop {
            if config
                .cancellation
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
            {
                return Err(anyhow::anyhow!(EXPORT_CANCELLED_MESSAGE));
            }
            let Some(page_limit) = next_export_page_limit(remaining, rows_per_statement) else {
                break;
            };
            let keyset_filter = if keyset_active {
                keyset_literals
                    .as_ref()
                    .map(|literals| keyset_filter_sql(&primary_keys, literals))
            } else {
                None
            };
            let page_offset = if keyset_active { 0 } else { offset };
            let paginated_query = export_page_select_sql(
                plugin,
                page_connection,
                ExportPageSelect {
                    config,
                    table,
                    page_limit,
                    offset: page_offset,
                    order_clause: &order_clause,
                    column_meta: column_meta.as_deref(),
                    keyset_filter: keyset_filter.as_deref(),
                },
            )
            .await?;
            let mut query_result = query_export_page(page_connection, &paginated_query).await?;
            if plugin.name() == DatabaseType::MySQL {
                if schema_columns.is_none() {
                    schema_columns = Some(
                        plugin
                            .list_columns(
                                page_connection,
                                &config.database,
                                config.schema.clone(),
                                table,
                            )
                            .await?,
                    );
                }
                normalize_query_result_binary_semantics(
                    &mut query_result,
                    &DatabaseType::MySQL,
                    schema_columns.as_deref().unwrap_or_default(),
                )?;
            }
            sync_typed_batch_from_legacy(&mut query_result)?;
            let rows_count = query_result.rows.len() as u64;
            let data_output = sql_dump_page(
                plugin,
                &table_ident,
                table,
                &query_result,
                &mut wrote_header,
                rows_per_statement,
            )?;

            append_or_send_export_page(
                output,
                is_streaming,
                send_progress,
                table,
                rows_count,
                data_output,
            );

            total_rows += rows_count;
            if rows_count < page_limit as u64 {
                break;
            }
            if !primary_keys.is_empty() {
                match export_keyset_literals(plugin, &query_result, &primary_keys) {
                    Ok(literals) => {
                        keyset_literals = Some(literals);
                        keyset_active = true;
                    }
                    // 拿不到主键字面量就退回 OFFSET 分页，本页已导出的行不会重复。
                    Err(_) => keyset_active = false,
                }
            }
            offset += page_limit;
            remaining = remaining.map(|limit| limit.saturating_sub(page_limit));
        }
        Ok(total_rows)
    }
    .await;
    finish_export_snapshot(snapshot.as_deref(), &export_result).await;
    export_result
}

/// 显式结束快照事务：成功 COMMIT、失败/取消 ROLLBACK，避免把未结束的只读事务
/// 留给连接池；结束失败只记警告，不掩盖原始导出错误。
async fn finish_export_snapshot(
    snapshot: Option<&(dyn DbConnection + Send + Sync)>,
    result: &Result<u64>,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    let statement = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
    if let Err(error) = snapshot.query(statement).await {
        tracing::warn!(
            ?error,
            statement,
            "failed to finish export snapshot transaction"
        );
    }
}

/// keyset 游标条件：单列用 `pk > literal`，复合主键用行构造器比较。
pub(super) fn keyset_filter_sql(primary_keys: &[(String, String)], literals: &[String]) -> String {
    if primary_keys.len() == 1 {
        return format!("{} > {}", primary_keys[0].1, literals[0]);
    }
    let columns = primary_keys
        .iter()
        .map(|(_, quoted)| quoted.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("({}) > ({})", columns, literals.join(", "))
}

/// 把一页最后一行的主键取成 SQL 字面量，作为下一页的游标。
fn export_keyset_literals<P>(
    plugin: &P,
    query_result: &QueryResult,
    primary_keys: &[(String, String)],
) -> Result<Vec<String>>
where
    P: DatabasePlugin + ?Sized,
{
    let cells = ResultCells::new(query_result, "SQL")?;
    let last_row = query_result
        .rows
        .len()
        .checked_sub(1)
        .ok_or_else(|| anyhow::anyhow!("keyset pagination requires a non-empty page"))?;
    let context = InsertRenderContext {
        plugin,
        table_ident: "",
        columns: &query_result.columns,
        quoted_columns: "",
        column_meta: &query_result.column_meta,
        cells: &cells,
        overriding_system_value: false,
    };
    let mut literals = Vec::with_capacity(primary_keys.len());
    for (name, _) in primary_keys {
        let index = query_result
            .columns
            .iter()
            .position(|column| column == name)
            .ok_or_else(|| anyhow::anyhow!("primary key column {name} is missing from the page"))?;
        literals.push(format_export_value(&context, last_row, index));
    }
    Ok(literals)
}

/// 计算下一页要取多少行。
///
/// 页大小向下取整成 `rows_per_statement` 的整数倍，这样除最后一页（不足一页，
/// 必然是表的尾部）以外的每一页都恰好由若干条完整语句组成，批量 INSERT 不会在
/// 分页边界被拆成两条语句。批量行数超过 [`SQL_EXPORT_PAGE_SIZE`] 时按批量行数
/// 取一页——一条语句本来就需要这么多行同时在手。
fn next_export_page_limit(remaining: Option<usize>, rows_per_statement: usize) -> Option<usize> {
    let rows_per_statement = rows_per_statement.max(1);
    let statements_per_page = (SQL_EXPORT_PAGE_SIZE / rows_per_statement).max(1);
    let page_size = rows_per_statement * statements_per_page;
    let page_limit = remaining
        .map(|limit| limit.min(page_size))
        .unwrap_or(page_size);
    (page_limit > 0).then_some(page_limit)
}

fn effective_rows_per_statement<P>(plugin: &P, requested: usize) -> usize
where
    P: DatabasePlugin + ?Sized,
{
    if plugin.capabilities().supports_multi_row_values {
        requested.max(1)
    } else {
        1
    }
}

/// 单页取数的参数集合，避免 `export_page_select_sql` 参数过多。
struct ExportPageSelect<'a> {
    config: &'a ExportConfig,
    table: &'a str,
    page_limit: usize,
    offset: usize,
    order_clause: &'a str,
    column_meta: Option<&'a [ColumnInfo]>,
    keyset_filter: Option<&'a str>,
}

async fn export_page_select_sql(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    page: ExportPageSelect<'_>,
) -> Result<PaginatedQuery> {
    let table_ref = plugin.format_table_reference(
        &page.config.database,
        page.config.schema.as_deref(),
        page.table,
    );
    let columns = export_select_columns(plugin, page.config, page.column_meta);
    let mut select_sql = format!("SELECT {columns} FROM {table_ref}");
    let mut where_parts: Vec<&str> = Vec::new();
    if let Some(where_c) = &page.config.where_clause {
        where_parts.push(where_c);
    }
    if let Some(keyset) = page.keyset_filter {
        where_parts.push(keyset);
    }
    if !where_parts.is_empty() {
        select_sql.push_str(" WHERE ");
        select_sql.push_str(&where_parts.join(" AND "));
    }
    plugin
        .paginated_query_for_connection(
            connection,
            &page.config.database,
            &select_sql,
            page.page_limit,
            page.offset,
            page.order_clause,
        )
        .await
}

/// 生成 `SELECT` 的列表。
///
/// 有列元数据时交给插件决定每列的取值表达式（PostgreSQL 会把复杂类型转成文本，
/// 否则驱动只会给出 `<type>` 占位符）；拿不到元数据时退回旧的 `*` / 列名列表。
fn export_select_columns(
    plugin: &dyn DatabasePlugin,
    config: &ExportConfig,
    column_meta: Option<&[ColumnInfo]>,
) -> String {
    let Some(meta) = column_meta else {
        return config
            .columns
            .as_ref()
            .map(|columns| {
                columns
                    .iter()
                    .map(|column| plugin.quote_identifier(column))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_else(|| "*".to_string());
    };
    let selected: Vec<&ColumnInfo> = match &config.columns {
        Some(columns) => columns
            .iter()
            .filter_map(|name| meta.iter().find(|column| &column.name == name))
            .collect(),
        None => meta.iter().collect(),
    };
    if selected.is_empty() {
        return "*".to_string();
    }
    selected
        .into_iter()
        .map(|column| {
            plugin.export_select_expression(&plugin.quote_identifier(&column.name), column)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) async fn query_export_page(
    connection: &dyn DbConnection,
    paginated_query: &PaginatedQuery,
) -> Result<QueryResult> {
    let mut query_result = match connection
        .query(&paginated_query.sql)
        .await
        .map_err(|e| anyhow::anyhow!("Query failed: {}", e))?
    {
        SqlResult::Query(query_result) => query_result,
        SqlResult::Exec(_) => {
            return Err(anyhow::anyhow!("Expected query result for SQL export"));
        }
        SqlResult::Error(error) => return Err(anyhow::anyhow!(error.message)),
    };
    paginated_query.strip_hidden_result_columns(&mut query_result)?;
    sync_typed_batch_from_legacy(&mut query_result)?;
    Ok(query_result)
}

fn sql_dump_page(
    plugin: &dyn DatabasePlugin,
    table_ident: &str,
    table: &str,
    query_result: &QueryResult,
    wrote_header: &mut bool,
    rows_per_statement: usize,
) -> Result<String> {
    if query_result.rows.is_empty() {
        ResultCells::new(query_result, "SQL")?;
        return Ok(String::new());
    }

    render_insert_statements_with_table_comment(
        plugin,
        table_ident,
        Some(table),
        query_result,
        wrote_header,
        rows_per_statement,
        false,
    )
}

/// 把结果集渲染成 INSERT 语句，`rows_per_statement` 行合并成一条。
#[cfg(feature = "desktop")]
pub(crate) fn render_transfer_insert_statements<P>(
    plugin: &P,
    table_ident: &str,
    query_result: &QueryResult,
    rows_per_statement: usize,
) -> Result<String>
where
    P: DatabasePlugin + ?Sized,
{
    let mut wrote_header = true;
    render_insert_statements_with_table_comment(
        plugin,
        table_ident,
        None,
        query_result,
        &mut wrote_header,
        rows_per_statement,
        plugin.name() == DatabaseType::PostgreSQL,
    )
}

/// 把结果集渲染成 INSERT 语句，`rows_per_statement` 行合并成一条。
pub(crate) fn render_insert_statements<P>(
    plugin: &P,
    table_ident: &str,
    query_result: &QueryResult,
    rows_per_statement: usize,
) -> Result<String>
where
    P: DatabasePlugin + ?Sized,
{
    let mut wrote_header = true;
    render_insert_statements_with_table_comment(
        plugin,
        table_ident,
        None,
        query_result,
        &mut wrote_header,
        rows_per_statement,
        false,
    )
}

fn render_insert_statements_with_table_comment<P>(
    plugin: &P,
    table_ident: &str,
    table_comment: Option<&str>,
    query_result: &QueryResult,
    wrote_header: &mut bool,
    rows_per_statement: usize,
    overriding_system_value: bool,
) -> Result<String>
where
    P: DatabasePlugin + ?Sized,
{
    let cells = ResultCells::new(query_result, "SQL")?;
    let quoted_columns = query_result
        .columns
        .iter()
        .map(|column| plugin.quote_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let context = InsertRenderContext {
        plugin,
        table_ident,
        columns: &query_result.columns,
        quoted_columns: &quoted_columns,
        column_meta: &query_result.column_meta,
        cells: &cells,
        overriding_system_value,
    };
    let rows_per_statement = effective_rows_per_statement(plugin, rows_per_statement);
    let row_count = cells.row_count();
    let mut output = String::new();
    let mut batch_start = 0usize;
    while batch_start < row_count {
        let mut values = String::new();
        let mut row_index = batch_start;
        while row_index < row_count && row_index - batch_start < rows_per_statement {
            let row_values = format_row_values(&context, row_index);
            let separator_bytes = if row_index == batch_start { 0 } else { 2 };
            // 行数上限之外再加字节上限：单行大字段（JSON/文本/二进制）堆到
            // 十万行会把整条 INSERT 撑到几百 MB，流式写盘时内存直接爆掉。
            if row_index > batch_start
                && values.len() + row_values.len() + separator_bytes > MAX_INSERT_STATEMENT_BYTES
            {
                break;
            }
            if row_index > batch_start {
                values.push_str(", ");
            }
            values.push_str(&row_values);
            row_index += 1;
        }
        push_insert_statement(&mut output, &context, table_comment, wrote_header, &values);
        batch_start = row_index;
    }
    Ok(output)
}

struct InsertRenderContext<'a, 'b, P: DatabasePlugin + ?Sized> {
    plugin: &'a P,
    table_ident: &'a str,
    columns: &'a [String],
    /// 已按方言引用好的列清单，避免每一行重复拼接。
    quoted_columns: &'a str,
    column_meta: &'a [crate::executor::QueryColumnMeta],
    cells: &'b ResultCells<'a>,
    overriding_system_value: bool,
}

fn push_insert_statement<P>(
    output: &mut String,
    context: &InsertRenderContext<'_, '_, P>,
    table_comment: Option<&str>,
    wrote_header: &mut bool,
    values: &str,
) where
    P: DatabasePlugin + ?Sized,
{
    if values.is_empty() {
        return;
    }
    if let Some(table) = table_comment {
        if !*wrote_header {
            output.push_str("-- Data for table ");
            output.push_str(table);
            output.push('\n');
            *wrote_header = true;
        }
    }
    output.push_str("INSERT INTO ");
    output.push_str(context.table_ident);
    output.push_str(" (");
    output.push_str(context.quoted_columns);
    output.push_str(") ");
    if context.overriding_system_value {
        output.push_str("OVERRIDING SYSTEM VALUE ");
    }
    output.push_str("VALUES ");
    output.push_str(values);
    output.push_str(";\n");
}

fn format_row_values<P>(context: &InsertRenderContext<'_, '_, P>, row_index: usize) -> String
where
    P: DatabasePlugin + ?Sized,
{
    let mut values = String::from("(");
    for column_index in 0..context.columns.len() {
        if column_index > 0 {
            values.push_str(", ");
        }
        values.push_str(&format_export_value(context, row_index, column_index));
    }
    values.push(')');
    values
}

fn format_export_value<P>(
    context: &InsertRenderContext<'_, '_, P>,
    row_index: usize,
    column_index: usize,
) -> String
where
    P: DatabasePlugin + ?Sized,
{
    match context.cells.cell(row_index, column_index) {
        Some(RenderCell::Null) => "NULL".to_string(),
        Some(RenderCell::Binary(bytes)) => context.plugin.format_binary_literal(bytes),
        Some(RenderCell::Text(value)) => {
            let formatted = crate::sql_literal::format_query_text_value(
                context.plugin,
                Some(value),
                context.column_meta.get(column_index),
            );
            // PostgreSQL 导出统一用 E'...' 兜住 standard_conforming_strings=off。
            if context.plugin.name() == DatabaseType::PostgreSQL {
                crate::sql_literal::escape_postgres_export_literal(&formatted)
            } else if context.plugin.name() == DatabaseType::MySQL {
                crate::sql_literal::escape_mysql_export_literal(&formatted)
            } else {
                formatted
            }
        }
        None => unreachable!("result cells validated row and column bounds"),
    }
}

fn append_or_send_export_page(
    output: &mut String,
    is_streaming: bool,
    send_progress: &(dyn Fn(ExportProgressEvent) + Sync),
    table: &str,
    rows: u64,
    data_output: String,
) {
    let progress_data = if is_streaming {
        data_output
    } else {
        output.push_str(&data_output);
        data_output.clone()
    };
    send_progress(ExportProgressEvent::DataExported {
        table: table.to_string(),
        rows,
        data: progress_data,
    });
}

#[cfg(test)]
#[path = "sql_export_tests.rs"]
mod tests;
