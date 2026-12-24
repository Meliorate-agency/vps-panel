use crate::error::{AgentError, AgentResult};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use mysql_async::prelude::*;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Deserialize)]
pub struct CreateUser {
    pub user: String,
    pub password: Option<String>,
    #[serde(default = "default_host")]
    pub host: String,
}

#[derive(Deserialize)]
pub struct CreateDatabase {
    pub name: String,
}

#[derive(Deserialize)]
pub struct Grant {
    pub user: String,
    pub host: Option<String>,
    pub database: String,
    #[serde(default = "default_priv")]
    pub privileges: String,
}

#[derive(Serialize)]
pub struct UserRow {
    pub user: String,
    pub host: String,
}

#[derive(Serialize)]
pub struct GrantedUser {
    pub user: String,
    pub host: String,
}

#[derive(Serialize)]
pub struct DatabaseRow {
    pub name: String,
    pub users: Vec<GrantedUser>,
}

#[derive(Deserialize)]
pub struct Revoke {
    pub user: String,
    pub host: Option<String>,
    pub database: String,
}

#[derive(Serialize)]
pub struct CreateUserResp {
    pub user: String,
    pub host: String,
    pub initial_password: String,
}

#[derive(Deserialize)]
pub struct SetUserPassword {
    #[serde(default = "default_host")]
    pub host: String,
    pub password: Option<String>,
}

#[derive(Serialize)]
pub struct SetUserPasswordResp {
    pub user: String,
    pub host: String,
    pub password: String,
}

fn default_host() -> String {
    "localhost".into()
}

fn default_priv() -> String {
    "ALL PRIVILEGES".into()
}

const RESERVED_USERS: &[&str] = &[
    "",
    "root",
    "mariadb.sys",
    "mysql",
    "sys",
    "debian-sys-maint",
    "pdns",
    "mail",
    "panel",
];

const RESERVED_DBS: &[&str] = &[
    "information_schema",
    "performance_schema",
    "mysql",
    "sys",
    "pdns",
    "mail",
    "panel",
];

pub(crate) fn is_reserved_user(s: &str) -> bool {
    RESERVED_USERS.iter().any(|r| r.eq_ignore_ascii_case(s))
}

pub(crate) fn is_reserved_db(s: &str) -> bool {
    RESERVED_DBS.iter().any(|r| r.eq_ignore_ascii_case(s))
}

pub async fn list_users(State(state): State<AppState>) -> AgentResult<Json<Vec<UserRow>>> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    let rows: Vec<(String, String)> = conn
        .query("SELECT User, Host FROM mysql.user")
        .await?;
    Ok(Json(
        rows.into_iter()
            .filter(|(user, _)| !is_reserved_user(user))
            .map(|(user, host)| UserRow { user, host })
            .collect(),
    ))
}

pub async fn list_databases(State(state): State<AppState>) -> AgentResult<Json<Vec<DatabaseRow>>> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    let schemas: Vec<String> = conn
        .query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA")
        .await?;
    let grants: Vec<(String, String, String)> = conn
        .query("SELECT Db, User, Host FROM mysql.db")
        .await?;
    let mut by_db: std::collections::HashMap<String, Vec<GrantedUser>> =
        std::collections::HashMap::new();
    for (db, user, host) in grants {
        if is_reserved_user(&user) {
            continue;
        }
        by_db
            .entry(unescape_grant_db(&db))
            .or_default()
            .push(GrantedUser { user, host });
    }
    Ok(Json(
        schemas
            .into_iter()
            .filter(|name| !is_reserved_db(name))
            .map(|name| {
                let mut users = by_db.remove(&name).unwrap_or_default();
                users.sort_by(|a, b| a.user.cmp(&b.user).then_with(|| a.host.cmp(&b.host)));
                users.dedup_by(|a, b| a.user == b.user && a.host == b.host);
                DatabaseRow { name, users }
            })
            .collect(),
    ))
}

fn unescape_grant_db(db: &str) -> String {
    let mut out = String::with_capacity(db.len());
    let mut chars = db.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next().unwrap_or('\\'));
        } else {
            out.push(c);
        }
    }
    out
}

