//! MongoDB 全局状态管理

use crate::connection::MongoConnection;
use crate::types::{MongoConnectionConfig, MongoError};
use dashmap::DashMap;
use gpui::Global;
use mongodb_runtime::MongoConnectionFactory;
use one_core::storage::MongoDBParams;
pub use runtime_mongo::MongoManager;
use rust_i18n::t;
use std::sync::Arc;
use tokio::sync::RwLock;

/// MongoDB 连接存储
type ConnectionMap = DashMap<String, Arc<RwLock<Box<dyn MongoConnection>>>>;

/// MongoDB 全局状态
#[derive(Clone)]
pub struct GlobalMongoState {
    connections: Arc<ConnectionMap>,
    factory: Arc<RwLock<MongoConnectionFactory>>,
}

impl Default for GlobalMongoState {
    fn default() -> Self {
        Self::new()
    }
}

impl Global for GlobalMongoState {}

impl GlobalMongoState {
    pub fn new() -> Self {
        #[cfg(feature = "builtin-mongodb")]
        let factory = MongoConnectionFactory::Builtin;
        #[cfg(not(feature = "builtin-mongodb"))]
        let factory = MongoConnectionFactory::Unavailable;
        Self {
            connections: Arc::new(DashMap::new()),
            factory: Arc::new(RwLock::new(factory)),
        }
    }

    pub fn new_with_factory(factory: MongoConnectionFactory) -> Self {
        Self {
            connections: Arc::new(DashMap::new()),
            factory: Arc::new(RwLock::new(factory)),
        }
    }

    pub async fn test_parameters(
        &self,
        name: String,
        params: &MongoDBParams,
    ) -> Result<(), MongoError> {
        let config = MongoManager::config_from_parameters("test".to_string(), name, params)?;
        let factory = self.factory.read().await.clone();
        let mut connection = factory.create(config).await?;
        let ping_result = connection.ping().await;
        let disconnect_result = connection.disconnect().await;
        ping_result?;
        disconnect_result
    }

    pub async fn create_connection(
        &self,
        config: MongoConnectionConfig,
    ) -> Result<String, MongoError> {
        let connection_id = config.id.clone();
        if connection_id.is_empty() {
            return Err(MongoError::Internal(
                t!("MongoManager.connection_id_required").to_string(),
            ));
        }

        let factory = self.factory.read().await.clone();
        let connection = factory.create(config).await?;

        let connection_arc: Arc<RwLock<Box<dyn MongoConnection>>> =
            Arc::new(RwLock::new(connection));
        self.connections
            .insert(connection_id.clone(), connection_arc);

        Ok(connection_id)
    }

    pub fn get_connection(
        &self,
        connection_id: &str,
    ) -> Option<Arc<RwLock<Box<dyn MongoConnection>>>> {
        self.connections
            .get(connection_id)
            .map(|entry| entry.clone())
    }

    pub async fn remove_connection(&self, connection_id: &str) -> Result<(), MongoError> {
        if let Some((_, connection)) = self.connections.remove(connection_id) {
            let mut guard = connection.write().await;
            guard.disconnect().await?;
        }
        Ok(())
    }

    pub fn has_connection(&self, connection_id: &str) -> bool {
        self.connections.contains_key(connection_id)
    }

