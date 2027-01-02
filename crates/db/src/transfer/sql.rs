use tokio_util::sync::CancellationToken;

use crate::{DatabasePlugin, DbConnection, ExecOptions, SqlResult};

pub(super) struct SqlContext<'a> {
    pub plugin: &'a dyn DatabasePlugin,
    pub connection: &'a dyn DbConnection,
    pub cancellation: Option<CancellationToken>,
}

pub(super) async fn execute_sql(context: &SqlContext<'_>, sql: &str) -> Result<(), String> {
    let options = ExecOptions {
        stop_on_error: true,
        transactional: false,
        max_rows: None,
        streaming: true,
        reconnect_on_lost_connection: false,
        cancellation: context.cancellation.clone(),
    };
    let results = execute_with_cancellation(context, sql, options).await?;
    if results.is_empty() {
        return Err("database returned no result".into());
    }
    if let Some(error) = results.iter().find_map(|result| match result {
        SqlResult::Error(error) => Some(error.message.clone()),
        _ => None,
    }) {
        return Err(error);
    }
    Ok(())
}

async fn execute_with_cancellation(
    context: &SqlContext<'_>,
    sql: &str,
    options: ExecOptions,
) -> Result<Vec<SqlResult>, String> {
    let execution = context.connection.execute(context.plugin, sql, options);
    tokio::pin!(execution);
    let Some(cancellation) = &context.cancellation else {
        return execution.await.map_err(|error| error.to_string());
    };
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            let _ = context.connection.cancel_current_operation().await;
            execution.await.map_err(|error| error.to_string())
        }
        result = &mut execution => result.map_err(|error| error.to_string()),
    }
}
