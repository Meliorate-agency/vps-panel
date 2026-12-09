"use client";

import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import styles from "./TimezonePicker.module.css";

type Zone = {
  name: string;
  offset: string;
  offsetMinutes: number;
  longName: string;
  haystack: string;
  offsetKeys: string[];
};

const FALLBACK_ZONES = [
  "UTC",
  "Europe/Berlin",
  "Europe/London",
  "Europe/Paris",
  "Europe/Madrid",
  "Europe/Rome",
  "Europe/Amsterdam",
  "Europe/Warsaw",
  "Europe/Athens",
  "Europe/Moscow",
  "America/New_York",
  "America/Chicago",
  "America/Denver",
  "America/Los_Angeles",
  "America/Sao_Paulo",
  "America/Toronto",
  "Asia/Tokyo",
  "Asia/Shanghai",
  "Asia/Singapore",
  "Asia/Hong_Kong",
  "Asia/Seoul",
  "Asia/Dubai",
  "Asia/Kolkata",
  "Australia/Sydney",
  "Australia/Melbourne",
  "Pacific/Auckland",
];

function allZoneNames(): string[] {
  let names: string[] = [];
  try {
    names = (
      Intl as unknown as { supportedValuesOf?: (k: string) => string[] }
    ).supportedValuesOf?.("timeZone") ?? [];
  } catch {
    names = [];
  }
  if (names.length === 0) names = FALLBACK_ZONES;
  const set = new Set(names);
  set.delete("UTC");
  return ["UTC", ...Array.from(set).sort()];
}

function normalize(s: string): string {
  return s.toLowerCase().replace(/[_/]+/g, " ");
}

function describe(name: string, at: Date): Zone | null {
  let offset = "";
  let longName = "";
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: name,
      timeZoneName: "longOffset",
    }).formatToParts(at);
    offset = parts.find((p) => p.type === "timeZoneName")?.value ?? "";
  } catch {
    return null;
  }
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: name,
      timeZoneName: "long",
    }).formatToParts(at);
    longName = parts.find((p) => p.type === "timeZoneName")?.value ?? "";
  } catch {
  }
  // "GMT" alone means +00:00; show it the same way as every other row.
  const label = offset === "GMT" || offset === "" ? "UTC+00:00" : offset.replace("GMT", "UTC");
  const m = /([+-])(\d{2}):(\d{2})/.exec(label);
  const offsetMinutes = m
    ? (m[1] === "-" ? -1 : 1) * (Number(m[2]) * 60 + Number(m[3]))
    : 0;
  const haystack = normalize([name, longName].join(" "));
  // Every spelling of the offset an operator might type ("+1", "+01",
  // "+0100", "+01:00"), matched whole so "+1" does not also hit "+10".
  const offsetKeys = m
    ? [
        `${m[1]}${Number(m[2])}${m[3] !== "00" ? `:${m[3]}` : ""}`,
        `${m[1]}${m[2]}${m[3] !== "00" ? `:${m[3]}` : ""}`,
        `${m[1]}${m[2]}${m[3]}`,
        `${m[1]}${m[2]}:${m[3]}`,
      ]
    : [];
  if (offsetMinutes === 0) offsetKeys.push("0", "+0", "-0", "00", "+00", "+00:00");
  return { name, offset: label, offsetMinutes, longName, haystack, offsetKeys };
}

