import { agent, AgentError, type KeyRow, type SystemUserRow } from "@/lib/agent";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import Table from "@/components/Table/Table";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import {
  addSshKeyAction,
  fetchAuthorizedKeysFileAction,
  fetchSshConfigFileAction,
  fetchSshPrivateKeyAction,
  fetchSshPublicKeyAction,
  generateSshKeypairAction,
  removeSshKeyAction,
  saveAuthorizedKeysFileAction,
  saveSshConfigFileAction,
  updateSshPrivateKeyAction,
  updateSshPublicKeyAction,
} from "@/server-actions/ssh";
import GenerateKeypairForm from "./GenerateKeypairForm";
import AddPublicKeyForm, { type SshUserOption } from "./AddPublicKeyForm";
import KeyActionsMenu from "./KeyActionsMenu";
import SshFileButton from "./SshFileButton";
import { requireSession } from "@/lib/auth";

export const dynamic = "force-dynamic";

type UserKeys = { user: SystemUserRow; keys: KeyRow[] | null };

const ROOT_FALLBACK: SystemUserRow = {
  name: "root",
  uid: 0,
  home: "/root",
  shell: "/bin/bash",
  is_human: true,
  sudo: false,
  reserved: true,
};

export default async function SshKeysPage() {
  await requireSession();
  let usersRead = true;
  const users = await agent.system
    .users()
    .then((list) => (list.length > 0 ? list : [ROOT_FALLBACK]))
    .catch((e) => {
      console.error("ssh-keys: agent.system.users() failed:", e);
      usersRead = false;
      return [ROOT_FALLBACK];
    });

  const lists: UserKeys[] = await Promise.all(
    users.map(async (user) => ({
      user,
      keys: await agent.ssh.list(user.name).catch((e) => {
        const serviceAccount = !user.is_human && user.name !== "apps";
        if (serviceAccount && e instanceof AgentError && e.status === 400) return [];
        console.error(`ssh-keys: agent.ssh.list(${user.name}) failed:`, e);
        return null;
      }),
    })),
  );

  const loginShellUsers = users.filter(
    (u) => !u.shell.endsWith("nologin") && !u.shell.endsWith("false"),
  );
  const userOptions: SshUserOption[] = (
    loginShellUsers.length > 0 ? loginShellUsers : users
  ).map((u) => ({
    name: u.name,
    home: u.home,
    shell: u.shell,
    sudo: u.sudo,
  }));

  const isPrimary = (uk: UserKeys) =>
    uk.user.is_human || uk.user.name === "apps" || uk.keys?.length !== 0;
  const primary = lists.filter(isPrimary);
  const secondary = lists.filter((uk) => !isPrimary(uk));

  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>SSH keys</h1>
          <div className={styles.subtitle}>
            Login keys (authorized_keys) and keypairs for any Linux user on this host.
          </div>
        </div>
      </div>

      <div className={styles.section}>
        <h2 className={styles.sectionTitle}>Generate keypair</h2>
        <GenerateKeypairForm
          action={generateSshKeypairAction}
          users={userOptions}
        />
      </div>

      <div className={styles.section}>
        <h2 className={styles.sectionTitle}>Add existing public key</h2>
        <p className={styles.muted} style={{ marginBottom: 12 }}>
          Paste a public key you already have (laptop, hardware key, a
          teammate) and grant it login as the selected user. For a brand-new
          key minted on the server, use Generate keypair above instead.
        </p>
        <AddPublicKeyForm action={addSshKeyAction} users={userOptions} />
      </div>

      {!usersRead && <ReadFailed what="The other accounts on this server" />}

      {primary.map((uk) => (
        <UserKeysSection key={uk.user.name} entry={uk} />
      ))}

      {secondary.length > 0 && (
        <div className={styles.section}>
          <details>
            <summary
              className={styles.muted}
              style={{ cursor: "pointer", fontSize: 13 }}
            >
              Other accounts ({secondary.length}) — service users with no keys
            </summary>
            <div style={{ marginTop: 12, display: "grid", gap: 12 }}>
              {secondary.map((uk) => (
                <UserKeysSection key={uk.user.name} entry={uk} bare />
              ))}
            </div>
          </details>
        </div>
      )}
    </div>
  );
}

function UserKeysSection({
  entry,
  bare = false,
}: {
  entry: UserKeys;
  bare?: boolean;
}) {
  const { user, keys } = entry;
  const inner = (
    <>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 12,
          marginBottom: 12,
          flexWrap: "wrap",
        }}
      >
        <h2 className={styles.sectionTitle} style={{ margin: 0 }}>
          {user.name}
          <span
            className={styles.muted}
            style={{ marginLeft: 8, fontWeight: 400, fontSize: 12 }}
          >
            {user.home}
            {user.sudo ? " · sudo" : ""}
          </span>
        </h2>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <SshFileButton
            user={user.name}
            filePath="~/.ssh/authorized_keys"
            label="View authorized_keys"
            fetchAction={fetchAuthorizedKeysFileAction}
            saveAction={saveAuthorizedKeysFileAction}
          />
          <SshFileButton
            user={user.name}
            filePath="~/.ssh/config"
            label="View config"
            fetchAction={fetchSshConfigFileAction}
            saveAction={saveSshConfigFileAction}
          />
        </div>
      </div>
      {!keys ? (
        <ReadFailed what={`The keys for ${user.name}`} />
      ) : (
        <Table
          scrollX="content"
          columns={[
            { key: "fp", label: "Fingerprint" },
            { key: "type", label: "Type", width: "100px" },
            { key: "comment", label: "Comment" },
            { key: "actions", label: "", width: "60px" },
          ]}
          rows={keys.map((k) => ({
            fp: <span className={styles.code} style={{ whiteSpace: "nowrap" }}>{k.fingerprint}</span>,
            type: <span style={{ whiteSpace: "nowrap" }}>{k.key_type}</span>,
            comment: k.authorized ? (
              <span className={styles.muted} style={{ whiteSpace: "nowrap" }}>{k.comment}</span>
            ) : (
              <span
                style={{ display: "inline-flex", alignItems: "center", gap: 8, whiteSpace: "nowrap" }}
                title={`In ~/.ssh but not in authorized_keys: this server can use it to reach other hosts (a deploy key, for example), but it can't be used to log in as ${user.name}.`}
              >
                <span className={styles.muted}>{k.comment || k.keypair_name}</span>
                <StatusBadge text="can't log in" tone="muted" />
              </span>
            ),
            actions: (
              <div style={{ textAlign: "right" }}>
                <KeyActionsMenu
                  user={user.name}
                  fingerprint={k.fingerprint}
                  keyType={k.key_type}
                  comment={k.comment}
                  keypairName={k.keypair_name}
                  authorized={k.authorized}
                  fetchPublic={fetchSshPublicKeyAction}
                  fetchPrivate={fetchSshPrivateKeyAction}
                  savePublic={updateSshPublicKeyAction}
                  savePrivate={updateSshPrivateKeyAction}
                  deleteAction={removeSshKeyAction}
                />
              </div>
            ),
          }))}
          empty={`No keys for ${user.name}.`}
        />
      )}
    </>
  );

  if (bare) return <div>{inner}</div>;
  return <div className={styles.section}>{inner}</div>;
}