fn grant_db_pattern(db: &str) -> String {
    let mut out = String::with_capacity(db.len() + 2);
    for c in db.chars() {
        if matches!(c, '_' | '%' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn grant_db_spellings(db: &str) -> Vec<String> {
    let escaped = grant_db_pattern(db);
    if escaped == db {
        vec![escaped]
    } else if escaped.chars().count() > 64 {
        vec![db.to_string()]
    } else {
        vec![escaped, db.to_string()]
    }
}

fn is_no_such_grant(e: &mysql_async::Error) -> bool {
    matches!(e, mysql_async::Error::Server(s) if matches!(s.code, 1141 | 1147 | 1403))
}

fn quote_ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

pub(crate) fn quote_account(user: &str, host: &str) -> String {
    let user = if user.is_empty() { "''".to_string() } else { quote_ident(user) };
    format!("{user}@{}", quote_ident(host))
}

fn revoke_statements(on: &str, account: &str) -> [String; 2] {
    [
        format!("REVOKE GRANT OPTION ON {on} FROM {account}"),
        format!("REVOKE ALL PRIVILEGES ON {on} FROM {account}"),
    ]
}

async fn revoke_grants_of_dropped_db(
    conn: &mut mysql_async::Conn,
    db: &str,
) -> Result<usize, mysql_async::Error> {
    let mut grants: Vec<(String, String, String)> = Vec::new();
    for spelling in grant_db_spellings(db) {
        let rows: Vec<(String, String)> = conn
            .exec("SELECT User, Host FROM mysql.db WHERE Db = ?", (spelling.as_str(),))
            .await?;
        let on = format!("{}.*", quote_ident(&spelling));
        grants.extend(rows.into_iter().map(|(user, host)| (on.clone(), user, host)));
    }
    let tables: Vec<(String, String, String)> = conn
        .exec("SELECT User, Host, Table_name FROM mysql.tables_priv WHERE Db = ?", (db,))
        .await?;
    for (user, host, table) in tables {
        grants.push((format!("{}.{}", quote_ident(db), quote_ident(&table)), user, host));
    }
    let routines: Vec<(String, String, String, String)> = conn
        .exec(
            "SELECT User, Host, Routine_name, Routine_type FROM mysql.procs_priv WHERE Db = ?",
            (db,),
        )
        .await?;
    for (user, host, routine, kind) in routines {
        let kind = kind.to_ascii_uppercase();
        if !matches!(kind.as_str(), "FUNCTION" | "PROCEDURE" | "PACKAGE" | "PACKAGE BODY") {
            continue;
        }
        grants.push((
            format!("{kind} {}.{}", quote_ident(db), quote_ident(&routine)),
            user,
            host,
        ));
    }
    for (on, user, host) in &grants {
        for stmt in revoke_statements(on, &quote_account(user, host)) {
            if let Err(e) = conn.query_drop(stmt).await {
                if !is_no_such_grant(&e) {
                    return Err(e);
                }
            }
        }
    }
    if !grants.is_empty() {
        conn.query_drop("FLUSH PRIVILEGES").await?;
    }
    Ok(grants.len())
}

pub async fn create_user(
    State(state): State<AppState>,
    Json(req): Json<CreateUser>,
) -> AgentResult<Json<CreateUserResp>> {
    validate_ident(&req.user)?;
    validate_host(&req.host)?;
    if is_reserved_user(&req.user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system user — pick a different name",
            req.user
        )));
    }
    let password = password_or_random(req.password);
    let mut conn = state.mariadb.pool().get_conn().await?;
    let stmt = format!(
        "CREATE USER '{}'@'{}' IDENTIFIED BY '{}'",
        escape(&req.user),
        escape(&req.host),
        escape_string(&password)
    );
    conn.query_drop(stmt).await?;
    Ok(Json(CreateUserResp {
        user: req.user,
        host: req.host,
        initial_password: password,
    }))
}

pub async fn set_user_password(
    State(state): State<AppState>,
    Path(user): Path<String>,
    Json(req): Json<SetUserPassword>,
) -> AgentResult<Json<SetUserPasswordResp>> {
    validate_ident(&user)?;
    validate_host(&req.host)?;
    if is_reserved_user(&user) {
        return Err(AgentError::Invalid(format!(
            "'{user}' is a reserved system user — refusing to change its password"
        )));
    }
    let password = password_or_random(req.password);
    let mut conn = state.mariadb.pool().get_conn().await?;
    let stmt = format!(
        "ALTER USER '{}'@'{}' IDENTIFIED BY '{}'",
        escape(&user),
        escape(&req.host),
        escape_string(&password)
    );
    conn.query_drop(stmt).await?;
    Ok(Json(SetUserPasswordResp {
        user,
        host: req.host,
        password,
    }))
}

pub async fn create_database(
    State(state): State<AppState>,
    Json(req): Json<CreateDatabase>,
) -> AgentResult<Json<DatabaseRow>> {
    validate_ident(&req.name)?;
    if is_reserved_db(&req.name) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — pick a different name",
            req.name
        )));
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    conn.query_drop(format!(
        "CREATE DATABASE `{}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
        escape(&req.name)
    ))
    .await?;
    Ok(Json(DatabaseRow {
        name: req.name,
        users: Vec::new(),
    }))
}

pub async fn grant(
    State(state): State<AppState>,
    Json(req): Json<Grant>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&req.user)?;
    validate_lenient("database", &req.database)?;
    if is_reserved_user(&req.user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system user — refusing to grant",
            req.user
        )));
    }
    if is_reserved_db(&req.database) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to grant",
            req.database
        )));
    }
    let host = req.host.unwrap_or_else(default_host);
    validate_host(&host)?;
    if !is_valid_priv(&req.privileges) {
        return Err(AgentError::Invalid("invalid privileges spec".into()));
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    let spellings = grant_db_spellings(&req.database);
    let mut on = &spellings[0];
    if let [escaped, plain] = spellings.as_slice() {
        let held: Vec<String> = conn
            .exec(
                "SELECT Db FROM mysql.db WHERE Db IN (?, ?) AND User = ? AND Host = ?",
                (escaped.as_str(), plain.as_str(), req.user.as_str(), host.as_str()),
            )
            .await?;
        if !held.contains(escaped) && held.contains(plain) {
            on = plain;
        }
    }
    conn.query_drop(format!(
        "GRANT {} ON `{}`.* TO '{}'@'{}'",
        req.privileges,
        escape(on),
        escape(&req.user),
        escape(&host)
    ))
    .await?;
    conn.query_drop("FLUSH PRIVILEGES").await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn revoke(
    State(state): State<AppState>,
    Json(req): Json<Revoke>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_lenient("user", &req.user)?;
    validate_lenient("database", &req.database)?;
    if is_reserved_user(&req.user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system user — refusing to revoke",
            req.user
        )));
    }
    if is_reserved_db(&req.database) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to revoke",
            req.database
        )));
    }
    let host = req.host.unwrap_or_else(default_host);
    validate_host(&host)?;
    let mut conn = state.mariadb.pool().get_conn().await?;
    let spellings = grant_db_spellings(&req.database);
    let mut revoked = false;
    let mut missing: Option<mysql_async::Error> = None;
    for db in &spellings {
        if let Err(e) = conn
            .query_drop(format!(
                "REVOKE ALL PRIVILEGES ON `{}`.* FROM '{}'@'{}'",
                escape(db),
                escape(&req.user),
                escape(&host)
            ))
            .await
        {
            if !is_no_such_grant(&e) {
                return Err(e.into());
            }
            missing.get_or_insert(e);
            continue;
        }
        revoked = true;
        if let Err(e) = conn
            .query_drop(format!(
                "REVOKE GRANT OPTION ON `{}`.* FROM '{}'@'{}'",
                escape(db),
                escape(&req.user),
                escape(&host)
            ))
            .await
        {
            if !is_no_such_grant(&e) {
                return Err(e.into());
            }
        }
    }
    if let (false, Some(e)) = (revoked, missing) {
        return Err(e.into());
    }
    conn.query_drop("FLUSH PRIVILEGES").await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

