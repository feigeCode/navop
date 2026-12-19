use mongodb_runtime::{MongoConnectionConfig, MongoError};
use one_core::storage::MongoDBParams;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rust_i18n::t;
use url::form_urlencoded;

const MONGO_URI_COMPONENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// MongoDB 连接管理器辅助函数
pub struct MongoManager;

impl MongoManager {
    pub fn build_connection_string(params: &MongoDBParams) -> Result<String, MongoError> {
        let host_value = params.host.trim().to_string();
        if host_value.is_empty() {
            let connection_string = params.connection_string.trim();
            if !connection_string.is_empty() {
                return Ok(connection_string.to_string());
            }
            return Err(MongoError::Internal(
                t!("MongoManager.host_required").to_string(),
            ));
        }

        let scheme = if params.use_srv_record {
            "mongodb+srv"
        } else {
            "mongodb"
        };

        let mut connection_string = String::new();
        connection_string.push_str(scheme);
        connection_string.push_str("://");

        let username_value = params
            .username
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        let password_value = params.password.as_ref().map(String::as_str).unwrap_or("");

        if !username_value.is_empty() {
            connection_string.push_str(
                &utf8_percent_encode(username_value, MONGO_URI_COMPONENT_ENCODE_SET).to_string(),
            );
            if !password_value.is_empty() {
                connection_string.push(':');
                connection_string.push_str(
                    &utf8_percent_encode(password_value, MONGO_URI_COMPONENT_ENCODE_SET)
                        .to_string(),
                );
            }
            connection_string.push('@');
        }

        if params.use_srv_record || host_value.contains(',') {
            connection_string.push_str(&host_value);
        } else if host_value.parse::<std::net::Ipv6Addr>().is_ok() {
            let port_value = params.port.unwrap_or(27017);
            connection_string.push_str(&format!("[{host_value}]:{port_value}"));
        } else if host_value.contains(':') {
            connection_string.push_str(&host_value);
        } else {
            let port_value = params.port.unwrap_or(27017);
            connection_string.push_str(&format!("{}:{}", host_value, port_value));
        }

        let database_value = params
            .database
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        if !database_value.is_empty() {
            connection_string.push('/');
            connection_string.push_str(
                &utf8_percent_encode(database_value, MONGO_URI_COMPONENT_ENCODE_SET).to_string(),
            );
        }

        let mut query_pairs: Vec<(String, String)> = Vec::new();

        let auth_source_value = params
            .auth_source
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        if !auth_source_value.is_empty() {
            query_pairs.push(("authSource".to_string(), auth_source_value.to_string()));
        }

        let replica_set_value = params
            .replica_set
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        if !replica_set_value.is_empty() {
            query_pairs.push(("replicaSet".to_string(), replica_set_value.to_string()));
        }

        let read_preference_value = params
            .read_preference
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        if !read_preference_value.is_empty() {
            query_pairs.push((
                "readPreference".to_string(),
                read_preference_value.to_string(),
            ));
        }

        if params.direct_connection {
            query_pairs.push(("directConnection".to_string(), "true".to_string()));
        }

        if params.use_tls {
            query_pairs.push(("tls".to_string(), "true".to_string()));
        }

        if let Some(connect_timeout_seconds) = params.connect_timeout_seconds {
            let timeout_millis = connect_timeout_seconds.saturating_mul(1000);
            query_pairs.push(("connectTimeoutMS".to_string(), timeout_millis.to_string()));
        }

        let application_name_value = params
            .application_name
            .as_ref()
            .map(|value| value.trim())
            .unwrap_or("");
        if !application_name_value.is_empty() {
            query_pairs.push(("appName".to_string(), application_name_value.to_string()));
        }

        if !query_pairs.is_empty() {
            if database_value.is_empty() {
                connection_string.push('/');
            }
            connection_string.push('?');
            let mut query_serializer = form_urlencoded::Serializer::new(String::new());
            for (key, value) in query_pairs {
                query_serializer.append_pair(&key, &value);
            }
            let query_string = query_serializer.finish();
            connection_string.push_str(&query_string);
        }

        Ok(connection_string)
    }

    pub fn config_from_parameters(
        id: String,
        name: String,
        params: &MongoDBParams,
    ) -> Result<MongoConnectionConfig, MongoError> {
        let connection_string = Self::build_connection_string(params)?;
        Ok(MongoConnectionConfig {
            id,
            name,
            driver_id: params.driver_variant.driver_id().to_string(),
            connection_string,
            direct_host: params.host.clone(),
            direct_port: params.port.unwrap_or(27017),
            ssh_tunnel: params.ssh_tunnel.clone(),
        })
    }

    pub fn config_from_stored(
        stored: &one_core::storage::StoredConnection,
    ) -> Result<MongoConnectionConfig, MongoError> {
        let parameters = stored
            .to_mongodb_params()
            .map_err(|e| MongoError::Serialization(e.to_string()))?;
        Self::config_from_parameters(
            stored.id.map(|id| id.to_string()).unwrap_or_default(),
            stored.name.clone(),
            &parameters,
        )
    }
}
