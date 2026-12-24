import Link from "next/link";
import { notFound } from "next/navigation";
import { agent } from "@/lib/agent";
import { requireSession } from "@/lib/auth";
import { uploadLimitMb } from "@/lib/uploadLimit";
import { agentErrorMessage } from "@/lib/redirects";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import styles from "@/components/page.module.css";
import FileBrowser from "./FileBrowser";

export const dynamic = "force-dynamic";

export default async function FilesRootPage({
  params,
  searchParams,
}: {
  params: Promise<{ root: string }>;
  searchParams: Promise<{ path?: string }>;
}) {
  const s = await requireSession();
  if (s.role !== "admin") {
    return (
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Files</h1>
          <div className={styles.subtitle}>Only admins can browse the server&apos;s files.</div>
        </div>
      </div>
    );
  }
  const { root: rootId } = await params;
  const sp = await searchParams;
  const path = sp.path ?? "";

  const roots = await agent.files.roots().catch(() => null);
  if (!roots) {
    return (
      <div>
        <Link href="/files" className={styles.backArrow} aria-label="Back to Files">
          ←
        </Link>
        <div className={styles.head}>
          <h1 className={styles.title}>Files</h1>
        </div>
        <ReadFailed what="The folders" />
      </div>
    );
  }
  const root = roots.find((r) => r.id === rootId);
  if (!root) notFound();

  let listing;
  try {
    listing = await agent.files.list(rootId, path);
  } catch (e: unknown) {
    const message = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    return (
      <div>
        <Link href="/files" className={styles.backArrow} aria-label="Back to Files">
          ←
        </Link>
        <div className={styles.head}>
          <div>
            <h1 className={styles.title}>{root.label}</h1>
            <div className={styles.subtitle}>{root.path}</div>
          </div>
        </div>
        <div className={styles.error}>Couldn&apos;t open {path || root.path}: {message}</div>
        {path !== "" && (
          <Link href={`/files/${rootId}`} className={styles.btnGhost}>
            Back to {root.path}
          </Link>
        )}
      </div>
    );
  }

  return <FileBrowser key={path} initial={listing} maxUploadMb={uploadLimitMb()} />;
}
