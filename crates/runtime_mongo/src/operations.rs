use super::input::*;
use bson::{Bson, Document};
use mongodb_runtime::MongoConnection;
use public_mcp::tools::MongoOperation;
use serde_json::{Value, json};
use tool_runtime::{ToolError, ToolResult};

pub async fn execute(
    guard: &dyn MongoConnection,
    operation: MongoOperation,
    input: Value,
) -> Result<ToolResult, ToolError> {
    let connection_id = required_input_string(&input, "connection_id")?;
    let database = optional_string(&input, "database")?;
    let collection = optional_string(&input, "collection")?;
    let result = match operation {
        MongoOperation::ListConnections => unreachable!("handled synchronously"),
        MongoOperation::ListDatabases => json!({
            "connection_id": connection_id,
            "databases": guard.list_databases().await.map_err(tool_error)?
        }),
        MongoOperation::ListCollections => json!({
            "connection_id": connection_id,
            "database": database,
            "collections": guard.list_collections(required(&database, "database")?).await.map_err(tool_error)?
        }),
        MongoOperation::Find => {
            let documents = guard
                .find_documents(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    optional_document(&input, "filter")?,
                    find_options(&input)?,
                )
                .await
                .map_err(tool_error)?;
            json!({ "connection_id": connection_id, "database": database, "collection": collection, "documents": documents_json(documents) })
        }
        MongoOperation::Aggregate => {
            let documents = guard
                .aggregate_documents(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_pipeline(&input)?,
                )
                .await
                .map_err(tool_error)?;
            json!({ "connection_id": connection_id, "database": database, "collection": collection, "documents": documents_json(documents) })
        }
        MongoOperation::Count => json!({
            "connection_id": connection_id,
            "database": database,
            "collection": collection,
            "count": guard.count_documents(
                required(&database, "database")?,
                required(&collection, "collection")?,
                optional_document(&input, "filter")?,
            ).await.map_err(tool_error)?
        }),
        MongoOperation::ListIndexes => json!({
            "connection_id": connection_id,
            "database": database,
            "collection": collection,
            "indexes": documents_json(guard.list_indexes(
                required(&database, "database")?,
                required(&collection, "collection")?,
            ).await.map_err(tool_error)?)
        }),
        MongoOperation::CreateIndex => {
            guard
                .create_index(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_document(&input, "keys")?,
                    optional_string(&input, "name")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::DropIndex => {
            let name = required_input_string(&input, "name")?;
            guard
                .drop_index(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    &name,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::CreateCollection => {
            guard
                .create_collection(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::DropDatabase => {
            guard
                .drop_database(required(&database, "database")?)
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::GetValidation => json!({
            "connection_id": connection_id,
            "database": database,
            "collection": collection,
            "validator": guard.get_collection_validation(
                required(&database, "database")?,
                required(&collection, "collection")?,
            ).await.map_err(tool_error)?.map(document_json)
        }),
        MongoOperation::SetValidation => {
            let validator = if input.get("validator").is_some_and(Value::is_null) {
                None
            } else {
                optional_document(&input, "validator")?
            };
            guard
                .update_collection_validation(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    validator,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::Insert => {
            guard
                .insert_document(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_document(&input, "document")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::Replace => {
            guard
                .replace_document(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_bson(&input, "id")?,
                    required_document(&input, "document")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::Update => {
            guard
                .update_document_fields(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_bson(&input, "id")?,
                    required_document(&input, "set")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::Delete => {
            guard
                .delete_document(
                    required(&database, "database")?,
                    required(&collection, "collection")?,
                    required_bson(&input, "id")?,
                )
                .await
                .map_err(tool_error)?;
            mutation_result(&connection_id, &database, &collection)
        }
        MongoOperation::Explain => json!({
            "connection_id": connection_id,
            "database": database,
            "collection": collection,
            "explain": document_json(guard.explain_find(
                required(&database, "database")?,
                required(&collection, "collection")?,
                optional_document(&input, "filter")?,
                find_options(&input)?,
            ).await.map_err(tool_error)?)
        }),
    };
    Ok(ToolResult::structured(result))
}

fn documents_json(documents: Vec<Document>) -> Vec<Value> {
    documents.into_iter().map(document_json).collect()
}

fn document_json(document: Document) -> Value {
    Bson::Document(document).into_relaxed_extjson()
}

fn mutation_result(
    connection_id: &str,
    database: &Option<String>,
    collection: &Option<String>,
) -> Value {
    json!({ "ok": true, "connection_id": connection_id, "database": database, "collection": collection })
}

fn tool_error(error: mongodb_runtime::MongoError) -> ToolError {
    ToolError::Failed {
        message: error.to_string(),
    }
}
