use crate::error::{AgentError, AgentResult};
use crate::exec;
use axum::{
    extract::Path,
    Json,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct CreateRole {
    pub user: String,
    pub password: Option<String>,
    #[serde(default)]
    pub superuser: bool,
}

#[derive(Deserialize)]
pub struct CreateDatabase {
    pub name: String,
    pub owner: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateDatabase {
    pub new_name: Option<String>,
    pub owner: Option<String>,
}

#[derive(Deserialize)]
pub struct Grant {
    pub user: String,
    pub database: String,
    #[serde(default = "default_priv")]
    pub privileges: String,
}

#[derive(Serialize)]
pub struct RoleRow {
    pub user: String,
    pub superuser: bool,
}

#[derive(Serialize)]
pub struct DatabaseRow {
    pub name: String,
    pub owner: String,
}

#[derive(Serialize)]
pub struct CreateRoleResp {
    pub user: String,
    pub initial_password: String,
}

#[derive(Deserialize)]
pub struct PgvectorReq {
    pub database: String,
}

#[derive(Serialize)]
pub struct PgvectorStatus {
    pub available: bool,
    pub enabled: Vec<String>,
}

#[derive(Deserialize)]
pub struct SetRolePassword {
    pub password: Option<String>,
}

#[derive(Serialize)]
pub struct SetRolePasswordResp {
    pub user: String,
    pub password: String,
}

fn default_priv() -> String {
    "ALL PRIVILEGES".into()
}

const RESERVED_USERS: &[&str] = &[
    "",
    "postgres",
    "rdsadmin",
];

const RESERVED_DBS: &[&str] = &["postgres", "template0", "template1"];

pub(crate) fn is_reserved_user(s: &str) -> bool {
    RESERVED_USERS.iter().any(|r| r.eq_ignore_ascii_case(s)) || s.starts_with("pg_")
}

pub(crate) fn is_reserved_db(s: &str) -> bool {
    RESERVED_DBS.iter().any(|r| r.eq_ignore_ascii_case(s))
}

pub(crate) async fn psql_exec(sql: &str) -> AgentResult<()> {
    exec::run_with_input(
        "sudo",
        ["-u", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1"],
        sql,
    )
    .await?;
    Ok(())
}

pub(crate) async fn psql_query(sql: &str) -> AgentResult<String> {
    let out = exec::run_with_input(
        "sudo",
        [
            "-u",
            "postgres",
            "psql",
            "-X",
            "-tA",
            "-F",
            "\t",
            "-v",
            "ON_ERROR_STOP=1",
        ],
        sql,
    )
    .await?;
    Ok(out.stdout)
}

async fn psql_exec_on_db(db: &str, sql: &str) -> AgentResult<()> {
    exec::run_with_input(
        "sudo",
        [
            "-u", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1", "-d", db,
        ],
        sql,
    )
    .await?;
    Ok(())
}

pub(crate) async fn psql_query_on_db(db: &str, sql: &str) -> AgentResult<String> {
    let out = exec::run_with_input(
        "sudo",
        [
            "-u", "postgres", "psql", "-X", "-tA", "-F", "\t", "-v",
            "ON_ERROR_STOP=1", "-d", db,
        ],
        sql,
    )
    .await?;
    Ok(out.stdout)
}

pub async fn list_users() -> AgentResult<Json<Vec<RoleRow>>> {
    let sql = "SELECT rolname, rolsuper FROM pg_roles WHERE rolcanlogin ORDER BY rolname";
    let out = psql_query(sql).await?;
    let mut rows = Vec::new();
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let user = parts.next().unwrap_or("").to_string();
        let super_str = parts.next().unwrap_or("").trim();
        if is_reserved_user(&user) {
            continue;
        }
        rows.push(RoleRow {
            user,
            superuser: super_str.eq_ignore_ascii_case("t"),
        });
    }
    Ok(Json(rows))
}

pub async fn list_databases() -> AgentResult<Json<Vec<DatabaseRow>>> {
    let sql = "SELECT d.datname, r.rolname \
               FROM pg_database d \
               JOIN pg_authid r ON r.oid = d.datdba \
               WHERE NOT d.datistemplate \
               ORDER BY d.datname";
    let out = psql_query(sql).await?;
    let mut rows = Vec::new();
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let name = parts.next().unwrap_or("").to_string();
        let owner = parts.next().unwrap_or("").to_string();
        if is_reserved_db(&name) {
            continue;
        }
        rows.push(DatabaseRow { name, owner });
    }
    Ok(Json(rows))
}

pub async fn create_role(Json(req): Json<CreateRole>) -> AgentResult<Json<CreateRoleResp>> {
    validate_ident(&req.user)?;
    if is_reserved_user(&req.user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system role — pick a different name",
            req.user
        )));
    }
    let password = password_or_random(req.password);
    let attrs = if req.superuser {
        "LOGIN SUPERUSER"
    } else {
        "LOGIN"
    };
    let sql = format!(
        "CREATE ROLE \"{}\" {} PASSWORD '{}';",
        req.user,
        attrs,
        escape_string(&password)
    );
    psql_exec(&sql).await?;
    Ok(Json(CreateRoleResp {
        user: req.user,
        initial_password: password,
    }))
}

