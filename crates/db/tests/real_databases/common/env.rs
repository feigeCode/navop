use one_core::storage::{DatabaseType, DbConnectionConfig};

pub fn mysql_config() -> Option<DbConnectionConfig> {
    let password = std::env::var("ONETCLI_TEST_MYSQL_PASSWORD").ok()?;
    Some(base_config(
        "navop-real-mysql",
        DatabaseType::MySQL,
        env_or("ONETCLI_TEST_MYSQL_HOST", "127.0.0.1"),
        env_port("ONETCLI_TEST_MYSQL_PORT", 3306),
        env_or("ONETCLI_TEST_MYSQL_USER", "root"),
        password,
    ))
}

pub fn postgres_config() -> Option<DbConnectionConfig> {
    let password = std::env::var("ONETCLI_TEST_POSTGRES_PASSWORD").ok()?;
    Some(base_config(
        "navop-real-postgres",
        DatabaseType::PostgreSQL,
        env_or("ONETCLI_TEST_POSTGRES_HOST", "127.0.0.1"),
        env_port("ONETCLI_TEST_POSTGRES_PORT", 5432),
        env_or("ONETCLI_TEST_POSTGRES_USER", "postgres"),
        password,
    ))
}

pub fn mssql_config() -> Option<DbConnectionConfig> {
    let password = std::env::var("ONETCLI_TEST_MSSQL_PASSWORD").ok()?;
    let mut config = base_config(
        "navop-real-mssql",
        DatabaseType::MSSQL,
        env_or("ONETCLI_TEST_MSSQL_HOST", "127.0.0.1"),
        env_port("ONETCLI_TEST_MSSQL_PORT", 1433),
        env_or("ONETCLI_TEST_MSSQL_USER", "sa"),
        password,
    );
    // MSSQL 连接必须带默认库名，缺省落到 master（测试只建同名临时表并清理）。
    config.database = Some(env_or("ONETCLI_TEST_MSSQL_DATABASE", "master"));
    Some(config)
}

pub fn oracle_config() -> Option<DbConnectionConfig> {
    let password = std::env::var("ONETCLI_TEST_ORACLE_PASSWORD").ok()?;
    let mut config = base_config(
        "navop-real-oracle",
        DatabaseType::Oracle,
        env_or("ONETCLI_TEST_ORACLE_HOST", "127.0.0.1"),
        env_port("ONETCLI_TEST_ORACLE_PORT", 1521),
        env_or("ONETCLI_TEST_ORACLE_USER", "system"),
        password,
    );
    match std::env::var("ONETCLI_TEST_ORACLE_SID")
        .ok()
        .filter(|sid| !sid.is_empty())
    {
        Some(sid) => config.sid = Some(sid),
        None => {
            config.service_name = Some(env_or("ONETCLI_TEST_ORACLE_SERVICE_NAME", "FREEPDB1"));
        }
    }
    Some(config)
}

pub fn optional_database(config: &DbConnectionConfig, fallback: &str) -> DbConnectionConfig {
    let mut config = config.clone();
    if config.database.as_deref().unwrap_or("").is_empty() {
        config.database = Some(fallback.to_string());
    }
    config
}

pub fn skip_database(label: &str, env_var: &str) {
    eprintln!("skipping real {label} tests: set {env_var} to run them");
}

fn base_config(
    id: &str,
    database_type: DatabaseType,
    host: String,
    port: u16,
    username: String,
    password: String,
) -> DbConnectionConfig {
    DbConnectionConfig {
        id: id.to_string(),
        database_type,
        name: id.to_string(),
        host,
        port,
        username,
        password,
        credential_reference: None,
        database: None,
        service_name: None,
        sid: None,
        workspace_id: None,
        proxy: None,
        extra_params: std::collections::HashMap::new(),
    }
}

fn env_or(key: &str, fallback: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| fallback.to_string())
}

fn env_port(key: &str, fallback: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(fallback)
}