    pub fn connection_ids(&self) -> Vec<String> {
        self.connections
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    pub async fn close_all(&self) {
        let ids: Vec<String> = self.connection_ids();
        for id in ids {
            let _ = self.remove_connection(&id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GlobalMongoState, MongoManager};
    use connection_tunnel::SshTunnelConfig;
    use mongodb_runtime::MongoConnectionFactory;
    use one_core::storage::{MongoDBParams, StoredConnection};

    #[test]
    fn build_connection_string_encodes_userinfo_and_query_values() {
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: String::new(),
            host: "localhost".to_string(),
            port: Some(27017),
            database: Some("app/db".to_string()),
            username: Some("user:name".to_string()),
            password: Some(" p@ss/word?#[]% 文 ".to_string()),
            credential_reference: None,
            auth_source: Some("admin db".to_string()),
            replica_set: Some("rs 0".to_string()),
            read_preference: Some("secondary preferred".to_string()),
            use_srv_record: false,
            direct_connection: true,
            use_tls: true,
            connect_timeout_seconds: Some(3),
            application_name: Some("onet cli".to_string()),
            ssh_tunnel: None,
        };

        let uri = MongoManager::build_connection_string(&params).expect("构造连接串失败");
        assert_eq!(
            uri,
            "mongodb://user%3Aname:%20p%40ss%2Fword%3F%23%5B%5D%25%20%E6%96%87%20@localhost:27017/app%2Fdb?authSource=admin+db&replicaSet=rs+0&readPreference=secondary+preferred&directConnection=true&tls=true&connectTimeoutMS=3000&appName=onet+cli"
        );
    }

    #[test]
    fn build_connection_string_brackets_ipv6_host() {
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: String::new(),
            host: "::1".to_string(),
            port: Some(27018),
            database: None,
            username: None,
            password: None,
            credential_reference: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        };

        assert_eq!(
            "mongodb://[::1]:27018",
            MongoManager::build_connection_string(&params).unwrap()
        );
    }

    #[test]
    fn build_connection_string_ignores_raw_connection_string_and_uses_fields() {
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: "mongodb://raw-host:27017/?authSource=admin".to_string(),
            host: "localhost".to_string(),
            port: Some(27017),
            database: Some("app".to_string()),
            username: Some("user".to_string()),
            password: Some("pass".to_string()),
            credential_reference: None,
            auth_source: Some("admin".to_string()),
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        };
        let uri = MongoManager::build_connection_string(&params).expect("应按字段拼接连接串");
        assert_eq!(
            uri,
            "mongodb://user:pass@localhost:27017/app?authSource=admin"
        );
    }

    #[test]
    fn build_connection_string_uses_raw_uri_when_host_is_empty() {
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: "  mongodb://user:pass@localhost:27017/app?authSource=admin  "
                .to_string(),
            host: String::new(),
            port: None,
            database: None,
            username: None,
            password: None,
            credential_reference: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        };

        let uri = MongoManager::build_connection_string(&params)
            .expect("raw MongoDB URI should be accepted without a separate host");

        assert_eq!(
            "mongodb://user:pass@localhost:27017/app?authSource=admin",
            uri
        );
    }

    #[test]
    fn build_connection_string_rejects_missing_host_and_raw_uri() {
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: "  ".to_string(),
            host: "  ".to_string(),
            port: None,
            database: None,
            username: None,
            password: None,
            credential_reference: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        };

        assert!(MongoManager::build_connection_string(&params).is_err());
    }

    #[test]
    fn config_from_stored_carries_ssh_tunnel_settings() {
        let stored = StoredConnection::new_mongodb(
            "prod mongo".to_string(),
            MongoDBParams {
                driver_variant: Default::default(),
                connection_string: String::new(),
                host: "mongo.internal".to_string(),
                port: Some(27018),
                database: Some("app".to_string()),
                username: None,
                password: None,
                credential_reference: None,
                auth_source: None,
                replica_set: None,
                read_preference: None,
                use_srv_record: false,
                direct_connection: false,
                use_tls: false,
                connect_timeout_seconds: None,
                application_name: None,
                ssh_tunnel: Some(SshTunnelConfig {
                    enabled: true,
                    connection_id: Some(42),
                    target_host: Some("mongo.internal".to_string()),
                    target_port: Some(27018),
                    ..Default::default()
                }),
            },
            Some(7),
        );

        let config = MongoManager::config_from_stored(&stored).expect("stored mongo should parse");

        assert_eq!("mongo.internal", config.direct_host);
        assert_eq!(27018, config.direct_port);
        assert_eq!(
            Some(42),
            config
                .ssh_tunnel
                .as_ref()
                .and_then(|tunnel| tunnel.connection_id)
        );
    }

    #[tokio::test]
    async fn test_parameters_uses_the_configured_factory() {
        let state = GlobalMongoState::new_with_factory(MongoConnectionFactory::Unavailable);
        let params = MongoDBParams {
            driver_variant: Default::default(),
            connection_string: String::new(),
            host: "127.0.0.1".to_string(),
            port: Some(27017),
            database: None,
            username: None,
            password: None,
            credential_reference: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        };

        let error = state
            .test_parameters("test".to_string(), &params)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("native driver is not installed"));
    }
}
