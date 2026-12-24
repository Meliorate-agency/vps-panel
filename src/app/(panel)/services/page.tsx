import { agent } from "@/lib/agent";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import styles from "@/components/page.module.css";
import ServicesView from "./ServicesView";
import { requireSession } from "@/lib/auth";

export const dynamic = "force-dynamic";

export default async function ServicesPage() {
  await requireSession();
  const services = await agent.services.list().catch(() => null);

  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>System services</h1>
          <div className={styles.subtitle}>Core services this panel depends on.</div>
        </div>
      </div>

      {services ? <ServicesView services={services} /> : <ReadFailed what="The services" />}
    </div>
  );
}