#[derive(Deserialize)]
pub struct DeleteUserQuery {
    #[serde(default)]
    pub host: Option<String>,
}

fn is_safe_db_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 255
        && h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '%' | '_' | ':' | '-'))
}

pub async fn delete_user(
    State(state): State<AppState>,
    Path(user): Path<String>,
    axum::extract::Query(q): axum::extract::Query<DeleteUserQuery>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&user)?;
    if let Some(host) = &q.host {
        if !is_safe_db_host(host) {
            return Err(AgentError::Invalid("invalid host".into()));
        }
    }
    if is_reserved_user(&user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system user — refusing to drop",
            user
        )));
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    let hosts: Vec<String> = match &q.host {
        Some(host) => vec![host.clone()],
        None => conn
            .exec("SELECT Host FROM mysql.user WHERE User = ?", (&user,))
            .await?,
    };
    for host in hosts {
        conn.query_drop(format!(
            "DROP USER IF EXISTS '{}'@'{}'",
            escape(&user),
            escape(&host)
        ))
        .await?;
    }
    conn.query_drop("FLUSH PRIVILEGES").await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn delete_database(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_lenient("database", &name)?;
    if is_reserved_db(&name) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to drop",
            name
        )));
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    conn.query_drop(format!("DROP DATABASE IF EXISTS `{}`", escape(&name)))
        .await?;
    match revoke_grants_of_dropped_db(&mut conn, &name).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(database = %name, grants = n, "revoked the grants on a dropped database"),
        Err(e) => {
            return Err(AgentError::Other(anyhow::anyhow!(
                "database `{name}` was dropped, but not all grants on it could be removed (a new database of this name would be open to the users that had them): {e}"
            )))
        }
    }
    Ok(Json(crate::ipc::OkResponse::default()))
}

const IMPORT_HEADER_SCAN_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
pub struct ImportSql {
    pub root: String,
    pub path: String,
    pub target_db: Option<String>,
    #[serde(default)]
    pub create_target: bool,
    #[serde(default)]
    pub drop_first: bool,
}

#[derive(Serialize)]
pub struct ImportSqlAccepted {
    pub task_id: String,
    pub database: String,
    pub dump_defines_db: bool,
}

pub async fn import_sql(
    State(state): State<AppState>,
    Json(req): Json<ImportSql>,
) -> AgentResult<Json<ImportSqlAccepted>> {
    let (dump_path, meta) = super::files::resolve_read_file(&req.root, &req.path).await?;
    let size = meta.len();
    if size == 0 {
        return Err(AgentError::Invalid("the dump file is empty".into()));
    }
    if !dump_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
    {
        return Err(AgentError::Invalid(
            "only .sql files can be imported (gzip the download, not the import)".into(),
        ));
    }

    let header = read_dump_header(&dump_path, size).await?;
    let detected = detect_dump_database(&header);

    let (db, dump_defines_db) = match detected {
        Some(name) => (name, true),
        None => {
            let t = req.target_db.as_deref().unwrap_or("").trim().to_string();
            if t.is_empty() {
                return Err(AgentError::Invalid(
                    "this dump has no CREATE DATABASE / USE header — choose a target database"
                        .into(),
                ));
            }
            (t, false)
        }
    };
    if dump_defines_db {
        validate_detected_db(&db)?;
    } else {
        validate_ident(&db)?;
    }
    if is_reserved_db(&db) {
        return Err(AgentError::Invalid(format!(
            "this import targets `{db}`, a reserved system database — refusing"
        )));
    }

    if !dump_defines_db && !req.create_target && !req.drop_first {
        let mut conn = state.mariadb.pool().get_conn().await?;
        let exists: Option<String> = conn
            .exec_first(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?",
                (db.as_str(),),
            )
            .await?;
        if exists.is_none() {
            return Err(AgentError::Invalid(format!(
                "database `{db}` does not exist — pick an existing database or choose to create it"
            )));
        }
    }

    if let Some(free) = super::files::available_bytes(
        dump_path.parent().unwrap_or_else(|| std::path::Path::new("/")),
    ) {
        let needed = (size + size / 2).max(1024 * 1024 * 1024);
        if free < needed {
            return Err(AgentError::Conflict(format!(
                "not enough free disk space: importing this {} MB dump needs ~{} MB headroom but only {} MB is free",
                size / (1024 * 1024),
                needed / (1024 * 1024),
                free / (1024 * 1024)
            )));
        }
    }

    if state.tasks.any_live_with_prefix("db:import:") {
        return Err(AgentError::Conflict(
            "another SQL import is already running — wait for it to finish first".into(),
        ));
    }

    let task = state.tasks.create_alone(&format!("db:import:{db}"), &["db:import:"])?;
    let task_id = task.id.clone();
    tokio::spawn(run_import_task(
        task,
        state.mariadb.clone(),
        dump_path,
        size,
        mariadb_socket_path(&state.config.mariadb_url),
        db.clone(),
        dump_defines_db,
        dump_defines_db && dump_creates_database(&header),
        req.drop_first,
        req.create_target,
    ));

    Ok(Json(ImportSqlAccepted {
        task_id,
        database: db,
        dump_defines_db,
    }))
}

