import Link from "next/link";
import { agent } from "@/lib/agent";
import { requireSession } from "@/lib/auth";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import styles from "@/components/page.module.css";
import TrashTable from "./TrashTable";

export const dynamic = "force-dynamic";

export default async function TrashPage() {
  const s = await requireSession();
  if (s.role !== "admin") {
    return (
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Trash</h1>
          <div className={styles.subtitle}>Only admins can browse the server&apos;s files.</div>
        </div>
      </div>
    );
  }
  const rows = await agent.files.listTrash().catch((e) => {
    console.error("trash: agent.files.listTrash() failed:", e);
    return null;
  });

  return (
    <div>
      <Link href="/files" className={styles.backArrow} aria-label="Back to Files">
        ←
      </Link>

      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Trash</h1>
          <div className={styles.subtitle}>
            Items deleted from Files. Purged automatically 30 days after deletion.
          </div>
        </div>
      </div>

      {rows ? <TrashTable rows={rows} /> : <ReadFailed what="The deleted files" />}
    </div>
  );
}
