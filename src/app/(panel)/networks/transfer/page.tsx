import Link from "next/link";
import styles from "@/components/page.module.css";
import { requireAdmin } from "@/lib/auth";
import { TransferError, peerOf } from "@/lib/transfers/flow";
import { checkTransferAction, loadTransferInventoryAction, sendTransferAction } from "@/server-actions/transfers";
import TransferWizard from "./TransferWizard";

export const dynamic = "force-dynamic";

export default async function TransferPage({ searchParams }: { searchParams: Promise<Record<string, string | string[] | undefined>> }) {
  await requireAdmin();
  const sp = await searchParams;
  const networkId = typeof sp.network === "string" ? sp.network : "";
  const to = typeof sp.to === "string" ? sp.to : "";
  let problem: string | null = null;
  let name = "";
  try {
    const { member } = peerOf(networkId, to);
    name = member.live_name || member.name;
  } catch (e) {
    problem = e instanceof TransferError ? e.message : "that server is not in your networks";
  }
  return (
    <>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>{name ? `Transfer to ${name}` : "Transfer"}</h1>
          <div className={styles.subtitle}>
            Pick what to copy from this server. {name || "The other server"} checks every item first, then gets a
            request that someone has to accept there before anything is installed.
          </div>
        </div>
      </div>
      {problem ? (
        <>
          <div className={styles.error}>{problem}</div>
          <Link className={styles.btnGhost} href="/networks">
            Back to My Networks
          </Link>
        </>
      ) : (
        <TransferWizard
          networkId={networkId}
          to={to}
          load={loadTransferInventoryAction}
          check={checkTransferAction}
          send={sendTransferAction}
        />
      )}
    </>
  );
}
