const SECOND_LEVEL = new Set([
  "ac", "biz", "co", "com", "edu", "gen", "go", "gob", "gov", "info", "int", "ltd", "me",
  "mil", "ne", "net", "nhs", "nom", "or", "org", "plc", "sch",
]);

function registrableLabels(labels: string[]): number {
  const n = labels.length;
  if (n >= 3 && labels[n - 1].length === 2 && SECOND_LEVEL.has(labels[n - 2])) return 3;
  return 2;
}

export function isSubdomainName(domain: string): boolean {
  const labels = domain
    .toLowerCase()
    .split(".")
    .filter((l) => l.length > 0);
  return labels.length > registrableLabels(labels);
}
