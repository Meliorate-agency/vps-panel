"use client";

import { useEffect, useRef, useState } from "react";
import styles from "./settings.module.css";

export type SettingsTab = {
  id: string;
  label: string;
  anchors?: string[];
  content: React.ReactNode;
};

export default function SettingsTabs({
  tabs,
  label = "Settings sections",
}: {
  tabs: SettingsTab[];
  label?: string;
}) {
  const [active, setActive] = useState(tabs[0]?.id ?? "");
  const fromUrl = useRef(false);

  useEffect(() => {
    if (fromUrl.current) return;
    fromUrl.current = true;
    const url = new URL(window.location.href);
    const hash = url.hash.replace(/^#/, "");
    const byHash = hash ? tabs.find((t) => t.anchors?.includes(hash)) : undefined;
    const byParam = tabs.find((t) => t.id === url.searchParams.get("tab"));
    const next = byHash ?? byParam;
    if (!next) return;
    setActive(next.id);
    if (byHash) {
      requestAnimationFrame(() =>
        document.getElementById(hash)?.scrollIntoView({ block: "start", behavior: "smooth" }),
      );
    }
  }, [tabs]);

  useEffect(() => {
    const onHash = () => {
      const hash = window.location.hash.replace(/^#/, "");
      const tab = hash ? tabs.find((t) => t.anchors?.includes(hash)) : undefined;
      if (!tab) return;
      setActive(tab.id);
      requestAnimationFrame(() =>
        document.getElementById(hash)?.scrollIntoView({ block: "start", behavior: "smooth" }),
      );
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, [tabs]);

  const select = (id: string) => {
    setActive(id);
    const url = new URL(window.location.href);
    url.searchParams.set("tab", id);
    url.hash = "";
    window.history.replaceState(null, "", url.toString());
  };

  const current = tabs.find((t) => t.id === active) ?? tabs[0];
  if (!current) return null;

  return (
    <>
      <div className={styles.tabs} role="tablist" aria-label={label}>
        {tabs.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            aria-selected={t.id === current.id}
            className={`${styles.tab} ${t.id === current.id ? styles.tabActive : ""}`}
            onClick={() => select(t.id)}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div role="tabpanel">{current.content}</div>
    </>
  );
}