pub async fn set_role_password(
    Path(user): Path<String>,
    Json(req): Json<SetRolePassword>,
) -> AgentResult<Json<SetRolePasswordResp>> {
    validate_ident(&user)?;
    if is_reserved_user(&user) {
        return Err(AgentError::Invalid(format!(
            "'{user}' is a reserved system role — refusing to change its password"
        )));
    }
    let password = password_or_random(req.password);
    let sql = format!(
        "ALTER ROLE \"{}\" WITH PASSWORD '{}';",
        user,
        escape_string(&password)
    );
    psql_exec(&sql).await?;
    Ok(Json(SetRolePasswordResp { user, password }))
}

pub async fn create_database(
    Json(req): Json<CreateDatabase>,
) -> AgentResult<Json<DatabaseRow>> {
    validate_ident(&req.name)?;
    if is_reserved_db(&req.name) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — pick a different name",
            req.name
        )));
    }

    let owner_clause = if let Some(owner) = req.owner.as_deref() {
        let owner = owner.trim();
        if owner.is_empty() {
            String::new()
        } else {
            validate_ident(owner)?;
            if is_reserved_user(owner) {
                return Err(AgentError::Invalid(format!(
                    "'{owner}' is a reserved system role — refusing to set as owner"
                )));
            }
            format!(" OWNER \"{owner}\"")
        }
    } else {
        String::new()
    };

    let template1_encoding = psql_query(
        "SELECT pg_encoding_to_char(encoding) FROM pg_database WHERE datname = 'template1'",
    )
    .await?;
    let template1_encoding = template1_encoding.trim();
    if template1_encoding != "UTF8" {
        tracing::info!(
            database = %req.name,
            template1_encoding,
            "template1 is not UTF8: creating the database from template0 with locale C.UTF-8"
        );
    }
    psql_exec(&create_database_sql(&req.name, &owner_clause, template1_encoding)).await?;

    let owner = req.owner.unwrap_or_else(|| "postgres".to_string());
    Ok(Json(DatabaseRow {
        name: req.name,
        owner,
    }))
}

fn create_database_sql(name: &str, owner_clause: &str, template1_encoding: &str) -> String {
    let template = if template1_encoding == "UTF8" {
        "TEMPLATE template1"
    } else {
        "LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8' TEMPLATE template0"
    };
    format!("CREATE DATABASE \"{name}\"{owner_clause} ENCODING 'UTF8' {template};")
}

