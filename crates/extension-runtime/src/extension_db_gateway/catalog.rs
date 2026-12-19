use super::*;

impl ExtensionDbGateway {
    pub fn validate_query(&self, session: &DbSessionResource, sql: &str) -> Result<(), DbError> {
        self.ensure_session_resource(session)?;
        self.ensure_db_permission(SqlAccess::Read, session.connection_id())?;
        let driver = self.driver(session.connection_id())?;
        if !driver.supports_bound_query() {
            return Err(DbError {
                code: "NOT_SUPPORTED".into(),
                message: "driver has no prepared cursor".into(),
            });
        }
        if driver.split_sql_statements(sql).len() != 1 || !driver.is_read_only_query_script(sql) {
            return Err(DbError::invalid_resource(
                "expected a single read-only query",
            ));
        }
        Ok(())
    }

    pub async fn query_batches(
        &self,
        session: &DbSessionResource,
        query: db::BoundQuery,
        tx: tokio::sync::mpsc::Sender<db::SqlResult>,
    ) -> Result<(), DbError> {
        self.validate_query(session, &query.sql)?;
        let mut guard = self
            .db_state
            .connection_manager
            .get_session_connection(session.session_id())
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))?;
        let conn = guard
            .connection()
            .ok_or_else(|| DbError::invalid_resource("session is closed"))?;
        conn.query_batches(query, tx)
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))
    }

    pub fn query_batch(result: db::SqlResult) -> Result<RowBatch, DbError> {
        match result {
            db::SqlResult::Error(error) => Err(DbError::query_failed(error.message)),
            db::SqlResult::Query(_) => sql_results_to_row_batch(vec![result]),
            _ => Err(DbError::query_failed("expected query rows")),
        }
    }

    pub async fn open_leased_session(
        &self,
        request: OpenSessionRequest,
    ) -> Result<DbSessionResource, DbError> {
        self.ensure_db_permission(SqlAccess::Read, &request.connection_id)?;
        let id = self
            .db_state
            .create_leased_session(request.connection_id.clone(), request.database)
            .await
            .map_err(|err| DbError::query_failed(err.to_string()))?;
        Ok(DbSessionResource::new(
            self.extension_id.clone(),
            request.connection_id,
            id,
        ))
    }

    pub fn driver(
        &self,
        connection_id: &str,
    ) -> Result<std::sync::Arc<dyn db::DatabasePlugin>, DbError> {
        if !self.permissions.allows_db(SqlAccess::Read, connection_id) {
            self.ensure_metadata(connection_id)?;
        }
        let config = self
            .db_state
            .get_config(connection_id)
            .ok_or_else(|| DbError::connection_not_found(connection_id))?;
        self.db_state
            .get_plugin(&config.database_type)
            .map_err(|e| DbError::query_failed(e.to_string()))
    }

    pub async fn table_ddl(
        &self,
        request: db::DirectTableMetadataRequest,
    ) -> Result<String, DbError> {
        self.ensure_metadata(&request.connection_id)?;
        self.db_state
            .export_table_ddl_direct(
                &request.connection_id,
                &request.database,
                request.schema,
                &request.table,
            )
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))
    }

    pub fn metadata_database(&self, id: &str, database: Option<String>) -> Result<String, DbError> {
        self.ensure_metadata(id)?;
        self.resolve_database(id, database)
    }

    pub async fn list_triggers(
        &self,
        id: &str,
        database: Option<String>,
        schema: Option<String>,
    ) -> Result<Vec<db::TriggerInfo>, DbError> {
        let database = self.metadata_database(id, database)?;
        self.db_state
            .list_triggers_in_schema_direct(id, &database, schema)
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))
    }

    pub async fn list_procedures(
        &self,
        id: &str,
        database: Option<String>,
        schema: Option<String>,
    ) -> Result<Vec<db::FunctionInfo>, DbError> {
        let database = self.metadata_database(id, database)?;
        self.db_state
            .list_procedures_in_schema_direct(id, &database, schema)
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))
    }

    pub async fn table_page(
        &self,
        session: &DbSessionResource,
        request: db::TableDataRequest,
    ) -> Result<(RowBatch, usize), DbError> {
        self.ensure_session_resource(session)?;
        self.ensure_db_permission(SqlAccess::Read, session.connection_id())?;
        if request.where_clause.is_some() || request.order_by_clause.is_some() {
            return Err(DbError::invalid_resource(
                "table_page accepts no SQL fragments",
            ));
        }
        let result = self
            .db_state
            .query_table_data_session(session.session_id(), request)
            .await
            .map_err(|e| DbError::query_failed(e.to_string()))?;
        let mut batch = sql_results_to_row_batch(vec![db::SqlResult::Query(result.query_result)])?;
        let driver = self.driver(session.connection_id())?;
        if driver.supports_rowid()
            && batch
                .columns
                .first()
                .is_some_and(|c| c.name == driver.rowid_column_alias())
        {
            batch.columns.remove(0);
            for row in &mut batch.rows {
                if !row.is_empty() {
                    row.remove(0);
                }
            }
        }
        Ok((batch, result.total_count))
    }
}
