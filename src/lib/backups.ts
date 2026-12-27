import type { BackupEvery } from "./agent";

export const EVERY_OPTIONS: { value: BackupEvery; label: string }[] = [
  { value: "6h", label: "Every 6 hours" },
  { value: "12h", label: "Every 12 hours" },
  { value: "day", label: "Every day" },
  { value: "week", label: "Every week" },
];

export const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

export const KEEP_MIN = 3;
export const KEEP_MAX = 365;

const STEP_HOURS: Record<BackupEvery, number> = { "6h": 6, "12h": 12, day: 24, week: 24 };

export function runTimes(every: BackupEvery, time: string): string[] {
  const m = /^(\d\d):(\d\d)$/.exec(time);
  if (!m) return [];
  const step = STEP_HOURS[every];
  return Array.from({ length: 24 / step }, (_, n) => `${String((Number(m[1]) + n * step) % 24).padStart(2, "0")}:${m[2]}`).sort();
}

export function plainError(message: string): string {
  const text = message.replace(/^(conflict|invalid input|not found): /, "").trim();
  if (!text) return "That did not work. Try again in a moment.";
  const sentence = text[0].toUpperCase() + text.slice(1);
  return /[.!?]$/.test(sentence) ? sentence : `${sentence}.`;
}

export function bytes(n: number): string {
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return i === 0 ? `${n} B` : `${v.toFixed(1)} ${units[i]}`;
}

export function when(iso: string, timeZone: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return new Intl.DateTimeFormat("en-GB", {
    timeZone,
    weekday: "short",
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  }).format(d);
}

export function restoreCommands(repository: string, region: string): string {
  return [
    `export RESTIC_REPOSITORY='${repository}'`,
    "export RESTIC_PASSWORD='the backup password'",
    "export AWS_ACCESS_KEY_ID='the access key'",
    "export AWS_SECRET_ACCESS_KEY='the secret key'",
    ...(region ? [`export AWS_DEFAULT_REGION='${region}'`] : []),
    "restic snapshots",
    "restic restore latest --target ./restored",
  ].join("\n");
}
