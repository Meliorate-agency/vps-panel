import { config } from "@/lib/config";
import { getServerAddress } from "@/lib/serverAddress";
import { getMcpTokenInfo, listMcpKeys, MAX_KEY_NAME } from "@/lib/mcpToken";
import {
  createMcpKeyAction,
  regenerateMcpKeyAction,
  updateMcpKeyAction,
  deleteMcpKeyAction,
} from "@/server-actions/mcpToken";
import { commandsLimited, DEFAULT_COMMANDS, listMcpCommands, MAX_COMMAND_LENGTH } from "@/lib/mcpCommands";
import {
  addMcpCommandAction,
  editMcpCommandAction,
  removeMcpCommandAction,
  resetMcpCommandsAction,
  setCommandsLimitedAction,
} from "@/server-actions/mcpCommands";
import { listToolsByPage } from "@/lib/mcp/registry";
import type { Tool } from "@/lib/mcp/types";
import styles from "@/components/page.module.css";
import local from "./page.module.css";
import ConnectionInfo from "./ConnectionInfo";
import ToolPreview from "./ToolPreview";
import McpKeysForm from "./McpKeysForm";
import McpCommandsForm from "./McpCommandsForm";
import SettingsTabs from "../settings/SettingsTabs";
import { requireSession } from "@/lib/auth";

export const metadata = { title: "MCP" };
export const dynamic = "force-dynamic";

const LIST_TOOLS = ["apps.add_command", "apps.remove_command"];

type PreviewTool = Omit<Tool, "call">;

export default async function AiAgentPage() {
  await requireSession();
  const resolved = getMcpTokenInfo();
  const token = resolved ? "<YOUR_MCP_TOKEN>" : null;
  const tokenSource = resolved?.source ?? null;
  const address = await getServerAddress().catch(() => ({
    domain: null as string | null,
    ip: null as string | null,
  }));
  const host = address.domain ?? address.ip ?? "<panel-host>";
  const scheme = config.cookieSecure ? "https" : "http";
  const endpoint = `${scheme}://${host}/api/mcp`;

  const groups = listToolsByPage().map((g) => ({
    page: g.page,
    tools: g.tools.map<PreviewTool>(({ call: _call, ...rest }) => rest),
  }));
  const keyGroups = groups.map((g) => ({
    page: g.page,
    tools: g.tools.map((t) => ({ name: t.name, description: t.description, readOnly: t.readOnly === true })),
  }));
  const mcpKeys = listMcpKeys();
  const commands = listMcpCommands();
  const listEditors = mcpKeys
    .filter(
      (k) =>
        k.scope === "full" && LIST_TOOLS.some((t) => !k.disabledTools.includes(t)),
    )
    .map((k) => k.name);
  const totalTools = groups.reduce((acc, g) => acc + g.tools.length, 0);
  const readOnlyTools = groups.reduce((acc, g) => acc + g.tools.filter((t) => t.readOnly).length, 0);

  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>MCP</h1>
          <div className={styles.subtitle}>
            Expose panel operations as agentic tools an external AI client
            (Claude Desktop, Cursor, custom GPTs, …) can call over the
            Model Context Protocol.
          </div>
        </div>
      </div>

      <SettingsTabs
        label="MCP sections"
        tabs={[
          {
            id: "connection",
            label: "Connection",
            content: (
              <ConnectionInfo
                enabled={token !== null}
                endpoint={endpoint}
                token={token}
                tokenSource={tokenSource}
              />
            ),
          },
          {
            id: "keys",
            label: "Keys",
            anchors: ["mcp-keys", "mcp-token"],
            content: (
              <div className={styles.section} id="mcp-keys">
                <h2 className={styles.sectionTitle}>MCP keys</h2>
                <p className={styles.muted} style={{ marginBottom: 10 }}>
                  Bearer tokens external AI clients (Claude Desktop, Cursor, custom
                  GPTs) send to <span className={styles.code}>/api/mcp</span> as{" "}
                  <span className={styles.code}>Authorization: Bearer &lt;token&gt;</span>. Make one
                  key per client, name it, and turn off the tools it should not have: every tool is
                  on for a new key. Only a hash is stored, so a token is shown once, when made. A
                  read-only key can list and check status but change nothing. Calls are rate-limited
                  and each one is in the Audit log with the key name and the caller&apos;s address.
                  The old <span className={styles.code}>MCP_TOKEN</span> env var still works as a
                  fallback while no key exists.
                </p>
                <McpKeysForm
                  keys={mcpKeys}
                  groups={keyGroups}
                  envFallbackAvailable={config.mcpToken !== null}
                  maxNameLength={MAX_KEY_NAME}
                  createAction={createMcpKeyAction}
                  regenerateAction={regenerateMcpKeyAction}
                  updateAction={updateMcpKeyAction}
                  deleteAction={deleteMcpKeyAction}
                />
              </div>
            ),
          },
          {
            id: "commands",
            label: "Commands",
            anchors: ["mcp-commands"],
            content: (
              <div className={styles.section} id="mcp-commands">
                <h2 className={styles.sectionTitle}>Commands</h2>
                <p className={styles.muted}>
                  What AI agents with a full-access key may run in a Node.js app&apos;s folder. Commands
                  run as the apps user, never as root, and get the app&apos;s own variables. To stop one key from running any, turn
                  off <span className={styles.code}>apps.run_command</span> for it under Keys.
                </p>
                {mcpKeys.length > 0 && (
                  <p className={styles.muted} style={{ marginTop: 8, overflowWrap: "anywhere" }}>
                    {listEditors.length > 0 ? (
                      <>
                        Keys that can also change the list over MCP: <strong>{listEditors.join(", ")}</strong>. To
                        stop one, turn off <span className={styles.code}>apps.add_command</span>{" "}
                        and <span className={styles.code}>apps.remove_command</span> for it
                        under <a href="#mcp-keys">Keys</a>.
                      </>
                    ) : (
                      "No key can change the list over MCP."
                    )}
                  </p>
                )}
                <McpCommandsForm
                  limited={commandsLimited()}
                  commands={commands}
                  isDefault={commands.join("\n") === DEFAULT_COMMANDS.join("\n")}
                  maxLength={MAX_COMMAND_LENGTH}
                  limitAction={setCommandsLimitedAction}
                  addAction={addMcpCommandAction}
                  editAction={editMcpCommandAction}
                  removeAction={removeMcpCommandAction}
                  resetAction={resetMcpCommandsAction}
                />
              </div>
            ),
          },
          {
            id: "tools",
            label: "Tools",
            content: (
              <div className={styles.section}>
                <h2 className={styles.sectionTitle}>Exposed tools</h2>
                <div className={local.toolsSummary}>
                  {totalTools} tool{totalTools === 1 ? "" : "s"} across{" "}
                  {groups.length} page{groups.length === 1 ? "" : "s"}. Each MCP key can have any of
                  them turned off under Keys. A read-only key sees at most the {readOnlyTools} tools
                  that list and check status. A full-access key can also get the rest: deploy,
                  rebuild, start, stop and restart apps, run commands (see Commands), edit app env files, open and close firewall
                  ports, change DNS records and mailbox passwords. Apart from taking a command off the
                  approved list, no tool deletes anything or touches SSH keys. Treat a full-access key like a root password.
                </div>
                <ToolPreview groups={groups} />
              </div>
            ),
          },
        ]}
      />
    </div>
  );
}
