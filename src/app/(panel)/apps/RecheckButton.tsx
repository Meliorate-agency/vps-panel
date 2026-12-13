"use client";

import topbarStyles from "@/components/Topbar/Topbar.module.css";

export default function RecheckButton({
  onClick,
  pending,
  error,
  label,
}: {
  onClick: () => void;
  pending: boolean;
  error: string | null;
  label: string;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={pending}
      aria-label={label}
      title={error ? `Check failed: ${error}` : label}
      style={{
        display: "inline-flex",
        alignItems: "center",
        justifyContent: "center",
        width: 24,
        height: 24,
        margin: "-4px 0",
        padding: 0,
        border: 0,
        borderRadius: 6,
        background: "transparent",
        color: error ? "var(--danger, #ff4d6d)" : "var(--text-dim, currentColor)",
        cursor: pending ? "default" : "pointer",
        opacity: pending ? 0.7 : 1,
        flexShrink: 0,
      }}
    >
      <svg
        className={pending ? topbarStyles.spinner : undefined}
        width="13"
        height="13"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2.2"
        strokeLinecap="round"
        strokeLinejoin="round"
        style={{ margin: 0, verticalAlign: "middle" }}
        aria-hidden="true"
      >
        <path d="M21 12a9 9 0 1 1-2.64-6.36" />
        <path d="M21 3v6h-6" />
      </svg>
    </button>
  );
}
