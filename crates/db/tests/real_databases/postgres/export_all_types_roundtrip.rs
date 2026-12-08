use db::connection::DbConnection;
use db::executor::SqlResult;
use db::import_export::{DataFormat, ExportConfig, ImportConfig};
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;

use crate::real_databases::common::env::{optional_database, postgres_config, skip_database};
use crate::real_databases::postgres::core_flow::{
    drop_schema, execute, reset_schema, unique_schema,
};

/// 真机回归：一份覆盖全部类型与高级对象的 schema，导出 SQL 后在空 schema 里回放。
///
/// 覆盖：内置数据类型（含 `E'...'` 才安全的反斜杠/引号/换行文本）、`GENERATED ALWAYS`
/// identity、生成列、serial 序列、共享序列、循环外键、分区父表/子表。
#[tokio::test]
async fn postgres_real_sql_dump_round_trips_all_types_and_advanced_objects() {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return;
    };
    let config = optional_database(
        &config,
        &std::env::var("ONETCLI_TEST_POSTGRES_DATABASE").unwrap_or_else(|_| "postgres".to_string()),
    );
    let schema = unique_schema("dump_all");
    let plugin = PostgresPlugin::new();
    let mut connection = plugin
        .create_connection(config)
        .await
        .expect("PostgreSQL should connect");
    reset_schema(&plugin, connection.as_ref(), &schema).await;
    execute(&plugin, connection.as_ref(), &fixture(&schema)).await;

    let database = connection
        .current_database()
        .await
        .expect("current database")
        .unwrap_or_default();
    let tables = plugin
        .list_tables(connection.as_ref(), &database, Some(schema.clone()))
        .await
        .expect("list tables")
        .into_iter()
        .map(|table| table.name)
        .collect::<Vec<_>>();

    let exported = plugin
        .export_data(
            connection.as_ref(),
            &ExportConfig {
                format: DataFormat::Sql,
                database: database.clone(),
                schema: Some(schema.clone()),
                tables,
                include_schema: true,
                include_data: true,
                ..Default::default()
            },
        )
        .await
        .expect("PostgreSQL export should succeed");
    assert!(exported.success, "export errors: {:?}", exported.errors);
    assert!(
        exported.errors.is_empty(),
        "export errors: {:?}",
        exported.errors
    );
    assert!(
        exported.output.contains("PARTITION OF"),
        "partition children should be restored as PARTITION OF:\n{}",
        exported.output
    );
    // PostgreSQL 会把生成列表达式规范化成 (((qty)::numeric * price))，只校验语义.
    assert!(
        exported
            .output
            .contains("\"total\" numeric(12,2) GENERATED ALWAYS AS")
            && exported.output.contains("qty")
            && exported.output.contains("STORED"),
        "generated column should keep its expression:\n{}",
        exported.output
    );
    assert!(
        exported.output.contains("GENERATED ALWAYS AS IDENTITY"),
        "identity ALWAYS should not be downgraded:\n{}",
        exported.output
    );
    assert!(
        exported.output.contains("FOREIGN KEY"),
        "deferred foreign keys should be present:\n{}",
        exported.output
    );
    assert!(
        !exported
            .output
            .contains("OWNED BY \"{schema}\".\"shared_seq\""),
        "shared sequences must not be owned by a single column:\n{}",
        exported.output
    );

    // 回放：清空 schema 后只靠 dump 恢复。
    drop_schema(&plugin, connection.as_ref(), &schema).await;
    execute(
        &plugin,
        connection.as_ref(),
        &format!("CREATE SCHEMA \"{schema}\";"),
    )
    .await;

    if std::env::var("NAVOP_TEST_DUMP_OUT").is_ok() {
        let path = std::env::temp_dir().join("navop_dump_debug.sql");
        std::fs::write(&path, &exported.output).expect("write debug dump");
        eprintln!("dump written to {}", path.display());
    }
    let imported = plugin
        .import_data(
            connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Sql,
                database,
                schema: Some(schema.clone()),
                use_transaction: true,
                ..Default::default()
            },
            &exported.output,
        )
        .await
        .expect("PostgreSQL import should succeed");
    assert!(imported.success, "import errors: {:?}", imported.errors);
    assert!(
        imported.errors.is_empty(),
        "import errors: {:?}",
        imported.errors
    );

    verify_round_trip(connection.as_ref(), &schema).await;

    drop_schema(&plugin, connection.as_ref(), &schema).await;
    connection.disconnect().await.expect("disconnect");
}

