import { agent } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { config } from "@/lib/config";
import { historyForPath, normalizePath } from "@/lib/terminalHistory";
import styles from "@/components/page.module.css";
import TerminalConsole from "./TerminalConsole";

export const dynamic = "force-dynamic";

const DEFAULT_PATH = "/srv/apps";

export default async function TerminalPage({
  searchParams,
}: {
  searchParams: Promise<{ path?: string }>;
}) {
  const session = await requireAdmin();
  const sp = await searchParams;
  const path = normalizePath(
    sp.path && sp.path.startsWith("/") ? sp.path : DEFAULT_PATH,
  );

  const hostname = config.panelHost || "server";

  const systemUsers = await agent.system.users().catch(() => []);
  const users = [
    "root",
    ...systemUsers
      .filter((u) => u.name !== "root" && (u.is_human || u.name === "apps"))
      .map((u) => u.name),
  ];

  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Terminal</h1>
          <div className={styles.subtitle}>
            Shell commands as root, in the folder you pick on the left. Every command is
            recorded in the audit log.
          </div>
        </div>
      </div>

      <TerminalConsole
        initialPath={path}
        initialHistory={historyForPath(session.userId, path)}
        hostname={hostname}
        users={users}
      />
    </div>
  );
}
