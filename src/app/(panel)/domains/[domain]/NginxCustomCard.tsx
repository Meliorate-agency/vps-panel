import { agent } from "@/lib/agent";
import { agentErrorMessage } from "@/lib/redirects";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import { saveNginxCustomAction } from "@/server-actions/sites";
import NginxCustomForm from "./NginxCustomForm";

export default async function NginxCustomCard({ domain }: { domain: string }) {
  const current = await agent.nginxCustom
    .get(domain)
    .then((r) => ({ directives: r.directives, error: null as string | null }))
    .catch((e: unknown) => ({ directives: "", error: agentErrorMessage(e) }));
  const inUse = current.directives.trim() !== "";
  return (
    <div className={styles.section}>
      <details open={inUse || current.error !== null}>
        <summary style={{ cursor: "pointer", minHeight: 32 }}>
          <h2 className={styles.sectionTitle} style={{ margin: 0, display: "inline" }}>
            Custom nginx directives
          </h2>
          {inUse && (
            <span style={{ marginLeft: 8 }}>
              <StatusBadge text="in use" tone="ok" />
            </span>
          )}
        </summary>
        <div style={{ marginTop: 12 }}>
          <NginxCustomForm
            key={`${domain}:${current.error === null ? "read" : "unread"}`}
            domain={domain}
            initialDirectives={current.directives}
            readError={current.error}
            action={saveNginxCustomAction.bind(null, domain)}
          />
        </div>
      </details>
    </div>
  );
}