export default function TimezonePicker({
  name,
  value,
  onChange,
}: {
  name: string;
  value: string;
  onChange: (tz: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [zones, setZones] = useState<Zone[] | null>(null);
  const [dropUp, setDropUp] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const listId = useId();

  // Built after mount only: the zone list and offsets come from the
  // browser's Intl data, and computing them during SSR would risk a
  // hydration mismatch with a server on a different ICU version.
  useEffect(() => {
    const now = new Date();
    setZones(
      allZoneNames()
        .map((n) => describe(n, now))
        .filter((z): z is Zone => z !== null),
    );
  }, []);

  const filtered = useMemo(() => {
    if (!zones) return [];
    const terms = normalize(query).split(/\s+/).filter(Boolean);
    if (terms.length === 0) return zones;
    return zones.filter((z) =>
      terms.every((t) => {
        const off = /^(?:utc|gmt)?([+\-\u2212]\d{1,2}(?::?\d{2})?)$/.exec(t);
        if (off) return z.offsetKeys.includes(off[1].replace("\u2212", "-"));
        if (t === "utc" || t === "gmt") return true;
        return z.haystack.includes(t);
      }),
    );
  }, [zones, query]);

  const current = useMemo(
    () =>
      zones
        ? (zones.find((z) => z.name === value) ?? describe(value, new Date()))
        : null,
    [zones, value],
  );

  const openList = () => {
    setQuery("");
    const idx = (zones ?? []).findIndex((z) => z.name === value);
    setActive(idx >= 0 ? idx : 0);
    // Open upward only when the space below can't fit the popup and the
    // space above is bigger, e.g. the setting scrolled near the bottom.
    const r = triggerRef.current?.getBoundingClientRect();
    if (r) {
      const below = window.innerHeight - r.bottom;
      setDropUp(below < 380 && r.top > below);
    }
    setOpen(true);
  };

  const close = (refocus: boolean) => {
    setOpen(false);
    if (refocus) triggerRef.current?.focus();
  };

  const choose = (z: Zone) => {
    onChange(z.name);
    close(true);
  };

  useEffect(() => {
    if (open) searchRef.current?.focus();
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!rootRef.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const el = listRef.current?.querySelector<HTMLElement>(
      `[data-index="${active}"]`,
    );
    el?.scrollIntoView({ block: "nearest" });
  }, [active, open, filtered]);

  const onSearchKey = (e: KeyboardEvent<HTMLInputElement>) => {
    const last = filtered.length - 1;
    switch (e.key) {
      case "ArrowDown":
        e.preventDefault();
        setActive((i) => Math.min(last, i + 1));
        break;
      case "ArrowUp":
        e.preventDefault();
        setActive((i) => Math.max(0, i - 1));
        break;
      case "PageDown":
        e.preventDefault();
        setActive((i) => Math.min(last, i + 10));
        break;
      case "PageUp":
        e.preventDefault();
        setActive((i) => Math.max(0, i - 10));
        break;
      case "Home":
        if (e.ctrlKey) {
          e.preventDefault();
          setActive(0);
        }
        break;
      case "End":
        if (e.ctrlKey) {
          e.preventDefault();
          setActive(last);
        }
        break;
      case "Enter":
        // Never let Enter here submit the surrounding form.
        e.preventDefault();
        if (filtered[active]) choose(filtered[active]);
        break;
      case "Escape":
        e.preventDefault();
        close(true);
        break;
      case "Tab":
        setOpen(false);
        break;
    }
  };

  const onTriggerKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      openList();
    }
  };

  return (
    <div className={styles.root} ref={rootRef}>
      <input type="hidden" name={name} value={value} />
      <button
        type="button"
        ref={triggerRef}
        className={styles.trigger}
        aria-haspopup="listbox"
        aria-label={`Timezone: ${value}`}
        aria-expanded={open}
        onClick={() => (open ? close(false) : openList())}
        onKeyDown={onTriggerKey}
      >
        <span className={styles.triggerName}>{value || "Select a timezone"}</span>
        {current && <span className={styles.offset}>{current.offset}</span>}
        <span className={styles.caret} aria-hidden="true">
          ▾
        </span>
      </button>

      {open && (
        <div className={styles.popover} data-up={dropUp || undefined}>
          <div className={styles.searchWrap}>
            <svg
              className={styles.searchIcon}
              viewBox="0 0 16 16"
              width="13"
              height="13"
              aria-hidden="true"
            >
              <circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" strokeWidth="1.5" />
              <path d="M10.5 10.5 14 14" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
            </svg>
          <input
            ref={searchRef}
            type="text"
            className={styles.search}
            placeholder="Search city or offset…"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActive(0);
            }}
            onKeyDown={onSearchKey}
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={
              filtered[active] ? `${listId}-${active}` : undefined
            }
            autoComplete="off"
            spellCheck={false}
          />
          </div>
          <ul
            id={listId}
            ref={listRef}
            className={styles.list}
            role="listbox"
            aria-label="Timezones"
          >
            {filtered.length === 0 && (
              <li className={styles.empty}>No timezone matches “{query}”.</li>
            )}
            {filtered.map((z, i) => (
              <li
                key={z.name}
                id={`${listId}-${i}`}
                data-index={i}
                role="option"
                aria-selected={z.name === value}
                className={styles.option}
                data-active={i === active || undefined}
                onMouseMove={() => i !== active && setActive(i)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => choose(z)}
              >
                <span className={styles.optionMain}>
                  <span className={styles.optionName}>
                    {z.name.replace(/_/g, " ")}
                  </span>
                  {z.longName && (
                    <span className={styles.optionLong}>{z.longName}</span>
                  )}
                </span>
                <span className={styles.offset}>{z.offset}</span>
              </li>
            ))}
          </ul>
          <div className={styles.footer}>
            {zones ? `${filtered.length} of ${zones.length} timezones` : ""}
          </div>
        </div>
      )}
    </div>
  );
}
