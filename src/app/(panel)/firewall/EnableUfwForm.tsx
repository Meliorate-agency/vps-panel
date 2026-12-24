"use client";

import { useState } from "react";
import styles from "@/components/page.module.css";
import { useFormActionState } from "@/lib/useFormActionState";
import type { EnableUfwResult as Result } from "@/server-actions/firewall";
import { ForceConfirm } from "../settings/mailIpParts";

export default function EnableUfwForm({
  action,
}: {
  action: (prev: Result | null, fd: FormData) => Promise<Result>;
}) {
  const [state, formAction, pending, formRef] = useFormActionState<Result | null>(action, null);
  const [dismissed, setDismissed] = useState<Result | null>(null);
  const failure = state?.ok === false && state !== dismissed ? state : null;
  return (
    <form ref={formRef} action={formAction}>
      {failure?.limitedSsh ? (
        <>
          <ForceConfirm
            message={failure.error}
            busy={pending}
            submitName="keep_ssh_rules"
            forceLabel="Turn it on and keep these rules"
            busyLabel="Turning on..."
            note="Nothing was changed yet. If you log in from another place or your address changes, open SSH for everyone."
            onCancel={() => setDismissed(failure)}
          />
          <button
            type="submit"
            name="open_ssh"
            value="1"
            className={styles.btn}
            style={{ marginTop: 8 }}
            disabled={pending}
          >
            {pending ? "Turning on..." : "Open SSH for everyone and turn it on"}
          </button>
        </>
      ) : (
        <button type="submit" className={styles.btn} disabled={pending}>
          {pending ? "Turning on..." : "Enable UFW"}
        </button>
      )}
      {failure && !failure.limitedSsh && (
        <div role="alert" className={styles.error} style={{ marginTop: 8 }}>
          {failure.error}
        </div>
      )}
    </form>
  );
}
