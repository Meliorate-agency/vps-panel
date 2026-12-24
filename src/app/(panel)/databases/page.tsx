import { agent } from "@/lib/agent";
import Table from "@/components/Table/Table";
import QuickInstallStrip from "@/components/QuickInstallStrip/QuickInstallStrip";
import ServiceIcon from "@/components/ServiceIcon/ServiceIcon";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import { getServerAddress } from "@/lib/serverAddress";
import { uploadLimitMb } from "@/lib/uploadLimit";
import styles from "@/components/page.module.css";
import {
  createDatabaseAction,
  createDbUserAction,
  deleteDatabaseAction,
  deleteDbUserAction,
  grantAction,
  importSqlDumpAction,
  prepareSqlImportAction,
  revokeDbGrantAction,
  setDbUserPasswordAction,
} from "@/server-actions/databases";
import {
  quickInstallAction,
  setBindAction,
  getRoundcubeSettingsAction,
  updateRoundcubeSettingsAction,
  getN8nSettingsAction,
  updateN8nSettingsAction,
  getPhpMyAdminSettingsAction,
  updatePhpMyAdminSettingsAction,
} from "@/server-actions/quickInstall";
import {
  createPgDatabaseAction,
  createPgRoleAction,
  deletePgDatabaseAction,
  deletePgRoleAction,
  disablePgvectorAction,
  enablePgvectorAction,
  pgGrantAction,
  setPgRolePasswordAction,
  updatePgDatabaseAction,
} from "@/server-actions/postgres";
import CreateDbForm from "./CreateDbForm";
import CreateUserForm from "./CreateUserForm";
import GrantForm from "./GrantForm";
import ImportSqlForm from "./ImportSqlForm";
import GrantedUsers from "./GrantedUsers";
import CreatePgDbForm from "./CreatePgDbForm";
import CreatePgUserForm from "./CreatePgUserForm";
import PgGrantForm from "./PgGrantForm";
import PgDbEditButton from "./PgDbEditButton";
import PgVectorButton from "./PgVectorButton";
import ChangePasswordButton from "./ChangePasswordButton";
import ConfirmDeleteButton from "@/components/ConfirmDeleteButton/ConfirmDeleteButton";
import { requireSession } from "@/lib/auth";

export const dynamic = "force-dynamic";

const DB_GUI_SLUGS = [
  "mariadb",
  "phpmyadmin",
  "postgresql",
  "pgadmin",
  "pgvector",
] as const;