pub async fn update_database(
    Path(name): Path<String>,
    Json(req): Json<UpdateDatabase>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&name)?;
    if is_reserved_db(&name) {
        return Err(AgentError::Invalid(format!(
            "'{name}' is a reserved system database — refusing to modify"
        )));
    }

    let mut sql = String::new();
    let mut target = name.clone();

    if let Some(new_name) = req.new_name.as_deref() {
        let new_name = new_name.trim();
        if !new_name.is_empty() && new_name != name {
            validate_ident(new_name)?;
            if is_reserved_db(new_name) {
                return Err(AgentError::Invalid(format!(
                    "'{new_name}' is a reserved system database — pick a different name"
                )));
            }
            sql.push_str(&format!(
                "ALTER DATABASE \"{name}\" RENAME TO \"{new_name}\";\n"
            ));
            target = new_name.to_string();
        }
    }

    if let Some(owner) = req.owner.as_deref() {
        let owner = owner.trim();
        if !owner.is_empty() {
            validate_ident(owner)?;
            if is_reserved_user(owner) {
                return Err(AgentError::Invalid(format!(
                    "'{owner}' is a reserved system role — refusing to set as owner"
                )));
            }
            sql.push_str(&format!(
                "ALTER DATABASE \"{target}\" OWNER TO \"{owner}\";\n"
            ));
        }
    }

    if !sql.is_empty() {
        psql_exec(&format!("BEGIN;\n{sql}COMMIT;\n")).await?;
    }
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn grant(Json(req): Json<Grant>) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&req.user)?;
    validate_ident(&req.database)?;
    if is_reserved_user(&req.user) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system role — refusing to grant",
            req.user
        )));
    }
    if is_reserved_db(&req.database) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to grant",
            req.database
        )));
    }
    if !is_valid_priv(&req.privileges) {
        return Err(AgentError::Invalid("invalid privileges spec".into()));
    }

    let all = req.privileges == "ALL PRIVILEGES";
    let requested: Vec<&str> = req.privileges.split(',').map(str::trim).collect();
    let table_privs: Vec<&str> = requested
        .iter()
        .copied()
        .filter(|p| matches!(*p, "SELECT" | "INSERT" | "UPDATE" | "DELETE"))
        .collect();
    let mut db_privs: Vec<&str> = requested
        .iter()
        .copied()
        .filter(|p| matches!(*p, "CONNECT" | "TEMPORARY" | "CREATE"))
        .collect();
    if !table_privs.is_empty() && !db_privs.contains(&"CONNECT") {
        db_privs.push("CONNECT");
    }
    let db_grant = if all { "ALL PRIVILEGES".to_string() } else { db_privs.join(", ") };

    let mut sql = String::new();
    if !db_grant.is_empty() {
        sql.push_str(&format!(
            "GRANT {db_grant} ON DATABASE \"{db}\" TO \"{user}\";\n",
            db = req.database,
            user = req.user,
        ));
    }
    sql.push_str(&format!("\\connect \"{}\"\n", req.database));
    sql.push_str(&format!(
        "GRANT {priv} ON SCHEMA public TO \"{user}\";\n",
        priv = if all { "ALL PRIVILEGES" } else { "USAGE" },
        user = req.user,
    ));
    if all {
        sql.push_str(&format!(
            "GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA public TO \"{}\";\n",
            req.user
        ));
        sql.push_str(&format!(
            "GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public TO \"{}\";\n",
            req.user
        ));
        sql.push_str(&default_privileges("ALL", "TABLES", &req.user));
        sql.push_str(&default_privileges("ALL", "SEQUENCES", &req.user));
    } else if !table_privs.is_empty() {
        let t = table_privs.join(", ");
        sql.push_str(&format!(
            "GRANT {t} ON ALL TABLES IN SCHEMA public TO \"{}\";\n",
            req.user
        ));
        sql.push_str(&default_privileges(&t, "TABLES", &req.user));
        if table_privs.contains(&"INSERT") {
            sql.push_str(&format!(
                "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO \"{}\";\n",
                req.user
            ));
            sql.push_str(&default_privileges("USAGE, SELECT", "SEQUENCES", &req.user));
        }
    }
    psql_exec(&sql).await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

fn default_privileges(privs: &str, objects: &str, user: &str) -> String {
    format!(
        "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT {privs} ON {objects} TO \"{user}\";\n\
         SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA public GRANT {privs} ON {objects} TO \"{user}\"', r.rolname) \
         FROM pg_database d JOIN pg_roles r ON r.oid = d.datdba \
         WHERE d.datname = current_database() AND r.rolname NOT IN (current_user, '{user}') \\gexec\n"
    )
}