async fn read_dump_header(path: &std::path::Path, size: u64) -> AgentResult<String> {
    let mut f = tokio::fs::File::open(path).await.map_err(AgentError::Io)?;
    let mut buf = vec![0u8; IMPORT_HEADER_SCAN_BYTES.min(size as usize)];
    let mut read = 0usize;
    while read < buf.len() {
        let n = f.read(&mut buf[read..]).await.map_err(AgentError::Io)?;
        if n == 0 {
            break;
        }
        read += n;
    }
    buf.truncate(read);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn detect_dump_database(header: &str) -> Option<String> {
    let patterns = [
        r#"(?im)^\s*CREATE\s+DATABASE\s+(?:/\*!\d+\s+IF\s+NOT\s+EXISTS\s*\*/\s*|IF\s+NOT\s+EXISTS\s+)?`([^`\r\n]+)`"#,
        r#"(?im)^\s*CREATE\s+DATABASE\s+(?:/\*!\d+\s+IF\s+NOT\s+EXISTS\s*\*/\s*|IF\s+NOT\s+EXISTS\s+)?([A-Za-z0-9_$]+)"#,
        r#"(?im)^\s*USE\s+`([^`\r\n]+)`\s*;"#,
        r#"(?im)^\s*USE\s+([A-Za-z0-9_$]+)\s*;"#,
    ];
    for p in patterns {
        if let Some(c) = regex::Regex::new(p).unwrap().captures(header) {
            return Some(c[1].to_string());
        }
    }
    None
}

fn dump_creates_database(header: &str) -> bool {
    regex::Regex::new(r"(?im)^\s*CREATE\s+DATABASE\b")
        .unwrap()
        .is_match(header)
}

fn validate_detected_db(s: &str) -> AgentResult<()> {
    validate_lenient("the dump's database name", s)
}

fn validate_lenient(what: &str, s: &str) -> AgentResult<()> {
    if s.is_empty() || s.len() > 64 {
        return Err(AgentError::Invalid(format!("{what} has an invalid length")));
    }
    if s.chars().any(|c| c.is_control()) || s.contains(['`', '\'', '"', '\\']) {
        return Err(AgentError::Invalid(format!(
            "{what} contains invalid characters"
        )));
    }
    Ok(())
}

fn mariadb_socket_path(url: &str) -> String {
    url.split_once("socket=")
        .map(|(_, rest)| rest.split('&').next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/var/run/mysqld/mysqld.sock".to_string())
}

fn client_command(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("EDITOR", "true").env("VISUAL", "true");
    for name in crate::exec::AGENT_SECRET_ENV {
        cmd.env_remove(name);
    }
    cmd
}

async fn find_mariadb_client() -> std::io::Result<(&'static str, bool)> {
    static SANDBOX_CLIENT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    if let Some(bin) = SANDBOX_CLIENT.get() {
        return Ok((bin, true));
    }
    for bin in ["mariadb", "mysql"] {
        match client_command(bin)
            .args(["--sandbox", "--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
        {
            Ok(status) => {
                if status.success() {
                    let _ = SANDBOX_CLIENT.set(bin);
                }
                return Ok((bin, status.success()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "neither `mariadb` nor `mysql` client binary found — install mariadb-client",
    ))
}

fn client_guard(sandbox: bool) -> &'static str {
    if sandbox {
        "--sandbox"
    } else {
        "--binary-mode"
    }
}

const SANDBOX_COMMENT: &[u8] = br"/*M!999999\- enable the sandbox mode */";

fn without_sandbox_comment(head: &[u8]) -> &[u8] {
    head.strip_prefix(SANDBOX_COMMENT).unwrap_or(head)
}

async fn read_up_to(file: &mut tokio::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut read = 0usize;
    while read < buf.len() {
        let n = file.read(&mut buf[read..]).await?;
        if n == 0 {
            break;
        }
        read += n;
    }
    Ok(read)
}

fn spawn_mariadb_client(bin: &str, args: &[String]) -> std::io::Result<tokio::process::Child> {
    client_command(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

enum ImportEv {
    Line(String),
    Progress(u64),
    PumpDone(Result<u64, String>),
}

fn spawn_line_drain(
    stream: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    tx: tokio::sync::mpsc::UnboundedSender<ImportEv>,
) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        let mut sent = 0usize;
        while let Ok(Some(l)) = lines.next_line().await {
            sent += 1;
            if sent <= 200 {
                let _ = tx.send(ImportEv::Line(l));
            } else if sent == 201 {
                let _ = tx.send(ImportEv::Line("… further client output truncated".into()));
            }
        }
    });
}

fn import_error_hints(output: &[String], sandbox: bool) -> Vec<String> {
    let joined = output.join("\n");
    let mut hints = Vec::new();
    if joined.contains("max_allowed_packet") || joined.contains("server has gone away") {
        hints.push(
            "Hint: a statement in this dump exceeds the server's max_allowed_packet. Raise it (e.g. `max_allowed_packet = 256M` under [mysqld] in /etc/mysql/mariadb.conf.d/) and re-run the import."
                .to_string(),
        );
    }
    if joined.contains("Not allowed in the sandbox mode") {
        hints.push(
            "Hint: the dump has a client command that runs a program or reads or writes a file on this server (`system` or `\\!`, `source` or `\\.`, `tee`). An import does not run those. Remove that line (the error above has its number) and import again."
                .to_string(),
        );
    }
    if joined.contains("disabled the local infile capability") {
        hints.push(
            "Hint: the dump has a LOAD DATA LOCAL INFILE statement, which makes the client send a file from this server to the database. An import does not do that; a dump carries its rows as INSERT statements."
                .to_string(),
        );
    }
    if joined.contains("Unknown command '\\-'") {
        hints.push(
            "Hint: the dump has the MariaDB 10.11.8+ sandbox-mode line after its first line (two dumps joined into one file?) and this server's client is too old to understand it. Update mariadb-client and retry."
                .to_string(),
        );
    } else if !sandbox && names_client_command(&joined) {
        hints.push(
            "Hint: this server's MariaDB client is older than 10.11.8, so the import runs with the client's own commands switched off, and the dump uses one. Update mariadb-client and retry, or remove that line (the error above has its number)."
                .to_string(),
        );
    }
    hints
}

fn names_client_command(output: &str) -> bool {
    const MARK: &str = "Unknown command '\\";
    output.match_indices(MARK).any(|(at, _)| {
        output[at + MARK.len()..]
            .chars()
            .next()
            .is_some_and(|c| "?!.#cdeGghnPpqRrsTtuWw".contains(c))
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_import_task(
    task: crate::ipc::tasks::TaskHandle,
    mariadb: crate::db::MariaDb,
    dump: PathBuf,
    size: u64,
    socket: String,
    db: String,
    dump_defines_db: bool,
    dump_creates_db: bool,
    drop_first: bool,
    create_target: bool,
) {
    task.start();
    task.log(format!(
        "Importing {} ({} MB) into `{}`",
        dump.display(),
        size / (1024 * 1024),
        db
    ));
    task.log(if dump_defines_db {
        "The dump carries its own CREATE DATABASE / USE statements.".to_string()
    } else {
        format!("Headerless dump — statements run against `{db}`.")
    });

    let (client, sandbox) = match find_mariadb_client().await {
        Ok(found) => found,
        Err(e) => {
            task.log(format!("could not start the mariadb client: {e}"));
            task.finish(false);
            return;
        }
    };
    if !sandbox {
        task.log(
            "This server's MariaDB client is older than 10.11.8 and has no sandbox mode: importing with the client's own commands switched off (--binary-mode).",
        );
    }

    let mut file = match tokio::fs::File::open(&dump).await {
        Ok(file) => file,
        Err(e) => {
            task.log(format!("could not open the dump, so nothing was changed: {e}"));
            task.finish(false);
            return;
        }
    };

    if drop_first || (!dump_defines_db && create_target) {
        let mut conn = match mariadb.pool().get_conn().await {
            Ok(c) => c,
            Err(e) => {
                task.log(format!("mariadb connection failed: {e}"));
                task.finish(false);
                return;
            }
        };
        if drop_first {
            if let Err(e) = conn
                .query_drop(format!("DROP DATABASE IF EXISTS `{}`", escape(&db)))
                .await
            {
                task.log(format!("DROP DATABASE failed: {e}"));
                task.finish(false);
                return;
            }
            task.log(format!("Dropped database `{db}` (clean re-import requested)."));
        }
        if !dump_creates_db {
            if let Err(e) = conn
                .query_drop(format!(
                    "CREATE DATABASE IF NOT EXISTS `{}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
                    escape(&db)
                ))
                .await
            {
                task.log(format!("CREATE DATABASE failed: {e}"));
                task.finish(false);
                return;
            }
            task.log(format!("Ensured database `{db}` exists (utf8mb4)."));
        }
    }

    let mut args: Vec<String> = vec![
        format!("--socket={socket}"),
        "-u".into(),
        "root".into(),
        "--default-character-set=utf8mb4".into(),
        "--max-allowed-packet=1G".into(),
        client_guard(sandbox).into(),
        "--local-infile=0".into(),
    ];
    if !dump_defines_db {
        args.push(db.clone());
    }

    let mut child = match spawn_mariadb_client(client, &args) {
        Ok(c) => c,
        Err(e) => {
            task.log(format!("could not start the mariadb client: {e}"));
            task.finish(false);
            return;
        }
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ImportEv>();
    spawn_line_drain(child.stdout.take().expect("stdout piped"), tx.clone());
    spawn_line_drain(child.stderr.take().expect("stderr piped"), tx.clone());

    let mut stdin = child.stdin.take().expect("stdin piped");
    tokio::spawn(async move {
        let res = async {
            let mut buf = vec![0u8; 256 * 1024];
            let mut written: u64 = 0;
            let mut last_progress: u64 = 0;
            if !sandbox {
                let n = read_up_to(&mut file, &mut buf[..SANDBOX_COMMENT.len()])
                    .await
                    .map_err(|e| e.to_string())?;
                if let Err(e) = stdin.write_all(without_sandbox_comment(&buf[..n])).await {
                    return Err(format!("client stopped reading input: {e}"));
                }
                written += n as u64;
            }
            loop {
                let n = file.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                if let Err(e) = stdin.write_all(&buf[..n]).await {
                    return Err(format!("client stopped reading input: {e}"));
                }
                written += n as u64;
                if written - last_progress >= 32 * 1024 * 1024 {
                    last_progress = written;
                    let _ = tx.send(ImportEv::Progress(written));
                }
            }
            stdin.shutdown().await.ok();
            Ok(written)
        }
        .await;
        let _ = tx.send(ImportEv::PumpDone(res));
    });

    let mut client_output: Vec<String> = Vec::new();
    let mut pump_result: Option<Result<u64, String>> = None;
    while let Some(ev) = rx.recv().await {
        match ev {
            ImportEv::Line(l) => {
                client_output.push(l.clone());
                task.log(l);
            }
            ImportEv::Progress(done) => {
                let pct = done.saturating_mul(100) / size.max(1);
                task.log(format!(
                    "… fed {} MB of {} MB ({pct}%)",
                    done / (1024 * 1024),
                    size / (1024 * 1024)
                ));
            }
            ImportEv::PumpDone(r) => pump_result = Some(r),
        }
    }

    let status = child.wait().await;
    match status {
        Ok(s) if s.success() => {
            if let Some(why) = dump_not_used_to_its_end(&pump_result, size) {
                task.log(format!(
                    "The import is not complete: {why}. `{db}` may hold only part of the dump. Import it again."
                ));
                task.finish(false);
                return;
            }
            match mariadb.pool().get_conn().await {
                Ok(mut conn) => {
                    let counts: Result<Option<(u64, u64)>, _> = conn
                        .exec_first(
                            "SELECT COUNT(*), CAST(COALESCE(SUM(TABLE_ROWS), 0) AS UNSIGNED)
                             FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?",
                            (db.as_str(),),
                        )
                        .await;
                    match counts {
                        Ok(Some((tables, rows))) => task.log(format!(
                            "Import complete: {tables} tables in `{db}` (~{rows} rows by engine estimate)."
                        )),
                        Ok(None) => task.log("Import complete.".to_string()),
                        Err(e) => task.log(format!(
                            "Import finished but the verification query failed: {e}"
                        )),
                    }
                }
                Err(e) => task.log(format!(
                    "Import finished but the verification connection failed: {e}"
                )),
            }
            task.finish(true);
        }
        Ok(s) => {
            task.log(format!(
                "mariadb client exited with code {}",
                s.code().unwrap_or(-1)
            ));
            if let Some(Err(e)) = &pump_result {
                task.log(format!("(input feed stopped early: {e})"));
            }
            for hint in import_error_hints(&client_output, sandbox) {
                task.log(hint);
            }
            task.finish(false);
        }
        Err(e) => {
            task.log(format!("failed to wait on the mariadb client: {e}"));
            task.finish(false);
        }
    }
}

fn dump_not_used_to_its_end(fed: &Option<Result<u64, String>>, size: u64) -> Option<String> {
    match fed {
        Some(Ok(bytes)) if *bytes == size => None,
        Some(Ok(bytes)) => Some(format!("{bytes} bytes were read from the file, which had {size}")),
        Some(Err(e)) => Some(e.clone()),
        None => Some("the file was not read to its end".into()),
    }
}

fn validate_ident(s: &str) -> AgentResult<()> {
    let re = regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").unwrap();
    if !re.is_match(s) {
        return Err(AgentError::Invalid(format!("invalid identifier: {s}")));
    }
    Ok(())
}

fn validate_host(s: &str) -> AgentResult<()> {
    let re = regex::Regex::new(r"^[A-Za-z0-9_.\-%:]{1,255}$").unwrap();
    if !re.is_match(s) {
        return Err(AgentError::Invalid(format!("invalid host: {s}")));
    }
    Ok(())
}

fn is_valid_priv(s: &str) -> bool {
    let allowed = [
        "ALL PRIVILEGES",
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "CREATE",
        "DROP",
        "ALTER",
        "INDEX",
        "REFERENCES",
        "USAGE",
        "SELECT, INSERT, UPDATE, DELETE",
    ];
    allowed.contains(&s)
}

fn escape(s: &str) -> String {
    s.replace('`', "``").replace('\'', "''")
}

fn escape_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn password_or_random(given: Option<String>) -> String {
    given.filter(|p| !p.is_empty()).unwrap_or_else(random_password)
}

fn random_password() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_is_complete_only_when_the_whole_dump_was_used() {
        assert_eq!(dump_not_used_to_its_end(&Some(Ok(10)), 10), None);
        assert!(dump_not_used_to_its_end(&Some(Ok(9)), 10).is_some());
        assert!(dump_not_used_to_its_end(&Some(Err("read error".into())), 10).is_some());
        assert!(dump_not_used_to_its_end(&None, 10).is_some());
    }

    #[test]
    fn a_database_name_from_a_dump_can_be_granted_and_dropped() {
        for name in ["app-prod", "2024_data", "my shop"] {
            assert!(validate_ident(name).is_err());
            assert!(validate_lenient("database", name).is_ok(), "{name}");
            assert_eq!(escape(name), name);
        }
        for name in ["a`b", "a'b", "a\\b", "", "a\nb"] {
            assert!(validate_lenient("database", name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn grant_names_are_escaped_and_read_back() {
        assert_eq!(grant_db_pattern("shop_1"), r"shop\_1");
        assert_eq!(grant_db_pattern("a%b"), r"a\%b");
        assert_eq!(grant_db_pattern("plain"), "plain");
        for name in ["shop_1", "a_b_c", "plain", "app-prod", "100%"] {
            assert_eq!(unescape_grant_db(&grant_db_pattern(name)), name);
        }
        assert_eq!(unescape_grant_db("shop_1"), "shop_1");

        assert_eq!(grant_db_spellings("plain"), ["plain"]);
        assert_eq!(grant_db_spellings("shop_1"), [r"shop\_1", "shop_1"]);
        let long = format!("a_b_c_d_e_{}", "x".repeat(50));
        assert_eq!(grant_db_spellings(&long), [long.clone()]);
        let fits = format!("a_b_{}", "x".repeat(58));
        assert_eq!(grant_db_spellings(&fits).len(), 2);
    }

    #[test]
    fn a_use_only_dump_does_not_create_its_database() {
        let dumped = "-- MariaDB dump\n\nCREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;\n\nUSE `shop`;\n";
        assert_eq!(detect_dump_database(dumped).as_deref(), Some("shop"));
        assert!(dump_creates_database(dumped));
        let use_only = "-- Adminer 4.8.1 MySQL dump\n\nSET NAMES utf8;\n\nUSE `shop`;\n\nDROP TABLE IF EXISTS `orders`;\n";
        assert_eq!(detect_dump_database(use_only).as_deref(), Some("shop"));
        assert!(!dump_creates_database(use_only));
        assert!(!dump_creates_database("-- run CREATE DATABASE first\nUSE shop;\n"));
    }

    #[test]
    fn an_empty_password_is_replaced_by_a_generated_one() {
        assert_eq!(password_or_random(Some("s3cret".into())), "s3cret");
        assert!(password_or_random(Some(String::new())).len() >= 24);
        assert!(password_or_random(None).len() >= 24);
    }

    #[test]
    fn grants_of_a_dropped_database_are_revoked_under_any_name() {
        assert_eq!(
            revoke_statements(&format!("{}.*", quote_ident(r"shop\_1")), &quote_account("app", "localhost")),
            [
                r"REVOKE GRANT OPTION ON `shop\_1`.* FROM `app`@`localhost`",
                r"REVOKE ALL PRIVILEGES ON `shop\_1`.* FROM `app`@`localhost`",
            ]
        );
        assert_eq!(quote_ident("we`ird 't"), "`we``ird 't`");
        assert_eq!(quote_account(r"it's\me", "%.example"), r"`it's\me`@`%.example`");
        assert_eq!(quote_account("", "localhost"), "''@`localhost`");
    }

    #[test]
    fn the_client_is_told_not_to_run_its_own_commands() {
        assert_eq!(client_guard(true), "--sandbox");
        assert_eq!(client_guard(false), "--binary-mode");
        let cmd = client_command("mariadb");
        let env: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))
            })
            .collect();
        assert!(env.contains(&("EDITOR".to_string(), Some("true".to_string()))));
        assert!(env.contains(&("VISUAL".to_string(), Some("true".to_string()))));
        assert!(env.contains(&("AGENT_TOKEN".to_string(), None)));
    }

    #[test]
    fn the_sandbox_comment_is_taken_out_for_a_client_that_does_not_know_it() {
        let dump = b"/*M!999999\\- enable the sandbox mode */ \n-- MariaDB dump 10.19\nUSE `shop`;\n";
        assert_eq!(
            without_sandbox_comment(dump),
            b" \n-- MariaDB dump 10.19\nUSE `shop`;\n"
        );
        let plain = b"-- MySQL dump 10.13\nUSE `shop`;\n";
        assert_eq!(without_sandbox_comment(plain), plain);
        let later = b"\n/*M!999999\\- enable the sandbox mode */ \n";
        assert_eq!(without_sandbox_comment(later), later);
        assert_eq!(without_sandbox_comment(b""), b"");
    }

    #[test]
    fn a_refused_client_command_gets_a_hint() {
        let hints = |line: &str, sandbox: bool| import_error_hints(&[line.to_string()], sandbox);
        let refused = hints("ERROR at line 7: Not allowed in the sandbox mode", true);
        assert_eq!(refused.len(), 1);
        assert!(refused[0].contains("does not run those"));
        let old = hints(r"ERROR at line 7: Unknown command '\!'.", false);
        assert_eq!(old.len(), 1);
        assert!(old[0].contains("older than 10.11.8"));
        assert!(hints(r"ERROR at line 7: Unknown command '\\'.", false).is_empty());
        assert!(hints(r"ERROR at line 7: Unknown command '\!'.", true).is_empty());
        let joined = hints(r"ERROR at line 90: Unknown command '\-'.", false);
        assert_eq!(joined.len(), 1);
        assert!(joined[0].contains("after its first line"));
        assert!(hints("ERROR 1064 (42000) at line 3: You have an error in your SQL syntax", true).is_empty());
        let local = hints(
            "ERROR 4166 (HY000) at line 2: The used command is not allowed because the MariaDB server or client has disabled the local infile capability",
            true,
        );
        assert_eq!(local.len(), 1);
        assert!(local[0].contains("LOAD DATA LOCAL INFILE"));
    }

    #[tokio::test]
    #[ignore = "needs the mariadb client and a server it may create and drop `import_guard_test` on (IMPORT_TEST_SOCKET=/run/mysqld/mysqld.sock cargo test -- --ignored)"]
    async fn client_commands_in_a_dump_do_not_run() {
        use crate::ipc::tasks::{TaskStatus, TaskTracker};
        let socket = std::env::var("IMPORT_TEST_SOCKET").expect("IMPORT_TEST_SOCKET");
        let dir = tempfile::tempdir().unwrap();
        let panel_db = crate::db::PanelDb::open(&dir.path().join("panel.db")).unwrap();
        panel_db
            .with(|c| {
                c.execute_batch(
                    "CREATE TABLE tasks (id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL,
                     started_at TEXT NOT NULL, finished_at TEXT, log_blob TEXT NOT NULL DEFAULT '');",
                )
            })
            .unwrap();
        let tasks = TaskTracker::new(panel_db);
        let mariadb =
            crate::db::MariaDb::connect(&format!("mysql://root@localhost:3306/mysql?socket={socket}")).unwrap();
        let (client, sandbox) = find_mariadb_client().await.unwrap();
        eprintln!("client: {client}, sandbox mode: {sandbox}");

        let ran = dir.path().join("ran");
        let marker = ran.display();
        let other = dir.path().join("other.sql");
        std::fs::write(&other, format!("\\! touch {marker}\n")).unwrap();
        let use_db = "CREATE DATABASE IF NOT EXISTS import_guard_test;\nUSE import_guard_test;\n";
        let padding = "\n".repeat(70_000);
        let hostile: Vec<(&str, String)> = vec![
            ("line start", format!("{use_db}\\! touch {marker}\n")),
            ("mid line", format!("{use_db}SELECT 1 \\! touch {marker}\n")),
            ("after a statement", format!("{use_db}SELECT 1; system touch {marker}\n")),
            ("versioned comment", format!("{use_db}/*!50000 \\! touch {marker} */;\n")),
            ("named", format!("{use_db}  SYSTEM touch {marker}\n")),
            (
                "string end moved by sql_mode",
                format!("{use_db}SET sql_mode='NO_BACKSLASH_ESCAPES';\nSELECT 'a\\'; \\! touch {marker} #';\n"),
            ),
            ("another charset", format!("{use_db}\\C gbk\nSELECT 1 \u{81}\\\\! touch {marker}\n")),
            ("source", format!("{use_db}source {}\n", other.display())),
            (
                "a local file",
                format!(
                    "{use_db}CREATE TABLE IF NOT EXISTS leak (l TEXT);\nLOAD DATA LOCAL INFILE '{}' INTO TABLE leak;\n",
                    other.display()
                ),
            ),
            ("editor", format!("{use_db}SELECT 1\n\\e\n{padding}:!touch {marker}\n:q!\n")),
        ];
        for (what, sql) in hostile {
            let dump = dir.path().join("hostile.sql");
            let bytes: Vec<u8> = sql.chars().flat_map(|c| {
                if c == '\u{81}' { vec![0x81] } else { c.to_string().into_bytes() }
            }).collect();
            std::fs::write(&dump, &bytes).unwrap();
            let task = tasks.create("db:import:import_guard_test");
            let id = task.id.clone();
            run_import_task(
                task, mariadb.clone(), dump, bytes.len() as u64, socket.clone(),
                "import_guard_test".into(), true, true, false, false,
            )
            .await;
            let state = tasks.get(&id).unwrap();
            assert!(!ran.exists(), "{what}: the command ran\n{}", state.log.join("\n"));
            assert!(matches!(state.status, TaskStatus::Failed), "{what}: {}", state.log.join("\n"));
        }

        let dumped = "/*M!999999\\- enable the sandbox mode */ \n-- MariaDB dump 10.19\n\
            DROP DATABASE IF EXISTS import_guard_test;\nCREATE DATABASE import_guard_test;\nUSE `import_guard_test`;\n\
            CREATE TABLE notes (id INT PRIMARY KEY, body TEXT);\n\
            INSERT INTO notes VALUES (1,'it\\'s; system is fine \\\\! \\\\. C:\\\\Code'),(2,'a\\\\');\n\
            DELIMITER ;;\nCREATE PROCEDURE p() BEGIN SELECT 1; END ;;\nDELIMITER ;\n";
        for sql in [dumped.to_string(), dumped.replace('\n', "\r\n")] {
            let dump = dir.path().join("dumped.sql");
            std::fs::write(&dump, &sql).unwrap();
            let task = tasks.create("db:import:import_guard_test");
            let id = task.id.clone();
            run_import_task(
                task, mariadb.clone(), dump, sql.len() as u64, socket.clone(),
                "import_guard_test".into(), true, true, false, false,
            )
            .await;
            let state = tasks.get(&id).unwrap();
            assert!(matches!(state.status, TaskStatus::Succeeded), "{}", state.log.join("\n"));
            let mut conn = mariadb.pool().get_conn().await.unwrap();
            let body: Option<String> = conn
                .query_first("SELECT body FROM import_guard_test.notes WHERE id = 1")
                .await
                .unwrap();
            assert_eq!(body.as_deref(), Some(r"it's; system is fine \! \. C:\Code"));
            let routines: Option<u64> = conn
                .query_first("SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'import_guard_test'")
                .await
                .unwrap();
            assert_eq!(routines, Some(1));
        }
        let mut conn = mariadb.pool().get_conn().await.unwrap();
        conn.query_drop("DROP DATABASE IF EXISTS import_guard_test").await.unwrap();
    }
}