export default async function DatabasesPage() {
  await requireSession();
  const [userList, dbList, recipeList, addr] = await Promise.all([
    agent.databases.listUsers().catch(() => null),
    agent.databases.listDatabases().catch(() => null),
    agent.quickInstall.list().catch(() => null),
    getServerAddress(),
  ]);
  const users = userList ?? [];
  const dbs = dbList ?? [];
  const recipes = recipeList ?? [];
  const serverAddress = addr.domain ?? addr.ip ?? null;
  const mariadb = recipes.find((r) => r.slug === "mariadb");
  const postgres = recipes.find((r) => r.slug === "postgresql");
  const pgadmin = recipes.find((r) => r.slug === "pgadmin");
  const dbRecipes = recipes.filter(
    (r) =>
      (DB_GUI_SLUGS as readonly string[]).includes(r.slug) &&
      (r.slug !== "pgvector" || (postgres?.installed ?? false)),
  );

  const [pgRoleList, pgDbList, pgvector] = postgres?.installed
    ? await Promise.all([
        agent.postgres.listUsers().catch(() => null),
        agent.postgres.listDatabases().catch(() => null),
        agent.postgres
          .pgvectorStatus()
          .catch(() => ({ available: false, enabled: [] as string[] })),
      ])
    : [[], [], { available: false, enabled: [] as string[] }];
  const pgRoles = pgRoleList ?? [];
  const pgDbs = pgDbList ?? [];

  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Databases</h1>
          <div className={styles.subtitle}>
            Two engines, two clearly-separated sections below. Every form
            in <strong>MariaDB</strong> talks to the local MariaDB socket;
            <strong> PostgreSQL</strong> runs against the local cluster via
            <code className={styles.code}> psql</code> (peer auth) — create,
            edit, and drop databases and roles right here.
          </div>
        </div>
      </div>

      {!recipeList && (
        <div style={{ marginTop: 12, marginBottom: 24 }}>
          <ReadFailed what="The database engines" />
        </div>
      )}

      {dbRecipes.length > 0 && (
        <div style={{ marginTop: 12, marginBottom: 24 }}>
          <QuickInstallStrip
            recipes={dbRecipes}
            serverAddress={serverAddress}
            heading="Database engines & GUIs"
            hint="MariaDB / PostgreSQL servers plus phpMyAdmin and pgAdmin web UIs. To log in from phpMyAdmin, create a MariaDB user with Host = % below."
            installAction={quickInstallAction}
            bindAction={setBindAction}
            getRoundcubeSettings={getRoundcubeSettingsAction}
            updateRoundcubeSettings={updateRoundcubeSettingsAction}
            getN8nSettings={getN8nSettingsAction}
            updateN8nSettings={updateN8nSettingsAction}
            getPhpMyAdminSettings={getPhpMyAdminSettingsAction}
            updatePhpMyAdminSettings={updatePhpMyAdminSettingsAction}
          />
        </div>
      )}

      <EngineHeader
        slug="mariadb"
        name="MariaDB"
        installed={recipeList ? (mariadb?.installed ?? false) : null}
        description="User and database management on the local MariaDB instance. All actions run as root@localhost via the mysql socket."
      />

      <div
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 360px), 1fr))",
          gap: 16,
          alignItems: "stretch",
          marginBottom: 18,
        }}
      >
        <div className={styles.section} style={{ marginBottom: 0 }}>
          <h2 className={styles.sectionTitle}>Create MariaDB database</h2>
          <CreateDbForm action={createDatabaseAction} />
        </div>

        <div className={styles.section} style={{ marginBottom: 0 }}>
          <h2 className={styles.sectionTitle}>Import SQL dump</h2>
          <ImportSqlForm
            dbs={dbs}
            maxUploadMb={uploadLimitMb()}
            prepareAction={prepareSqlImportAction}
            importAction={importSqlDumpAction}
          />
        </div>
      </div>

      {dbList ? (
        <Table
          columns={[
            { key: "name", label: "MariaDB database" },
            { key: "users", label: "Granted users" },
            { key: "actions", label: "", width: "100px" },
          ]}
          rowKey={(_row, i) => dbs[i].name}
          rows={dbs.map((d) => ({
            name: <span className={styles.code}>{d.name}</span>,
            users: (
              <GrantedUsers
                database={d.name}
                users={d.users}
                revokeAction={revokeDbGrantAction}
              />
            ),
            actions: (
              <ConfirmDeleteButton
                action={deleteDatabaseAction.bind(null, d.name)}
                buttonLabel="Drop"
                confirmLabel="Drop database"
                title={`Drop MariaDB database ${d.name}?`}
                body={
                  <p>
                    This permanently deletes the database{" "}
                    <span className={styles.code}>{d.name}</span> and{" "}
                    <strong>all tables and data inside it</strong>. The grants
                    users have on it are removed too, so a database created later
                    under the same name starts with none. This cannot be undone.
                  </p>
                }
              />
            ),
          }))}
          empty="No MariaDB databases yet."
        />
      ) : (
        <ReadFailed what="The MariaDB databases" />
      )}

      <div className={styles.section} style={{ marginTop: 18 }}>
        <h2 className={styles.sectionTitle}>Create MariaDB user</h2>
        <CreateUserForm action={createDbUserAction} />
      </div>

      {userList ? (
        <Table
          columns={[
            { key: "user", label: "MariaDB user" },
            { key: "host", label: "Host" },
            { key: "actions", label: "", width: "200px" },
          ]}
          rowKey={(_row, i) => `${users[i].user}@${users[i].host}`}
          rows={users.map((u) => ({
            user: <span className={styles.code}>{u.user}</span>,
            host: u.host,
            actions: (
              <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
                <ChangePasswordButton
                  identity={`${u.user}@${u.host}`}
                  action={setDbUserPasswordAction.bind(null, u.user, u.host)}
                />
                <ConfirmDeleteButton
                  action={deleteDbUserAction.bind(null, u.user, u.host)}
                  buttonLabel="Drop"
                  confirmLabel="Drop user"
                  title={`Drop MariaDB user ${u.user}@${u.host}?`}
                  body={
                    <p>
                      This permanently removes the user{" "}
                      <span className={styles.code}>{u.user}</span> and all its
                      grants. Apps connecting as this user will stop
                      authenticating. This cannot be undone.
                    </p>
                  }
                />
              </div>
            ),
          }))}
          empty="No MariaDB users yet."
        />
      ) : (
        <ReadFailed what="The MariaDB users" />
      )}

      <div className={styles.section} style={{ marginTop: 18 }}>
        <h2 className={styles.sectionTitle}>Grant MariaDB privileges</h2>
        <GrantForm action={grantAction} users={users} databases={dbs} />
      </div>

      <EngineHeader
        slug="postgresql"
        name="PostgreSQL"
        installed={recipeList ? (postgres?.installed ?? false) : null}
        description="Role and database management on the local PostgreSQL instance. The agent runs psql as the postgres unix user via peer auth — no password needed."
      />

      {postgres?.installed ? (
        <>
          <div className={styles.section}>
            <h2 className={styles.sectionTitle}>Create Postgres database</h2>
            <CreatePgDbForm action={createPgDatabaseAction} roles={pgRoles} />
          </div>

          {pgDbList ? (
            <Table
              scrollX
              columns={[
                { key: "name", label: "Postgres database" },
                { key: "owner", label: "Owner" },
                { key: "pgvector", label: "pgvector", width: "150px" },
                { key: "actions", label: "", width: "160px" },
              ]}
              rowKey={(_row, i) => pgDbs[i].name}
              rows={pgDbs.map((d) => ({
                name: <span className={styles.code}>{d.name}</span>,
                owner: <span className={styles.code}>{d.owner}</span>,
                pgvector: (
                  <PgVectorButton
                    database={d.name}
                    enabled={pgvector.enabled.includes(d.name)}
                    available={pgvector.available}
                    enableAction={enablePgvectorAction}
                    disableAction={disablePgvectorAction}
                  />
                ),
                actions: (
                  <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
                    <PgDbEditButton
                      db={d}
                      roles={pgRoles.map((r) => r.user)}
                      action={updatePgDatabaseAction}
                    />
                    <ConfirmDeleteButton
                      action={deletePgDatabaseAction.bind(null, d.name)}
                      buttonLabel="Drop"
                      confirmLabel="Drop database"
                      title={`Drop Postgres database ${d.name}?`}
                      body={
                        <p>
                          This permanently deletes the database{" "}
                          <span className={styles.code}>{d.name}</span> and{" "}
                          <strong>all tables and data inside it</strong>. Active
                          connections are terminated. This cannot be undone.
                        </p>
                      }
                    />
                  </div>
                ),
              }))}
              empty="No Postgres databases yet."
            />
          ) : (
            <ReadFailed what="The Postgres databases" />
          )}

          <div className={styles.section} style={{ marginTop: 18 }}>
            <h2 className={styles.sectionTitle}>Create Postgres role</h2>
            <CreatePgUserForm action={createPgRoleAction} />
          </div>

          {pgRoleList ? (
            <Table
              scrollX
              columns={[
                { key: "user", label: "Postgres role" },
                { key: "flags", label: "Flags" },
                { key: "actions", label: "", width: "200px" },
              ]}
              rowKey={(_row, i) => pgRoles[i].user}
              rows={pgRoles.map((r) => ({
                user: <span className={styles.code}>{r.user}</span>,
                flags: r.superuser ? (
                  <StatusBadge text="superuser" tone="warn" />
                ) : (
                  <span className={styles.muted}>-</span>
                ),
                actions: (
                  <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
                    <ChangePasswordButton
                      identity={r.user}
                      action={setPgRolePasswordAction.bind(null, r.user)}
                    />
                    <ConfirmDeleteButton
                      action={deletePgRoleAction.bind(null, r.user)}
                      buttonLabel="Drop"
                      confirmLabel="Drop role"
                      title={`Drop Postgres role ${r.user}?`}
                      body={
                        <p>
                          This removes the role{" "}
                          <span className={styles.code}>{r.user}</span>. Objects it
                          owns are reassigned to{" "}
                          <span className={styles.code}>postgres</span> first so the
                          drop can proceed. This cannot be undone.
                        </p>
                      }
                    />
                  </div>
                ),
              }))}
              empty="No Postgres roles yet."
            />
          ) : (
            <ReadFailed what="The Postgres roles" />
          )}

          <div className={styles.section} style={{ marginTop: 18 }}>
            <h2 className={styles.sectionTitle}>Grant Postgres privileges</h2>
            <PgGrantForm
              action={pgGrantAction}
              roles={pgRoles}
              databases={pgDbs}
            />
          </div>
        </>
      ) : recipeList ? (
        <div className={styles.section}>
          <div className={styles.muted}>
            PostgreSQL is not installed on this server. Install it from the
            strip above to enable role and database management here.
          </div>
        </div>
      ) : null}

      {pgadmin?.installed && (
        <div className={styles.section}>
          <div
            style={{
              padding: "10px 14px",
              background: "rgba(255, 196, 0, 0.08)",
              border: "1px solid rgba(255, 196, 0, 0.32)",
              borderRadius: 8,
              fontSize: 13,
              lineHeight: 1.5,
            }}
          >
            <strong>pgAdmin first-login credentials</strong>
            <div style={{ marginTop: 6 }}>
              Email{" "}
              <code className={styles.code}>admin@example.com</code>. The
              password was generated when pgAdmin was installed: it is in the
              log of the install task (Tasks,{" "}
              <code className={styles.code}>quick-install:pgadmin</code>) and,
              on the server, in the output of{" "}
              <code className={styles.code}>
                docker inspect pgadmin | grep PGADMIN_DEFAULT_PASSWORD
              </code>
              . A pgAdmin installed by an earlier version of the panel has the
              password <code className={styles.code}>changeme</code> until it
              is changed.{" "}
              <strong>Change the password</strong> from the pgAdmin top-right
              user menu &rarr; <em>Change Password</em>. The{" "}
              <code className={styles.code}>pgadmin_data</code> Docker volume
              persists the new password across restarts.
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function EngineHeader({
  slug,
  name,
  installed,
  description,
}: {
  slug: string;
  name: string;
  installed: boolean | null;
  description: string;
}) {
  return (
    <div
      style={{
        marginTop: 28,
        marginBottom: 14,
        paddingBottom: 10,
        borderBottom: "1px solid var(--border)",
      }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "center",
          gap: 12,
          marginBottom: 4,
          flexWrap: "wrap",
        }}
      >
        <ServiceIcon slug={slug} size={24} />
        <h2
          style={{
            margin: 0,
            fontSize: 18,
            fontWeight: 600,
            letterSpacing: "-0.01em",
          }}
        >
          {name}
        </h2>
        {installed !== null && (
          <StatusBadge
            text={installed ? "installed" : "not installed"}
            tone={installed ? "ok" : "muted"}
          />
        )}
      </div>
      <div className={styles.muted} style={{ fontSize: 12, marginLeft: 36 }}>
        {description}
      </div>
    </div>
  );
}
