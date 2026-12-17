"use client";

import { useId, useState } from "react";
import page from "@/components/page.module.css";
import styles from "./SectionTitle.module.css";

type Props = {
  title: React.ReactNode;
  children?: React.ReactNode;
  as?: "h2" | "h3";
  style?: React.CSSProperties;
};

export default function SectionTitle({ title, children, as = "h2", style }: Props) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const Tag = as;
  return (
    <>
      <Tag className={`${page.sectionTitle} ${styles.title}`} style={style}>
        <span>{title}</span>
        {children && (
          <button
            type="button"
            className={`${styles.icon} ${open ? styles.iconOpen : ""}`}
            aria-label={open ? "Hide details" : "Show details"}
            aria-expanded={open}
            aria-controls={id}
            onClick={() => setOpen((v) => !v)}
          >
            <span aria-hidden="true">i</span>
          </button>
        )}
      </Tag>
      {children && open && (
        <div id={id} className={styles.info}>
          {children}
        </div>
      )}
    </>
  );
}