pub async fn delete_role(Path(user): Path<String>) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&user)?;
    if is_reserved_user(&user) {
        return Err(AgentError::Invalid(format!(
            "'{user}' is a reserved system role — refusing to drop"
        )));
    }
    let exists = psql_query(&format!(
        "SELECT 1 FROM pg_roles WHERE rolname = '{}'",
        escape_string(&user)
    ))
    .await?;
    if exists.trim().is_empty() {
        return Ok(Json(crate::ipc::OkResponse::default()));
    }
    let dbs = psql_query("SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate")
        .await?;
    for db in dbs.lines().map(str::trim).filter(|d| !d.is_empty()) {
        psql_exec_on_db(
            db,
            &format!("REASSIGN OWNED BY \"{user}\" TO postgres;\nDROP OWNED BY \"{user}\";\n"),
        )
        .await?;
    }
    psql_exec(&format!("DROP ROLE IF EXISTS \"{user}\";\n")).await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn delete_database(
    Path(name): Path<String>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&name)?;
    if is_reserved_db(&name) {
        return Err(AgentError::Invalid(format!(
            "'{name}' is a reserved system database — refusing to drop"
        )));
    }
    let sql = format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE);");
    psql_exec(&sql).await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn enable_pgvector(
    Json(req): Json<PgvectorReq>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&req.database)?;
    if is_reserved_db(&req.database) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to modify",
            req.database
        )));
    }
    psql_exec_on_db(&req.database, "CREATE EXTENSION IF NOT EXISTS vector;").await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn disable_pgvector(
    Json(req): Json<PgvectorReq>,
) -> AgentResult<Json<crate::ipc::OkResponse>> {
    validate_ident(&req.database)?;
    if is_reserved_db(&req.database) {
        return Err(AgentError::Invalid(format!(
            "'{}' is a reserved system database — refusing to modify",
            req.database
        )));
    }
    psql_exec_on_db(&req.database, "DROP EXTENSION IF EXISTS vector;").await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

pub async fn pgvector_status() -> AgentResult<Json<PgvectorStatus>> {
    let available = crate::handlers::quick_install::pg_extension_available("vector").await;
    if !available {
        return Ok(Json(PgvectorStatus {
            available: false,
            enabled: Vec::new(),
        }));
    }

    let list_sql = "SELECT d.datname \
                    FROM pg_database d \
                    JOIN pg_authid r ON r.oid = d.datdba \
                    WHERE NOT d.datistemplate \
                    ORDER BY d.datname";
    let out = psql_query(list_sql).await?;
    let mut enabled = Vec::new();
    for line in out.lines() {
        let name = line.trim();
        if name.is_empty() || is_reserved_db(name) {
            continue;
        }
        if let Ok(res) =
            psql_query_on_db(name, "SELECT 1 FROM pg_extension WHERE extname='vector'").await
        {
            if res.lines().any(|l| l.trim() == "1") {
                enabled.push(name.to_string());
            }
        }
    }
    Ok(Json(PgvectorStatus {
        available: true,
        enabled,
    }))
}

fn validate_ident(s: &str) -> AgentResult<()> {
    let re = regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,62}$").unwrap();
    if !re.is_match(s) {
        return Err(AgentError::Invalid(format!("invalid identifier: {s}")));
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
        "CONNECT",
        "TEMPORARY",
        "CREATE",
        "SELECT, INSERT, UPDATE, DELETE",
    ];
    allowed.contains(&s)
}

fn escape_string(s: &str) -> String {
    s.replace('\'', "''")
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
    fn default_privileges_cover_postgres_and_the_database_owner() {
        let sql = default_privileges("USAGE, SELECT", "SEQUENCES", "reporter");
        let mut lines = sql.lines();
        assert_eq!(
            lines.next(),
            Some("ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO \"reporter\";")
        );
        let owner = lines.next().unwrap();
        assert!(owner.starts_with(
            "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO \"reporter\"', r.rolname) FROM pg_database d"
        ));
        assert!(owner.ends_with("r.rolname NOT IN (current_user, 'reporter') \\gexec"));
        assert_eq!(lines.next(), None);
        assert!(sql.ends_with('\n'));
    }

    #[test]
    fn a_database_on_a_non_utf8_cluster_is_made_from_template0() {
        assert_eq!(
            create_database_sql("shop", " OWNER \"app\"", "UTF8"),
            "CREATE DATABASE \"shop\" OWNER \"app\" ENCODING 'UTF8' TEMPLATE template1;"
        );
        let from_template0 =
            "CREATE DATABASE \"shop\" ENCODING 'UTF8' LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8' TEMPLATE template0;";
        assert_eq!(create_database_sql("shop", "", "SQL_ASCII"), from_template0);
        assert_eq!(create_database_sql("shop", "", "LATIN1"), from_template0);
        assert_eq!(create_database_sql("shop", "", ""), from_template0);
    }

    #[test]
    fn an_empty_password_is_replaced_by_a_generated_one() {
        assert_eq!(password_or_random(Some("s3cret".into())), "s3cret");
        assert!(password_or_random(Some(String::new())).len() >= 24);
        assert!(password_or_random(None).len() >= 24);
    }
}
