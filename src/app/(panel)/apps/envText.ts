export type EnvVar = { key: string; value: string };

export function envText(env: EnvVar[]): string {
  return env.map((kv) => `${kv.key}=${kv.value}`).join("\n");
}

export function readEnvText(
  text: string,
  what: string,
): { ok: true; env: EnvVar[] } | { ok: false; error: string } {
  const env: EnvVar[] = [];
  const wrong: number[] = [];
  text.split(/\r?\n/).forEach((raw, i) => {
    const line = raw.trim();
    if (!line || line.startsWith("#")) return;
    const at = line.indexOf("=");
    const key = at === -1 ? "" : line.slice(0, at).trim();
    if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) env.push({ key, value: line.slice(at + 1) });
    else wrong.push(i + 1);
  });
  if (wrong.length === 0) return { ok: true, env };
  const shown = wrong.slice(0, 5).join(", ") + (wrong.length > 5 ? " and more" : "");
  return {
    ok: false,
    error:
      `${what}: line ${shown} ${wrong.length === 1 ? "is" : "are"} not NAME=value, so nothing was saved. ` +
      "Write one variable per line. A name holds only letters, digits and _, and does not start with a digit. A value cannot go on to the next line.",
  };
}

export function sameEnvText(a: string, b: string): boolean {
  const left = readEnvText(a, "");
  const right = readEnvText(b, "");
  if (left.ok && right.ok) return envText(left.env) === envText(right.env);
  return a.replace(/\r\n/g, "\n") === b.replace(/\r\n/g, "\n");
}
