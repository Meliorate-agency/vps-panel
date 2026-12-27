"use client";

import { useState } from "react";
import styles from "@/components/page.module.css";
import PasswordDialog from "./PasswordDialog";
import local from "./backups.module.css";

export default function PasswordNotice({ offsite, totpRequired }: { offsite: boolean; totpRequired: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <div className={local.buttons}>
      <button type="button" className={styles.btnGhost} onClick={() => setOpen(true)}>
        Show the backup password
      </button>
      {open && <PasswordDialog offsite={offsite} totpRequired={totpRequired} onClose={() => setOpen(false)} />}
    </div>
  );
}