fn fixture(schema: &str) -> String {
    format!(
        r#"
CREATE SEQUENCE "{schema}".shared_seq AS bigint START WITH 100 INCREMENT BY 5;
-- 递减 + 循环 + 尚未 nextval 的序列：只能靠导出时的 last_value/is_called 恢复。
CREATE SEQUENCE "{schema}".countdown AS integer START WITH 42 INCREMENT BY -1
    MINVALUE 1 MAXVALUE 100 CYCLE;
CREATE TABLE "{schema}".counters (
    id integer PRIMARY KEY DEFAULT nextval('{schema}.countdown'),
    note text
);
INSERT INTO "{schema}".counters (id, note) VALUES (7, 'explicit');
CREATE TABLE "{schema}".users (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    email text NOT NULL,
    profile jsonb
);
CREATE TABLE "{schema}".orders (
    id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES "{schema}".users(id),
    qty integer NOT NULL,
    price numeric(10, 2) NOT NULL,
    total numeric(12, 2) GENERATED ALWAYS AS (qty * price) STORED,
    note text
);
CREATE TABLE "{schema}".shared_a (id bigint PRIMARY KEY DEFAULT nextval('{schema}.shared_seq'));
CREATE TABLE "{schema}".shared_b (id bigint PRIMARY KEY DEFAULT nextval('{schema}.shared_seq'));
CREATE TABLE "{schema}".cycle_a (id integer PRIMARY KEY, b_id integer);
CREATE TABLE "{schema}".cycle_b (id integer PRIMARY KEY, a_id integer);
ALTER TABLE "{schema}".cycle_a ADD CONSTRAINT cycle_a_b_fk
    FOREIGN KEY (b_id) REFERENCES "{schema}".cycle_b(id);
ALTER TABLE "{schema}".cycle_b ADD CONSTRAINT cycle_b_a_fk
    FOREIGN KEY (a_id) REFERENCES "{schema}".cycle_a(id);

CREATE TABLE "{schema}".events (
    id bigint GENERATED BY DEFAULT AS IDENTITY,
    created_at date NOT NULL,
    payload text
) PARTITION BY RANGE (created_at);
CREATE TABLE "{schema}".events_2025 PARTITION OF "{schema}".events
    FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
CREATE TABLE "{schema}".events_2026 PARTITION OF "{schema}".events
    FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');

CREATE TABLE "{schema}".all_types (
    id serial PRIMARY KEY,
    smallint_value smallint NOT NULL,
    integer_value integer NOT NULL,
    bigint_value bigint NOT NULL,
    numeric_value numeric(12, 4) NOT NULL,
    real_value real NOT NULL,
    double_value double precision NOT NULL,
    boolean_value boolean NOT NULL,
    char_value char(3) NOT NULL,
    varchar_value varchar(64) NOT NULL,
    text_value text NOT NULL,
    bytea_value bytea NOT NULL,
    date_value date,
    time_value time,
    timestamp_value timestamp,
    timestamptz_value timestamptz,
    interval_value interval,
    uuid_value uuid NOT NULL,
    json_value json NOT NULL,
    jsonb_value jsonb NOT NULL,
    xml_value xml NOT NULL,
    inet_value inet NOT NULL,
    cidr_value cidr NOT NULL,
    text_array_value text[] NOT NULL,
    integer_array_value integer[] NOT NULL
);

INSERT INTO "{schema}".users (email, profile) VALUES
    ('alice@example.com', '{{"name":"Alice"}}'),
    ('bob@example.com', '{{"name":"Bob"}}');
INSERT INTO "{schema}".orders (user_id, qty, price, note) VALUES
    (1, 2, 3.50, 'quote '' and backslash \ and newline
line 2'),
    (2, 1, 10.00, NULL);
INSERT INTO "{schema}".shared_a (id) VALUES (100);
INSERT INTO "{schema}".shared_b (id) VALUES (105);
INSERT INTO "{schema}".cycle_a (id, b_id) VALUES (1, NULL);
INSERT INTO "{schema}".cycle_b VALUES (10, 1);
UPDATE "{schema}".cycle_a SET b_id = 10 WHERE id = 1;
INSERT INTO "{schema}".events (created_at, payload) VALUES
    ('2025-03-01', 'old'),
    ('2026-02-01', 'new'),
    ('2026-03-01', NULL);
SELECT setval('{schema}.shared_seq', 205, true);

INSERT INTO "{schema}".all_types (
    smallint_value, integer_value, bigint_value, numeric_value, real_value, double_value,
    boolean_value, char_value, varchar_value, text_value, bytea_value, date_value, time_value,
    timestamp_value, timestamptz_value, interval_value, uuid_value, json_value, jsonb_value,
    xml_value, inet_value, cidr_value, text_array_value, integer_array_value
) VALUES (
    -32768, -2147483648, -9223372036854775808, 12345.6789, 1.25, -3.14159,
    true, '中', '中文 🚀 O''Reilly', 'line 1
line 2 \ backslash and ''quote''',
    '\x000102ff', '2026-08-22', '12:34:56.789',
    '2026-08-22 12:34:56.789', '2026-08-22 12:34:56.789+00', '1 year 2 months 3 days',
    '0f8f0a5a-71b6-4b93-ba99-5f9a94a36c99', '{{"name":"中文","count":2}}',
    '{{"items":[1,"two",null]}}', '<root><value>中文</value></root>', '192.168.1.1',
    '10.0.0.0/8', ARRAY['中文', 'b'], ARRAY[1, 2, 3]
);
INSERT INTO "{schema}".all_types (
    smallint_value, integer_value, bigint_value, numeric_value, real_value, double_value,
    boolean_value, char_value, varchar_value, text_value, bytea_value, interval_value,
    uuid_value, json_value, jsonb_value, xml_value, inet_value, cidr_value,
    text_array_value, integer_array_value
) VALUES (
    32767, 2147483647, 9223372036854775807, -1.5, 0, 0,
    false, 'A', 'empty', '', '', '0',
    '0f8f0a5a-71b6-4b93-ba99-5f9a94a36c00', '[]', '{{}}', '<root/>', '127.0.0.1',
    '192.168.0.0/16', ARRAY['x'], ARRAY[]::integer[]
);
"#
    )
}

async fn scalar_rows(connection: &(dyn DbConnection + Send + Sync), sql: &str) -> Vec<String> {
    let result = connection.query(sql).await.expect("verification query");
    let SqlResult::Query(result) = result else {
        panic!("verification should be a query: {sql} -> {result:?}");
    };
    result
        .rows
        .iter()
        .map(|row| row.first().cloned().flatten().unwrap_or_default())
        .collect()
}

async fn verify_round_trip(connection: &(dyn DbConnection + Send + Sync), schema: &str) {
    let count = scalar_rows(
        connection,
        &format!("SELECT count(*)::text FROM \"{schema}\".all_types"),
    )
    .await;
    assert_eq!(count[0], "2");

    let texts = scalar_rows(
        connection,
        &format!("SELECT text_value FROM \"{schema}\".all_types ORDER BY id"),
    )
    .await;
    assert_eq!(
        texts[0], "line 1\nline 2 \\ backslash and 'quote'",
        "反斜杠与引号必须原样恢复"
    );
    assert_eq!(texts[1], "");

    let bytea = scalar_rows(
        connection,
        &format!("SELECT encode(bytea_value, 'hex') FROM \"{schema}\".all_types ORDER BY id"),
    )
    .await;
    assert_eq!(bytea[0], "000102ff");

    let arrays = scalar_rows(
        connection,
        &format!("SELECT text_array_value::text FROM \"{schema}\".all_types ORDER BY id"),
    )
    .await;
    assert_eq!(arrays[0], "{中文,b}");
    let integers = scalar_rows(
        connection,
        &format!("SELECT integer_array_value::text FROM \"{schema}\".all_types ORDER BY id"),
    )
    .await;
    assert_eq!(integers[0], "{1,2,3}");

    let generated = scalar_rows(
        connection,
        &format!(
            "SELECT a.attgenerated FROM pg_attribute a              WHERE a.attrelid = '\"{schema}\".orders'::regclass AND a.attname = 'total'"
        ),
    )
    .await;
    assert_eq!(generated[0], "s");
    let totals = scalar_rows(
        connection,
        &format!("SELECT total::text FROM \"{schema}\".orders ORDER BY id"),
    )
    .await;
    assert_eq!(totals, vec!["7.00".to_string(), "10.00".to_string()]);

    let identities = scalar_rows(
        connection,
        &format!(
            "SELECT a.attidentity FROM pg_attribute a              WHERE a.attrelid = '\"{schema}\".users'::regclass AND a.attname = 'id'"
        ),
    )
    .await;
    assert_eq!(identities[0], "a");
    let orders_identity = scalar_rows(
        connection,
        &format!(
            "SELECT a.attidentity FROM pg_attribute a              WHERE a.attrelid = '\"{schema}\".orders'::regclass AND a.attname = 'id'"
        ),
    )
    .await;
    assert_eq!(orders_identity[0], "d");

    let inserted = scalar_rows(
        connection,
        &format!(
            "INSERT INTO \"{schema}\".orders (user_id, qty, price) VALUES (1, 1, 1.00) RETURNING id::text"
        ),
    )
    .await;
    assert_eq!(inserted[0], "3", "显式 ID 回放后必须能从高水位继续自增");

    let cycle_fks = scalar_rows(
        connection,
        &format!(
            "SELECT count(*)::text FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid              JOIN pg_namespace n ON n.oid = t.relnamespace              WHERE n.nspname = '{schema}' AND c.contype = 'f' AND t.relname LIKE 'cycle_%'"
        ),
    )
    .await;
    assert_eq!(cycle_fks[0], "2");

    let shared_state = scalar_rows(
        connection,
        &format!("SELECT last_value::text FROM \"{schema}\".shared_seq"),
    )
    .await;
    assert_eq!(shared_state[0], "205", "共享序列高水位应恢复");

    let owner = scalar_rows(
        connection,
        &format!(
            "SELECT count(*)::text FROM pg_depend d JOIN pg_class s ON s.oid = d.objid              JOIN pg_namespace n ON n.oid = s.relnamespace              WHERE n.nspname = '{schema}' AND s.relname = 'shared_seq' AND d.deptype IN ('a','i')"
        ),
    )
    .await;
    assert_eq!(owner[0], "0", "共享序列不应绑定任何列");

    let events = scalar_rows(
        connection,
        &format!("SELECT count(DISTINCT tableoid)::text FROM \"{schema}\".events"),
    )
    .await;
    assert_eq!(events[0], "2", "分区子表应恢复且数据落在正确的分区");
    let countdown = scalar_rows(
        connection,
        &format!("SELECT last_value::text || ',' || is_called::text FROM \"{schema}\".countdown"),
    )
    .await;
    assert_eq!(countdown[0], "42,false");
    let next_id = scalar_rows(
        connection,
        &format!("INSERT INTO \"{schema}\".counters (note) VALUES ('next') RETURNING id::text"),
    )
    .await;
    assert_eq!(next_id[0], "42");

    let events_total = scalar_rows(
        connection,
        &format!("SELECT count(*)::text FROM \"{schema}\".events"),
    )
    .await;
    assert_eq!(events_total[0], "3");
}

/// 自定义类型（enum/域/复合/范围）与几何、全文、钱币等「驱动不解码」的类型，
/// 导出时必须先生成类型定义，否则回放直接失败。
#[tokio::test]
async fn postgres_real_sql_dump_round_trips_custom_and_exotic_types() {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return;
    };
    let config = optional_database(
        &config,
        &std::env::var("ONETCLI_TEST_POSTGRES_DATABASE").unwrap_or_else(|_| "postgres".to_string()),
    );
    let schema = unique_schema("exotic");
    let plugin = PostgresPlugin::new();
    let mut connection = plugin
        .create_connection(config.clone())
        .await
        .expect("PostgreSQL should connect");
    let conn: &(dyn DbConnection + Send + Sync) = connection.as_ref();

    reset_schema(&plugin, conn, &schema).await;
    execute(&plugin, conn, &exotic_fixture(&schema)).await;
    let expected = row_json(conn, &schema, "exotic").await;
    assert_eq!(expected.len(), 2, "fixture should insert two rows");

    let database = conn
        .current_database()
        .await
        .expect("current database")
        .unwrap_or_default();
    let tables = plugin
        .list_tables(conn, &database, Some(schema.clone()))
        .await
        .expect("list tables")
        .into_iter()
        .map(|table| table.name)
        .collect::<Vec<_>>();
    let exported = plugin
        .export_data(
            conn,
            &ExportConfig {
                format: DataFormat::Sql,
                database,
                schema: Some(schema.clone()),
                tables,
                include_schema: true,
                include_data: true,
                ..Default::default()
            },
        )
        .await
        .expect("export custom types dump");
    assert!(exported.success, "export errors: {:?}", exported.errors);
    assert_eq!(
        exported.errors,
        Vec::<String>::new(),
        "export should not report per-table errors"
    );
    let dump = &exported.output;
    assert!(
        dump.contains(&format!("CREATE TYPE \"{schema}\""))
            || dump.contains("CREATE TYPE \"public\""),
        "dump should declare the custom types:\n{dump}"
    );
    assert!(dump.contains("AS ENUM ('sad', 'ok', 'happy')"), "{dump}");
    assert!(dump.contains("CREATE DOMAIN"), "{dump}");
    assert!(
        dump.contains("AS RANGE (subtype = double precision)"),
        "{dump}"
    );
    assert!(dump.contains("AS (a integer, b text)"), "{dump}");
    if std::env::var("NAVOP_TEST_DUMP_OUT").is_ok() {
        let path = std::path::Path::new("/tmp/navop_exotic_dump.sql");
        std::fs::write(path, dump).expect("write exotic dump");
        eprintln!("exotic dump written to {}", path.display());
    }

    connection.disconnect().await.expect("disconnect");

    // 同一个库、同名 schema 回放，等价于「导出后导入到干净环境」。
    let mut connection = plugin.create_connection(config).await.expect("reconnect");
    let conn: &(dyn DbConnection + Send + Sync) = connection.as_ref();
    drop_schema(&plugin, conn, &schema).await;
    reset_schema(&plugin, conn, &schema).await;
    let imported = plugin
        .import_data(
            conn,
            &db::import_export::ImportConfig {
                format: DataFormat::Sql,
                database: conn
                    .current_database()
                    .await
                    .expect("current database")
                    .unwrap_or_default(),
                schema: Some(schema.clone()),
                use_transaction: true,
                ..Default::default()
            },
            &exported.output,
        )
        .await
        .expect("import custom types dump");
    assert!(imported.success, "import errors: {:?}", imported.errors);

    let actual = row_json(conn, &schema, "exotic").await;
    assert_eq!(actual, expected, "round-tripped rows should be identical");
    let no_pk = scalar_rows(
        conn,
        &format!("SELECT count(*)::text FROM \"{schema}\".no_pk"),
    )
    .await;
    assert_eq!(no_pk[0], "3");
    let empty = scalar_rows(
        conn,
        &format!("SELECT count(*)::text FROM \"{schema}\".empty_table"),
    )
    .await;
    assert_eq!(empty[0], "0");
    let big = scalar_rows(
        conn,
        &format!(
            "SELECT count(*)::text || ',' || sum(length(payload))::text FROM \"{schema}\".big_text"
        ),
    )
    .await;
    assert_eq!(big[0], "3,1502000");

    drop_schema(&plugin, conn, &schema).await;
    connection.disconnect().await.expect("disconnect");
}

fn exotic_fixture(schema: &str) -> String {
    format!(
        r#"
CREATE TYPE "{schema}".mood AS ENUM ('sad', 'ok', 'happy');
CREATE DOMAIN "{schema}".positive_int AS integer NOT NULL DEFAULT 1
    CONSTRAINT positive_int_positive CHECK (VALUE > 0);
CREATE TYPE "{schema}".pair AS (a integer, b text);
CREATE TYPE "{schema}".floatrange2 AS RANGE (subtype = double precision);
CREATE TABLE "{schema}".exotic (
    id integer PRIMARY KEY,
    mood_value "{schema}".mood NOT NULL,
    mood_array "{schema}".mood[] NOT NULL,
    positive "{schema}".positive_int NOT NULL,
    pair_value "{schema}".pair,
    range_value "{schema}".floatrange2,
    money_value money,
    bits bit(8),
    varbits bit varying,
    vector_value tsvector,
    point_value point,
    polygon_value polygon,
    circle_value circle,
    lsn_value pg_lsn,
    range_int int4range,
    jsonpath_value jsonpath
);
INSERT INTO "{schema}".exotic VALUES
    (1, 'happy', ARRAY['sad','ok']::"{schema}".mood[], 42, (1, 'first'), '[1.5,3.5)',
     1234.56, B'10101010', B'101', 'a fat cat'::tsvector, '(1,2)', '((0,0),(1,1),(2,0))',
     '<(1,2),3>', '0/16B6C50', '[1,10)', '$.a[*] ? (@ > 2)'),
    (2, 'sad', ARRAY[]::"{schema}".mood[], 1, NULL, NULL,
     -0.01, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 'empty', NULL);
CREATE TABLE "{schema}".no_pk (a integer, b text);
INSERT INTO "{schema}".no_pk VALUES (1, 'x'), (1, 'x'), (2, NULL);
CREATE TABLE "{schema}".empty_table (id integer PRIMARY KEY);
-- 单行超过 4MB 的语句要能独立成句，且不能把后面的行一起撑爆。
CREATE TABLE "{schema}".big_text (id integer PRIMARY KEY, payload text NOT NULL);
INSERT INTO "{schema}".big_text VALUES
    (1, repeat('中', 1500000)),
    (2, repeat('x', 1000)),
    (3, repeat('y', 1000));
"#
    )
}

/// `row_to_json` 的结果对同一次查询稳定，用它比较回放前后的整行内容。
async fn row_json(
    connection: &(dyn DbConnection + Send + Sync),
    schema: &str,
    table: &str,
) -> Vec<String> {
    scalar_rows(
        connection,
        &format!(
            "SELECT (row_to_json(row))::text FROM (SELECT * FROM \"{schema}\".\"{table}\" ORDER BY id) row"
        ),
    )
    .await
}

/// 真机回归：keyset 分页必须按输出顺序跨页推进，且分页导出要在一致性快照里完成。
///
/// 2500 行 + 每页 1000 行会走 3 次分页查询；有主键的表用主键 keyset，
/// 回放后行数必须完整。
#[tokio::test]
async fn postgres_real_keyset_export_pages_in_primary_key_order() {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return;
    };
    let config = optional_database(
        &config,
        &std::env::var("ONETCLI_TEST_POSTGRES_DATABASE").unwrap_or_else(|_| "postgres".to_string()),
    );
    let schema = unique_schema("keyset");
    let plugin = PostgresPlugin::new();
    let mut connection = plugin
        .create_connection(config)
        .await
        .expect("PostgreSQL should connect");
    reset_schema(&plugin, connection.as_ref(), &schema).await;
    execute(
        &plugin,
        connection.as_ref(),
        &format!(
            "CREATE TABLE \"{schema}\".items (id bigint PRIMARY KEY, label text NOT NULL); \
             INSERT INTO \"{schema}\".items SELECT g, 'row-' || g FROM generate_series(1, 2500) g;"
        ),
    )
    .await;

    let database = connection
        .current_database()
        .await
        .expect("current database")
        .unwrap_or_default();
    let exported = plugin
        .export_data(
            connection.as_ref(),
            &ExportConfig {
                format: DataFormat::Sql,
                database: database.clone(),
                schema: Some(schema.clone()),
                tables: vec!["items".to_string()],
                include_schema: true,
                include_data: true,
                ..Default::default()
            },
        )
        .await
        .expect("keyset export should succeed");
    assert!(exported.success, "export errors: {:?}", exported.errors);
    assert_eq!(exported.rows_exported, 2500);
    let first = exported
        .output
        .find("(1, E'row-1')")
        .expect("first row should be exported");
    let second_page = exported
        .output
        .find("(1001, E'row-1001')")
        .expect("second page should start at 1001");
    let third_page = exported
        .output
        .find("(2001, E'row-2001')")
        .expect("third page should start at 2001");
    assert!(
        first < second_page && second_page < third_page,
        "keyset pages should be emitted in ascending primary key order"
    );

    reset_schema(&plugin, connection.as_ref(), &schema).await;
    let imported = plugin
        .import_data(
            connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Sql,
                database: database.clone(),
                schema: Some(schema.clone()),
                stop_on_error: true,
                use_transaction: true,
                ..Default::default()
            },
            &exported.output,
        )
        .await
        .expect("keyset dump should import");
    assert!(imported.success, "import errors: {:?}", imported.errors);
    assert_eq!(
        scalar_rows(
            connection.as_ref(),
            &format!("SELECT count(*) FROM \"{schema}\".items"),
        )
        .await,
        vec!["2500".to_string()]
    );

    drop_schema(&plugin, connection.as_ref(), &schema).await;
    connection.disconnect().await.expect("disconnect");
}
