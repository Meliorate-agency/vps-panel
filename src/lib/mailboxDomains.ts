import { db } from "@/lib/db";

export function mailboxDomains(): string[] {
  const names = (
    db()
      .prepare(`
        SELECT lower(domain) AS name FROM sites
        UNION
        SELECT lower(name) FROM domains
        ORDER BY name ASC
      `)
      .all() as { name: string }[]
  ).map((r) => r.name);
  const known = new Set(names);
  return names.filter((name) => {
    const labels = name.split(".");
    for (let i = 1; i < labels.length; i++) {
      if (known.has(labels.slice(i).join("."))) return false;
    }
    return true;
  });
}
