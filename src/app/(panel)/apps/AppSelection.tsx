"use client";

import { createContext, useContext, useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import pageStyles from "@/components/page.module.css";
import { updateSelectedAppsAction } from "@/server-actions/apps";
import styles from "./AppSelection.module.css";

type Selection = {
  order: string[];
  toggle: (name: string) => void;
  clear: () => void;
};

const SelectionContext = createContext<Selection | null>(null);

export function AppSelectionProvider({ children }: { children: React.ReactNode }) {
  const [order, setOrder] = useState<string[]>([]);
  const toggle = (name: string) =>
    setOrder((prev) => (prev.includes(name) ? prev.filter((n) => n !== name) : [...prev, name]));
  const clear = () => setOrder([]);
  return <SelectionContext.Provider value={{ order, toggle, clear }}>{children}</SelectionContext.Provider>;
}

export function SelectAppBox({ appName }: { appName: string }) {
  const sel = useContext(SelectionContext);
  if (!sel) return null;
  const pos = sel.order.indexOf(appName);
  const selected = pos >= 0;
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={selected}
      aria-label={selected ? `${appName}: number ${pos + 1} in the update order` : `Select ${appName} for update`}
      title={selected ? `Number ${pos + 1} in the update order. Click to take it out.` : `Select ${appName} for update`}
      className={`${styles.box} ${selected ? styles.boxOn : ""}`}
      onClick={() => sel.toggle(appName)}
    >
      {selected ? pos + 1 : ""}
    </button>
  );
}

export function UpdateSelectedButton({ validNames, running }: { validNames: string[]; running: boolean }) {
  const sel = useContext(SelectionContext);
  const router = useRouter();
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pending, startTransition] = useTransition();
  if (!sel) return null;
  const names = sel.order.filter((n) => validNames.includes(n));
  if (names.length === 0) return null;

  const start = () => {
    setError(null);
    startTransition(async () => {
      const res = await updateSelectedAppsAction(names);
      if (!res.ok) {
        setError(res.error);
        return;
      }
      setOpen(false);
      sel.clear();
      router.refresh();
    });
  };

  return (
    <>
      <button
        type="button"
        className={pageStyles.btnGhost}
        onClick={() => {
          setError(null);
          setOpen(true);
        }}
        title="Check the selected apps in the order you picked them and update the ones with something new"
      >
        Update selected ({names.length})
      </button>
      <button type="button" className={pageStyles.btnGhost} onClick={sel.clear} title="Clear the selection">
        Clear
      </button>
      <ConfirmDialog
        open={open}
        title={`Update ${names.length} selected ${names.length === 1 ? "app" : "apps"}?`}
        confirmLabel="Update selected"
        pending={pending}
        onConfirm={start}
        onCancel={() => setOpen(false)}
      >
        <p style={{ margin: "0 0 8px" }}>
          The panel checks each app for something new and updates the ones that have it, one at a time, in this order:
        </p>
        <ol className={styles.list}>
          {names.map((n) => (
            <li key={n}>
              <strong>{n}</strong>
            </li>
          ))}
        </ol>
        <p className={pageStyles.muted} style={{ margin: 0 }}>
          {running
            ? "An update queue is already running: these apps join the end of it. "
            : ""}
          One whose new version fails to build or does not come up is put back on its previous build, and the queue goes
          on with the next app. You can stop the queue after the app in progress.
        </p>
        {error && (
          <div className={pageStyles.error} style={{ marginTop: 10 }}>
            {error}
          </div>
        )}
      </ConfirmDialog>
    </>
  );
}
