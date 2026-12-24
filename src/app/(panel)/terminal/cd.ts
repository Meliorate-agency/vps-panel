export type CdCommand = { target: string } | { error: string };

const NEEDS_FULL_PATH =
  "cd here takes a plain folder path, without variables or wildcards. Type the full path, or pick the folder on the left.";

export function parseCd(command: string): CdCommand | null {
  const m = /^cd(?:\s+([\s\S]*))?$/.exec(command.trim());
  if (!m) return null;
  const text = m[1] ?? "";
  const words: { text: string; quotedStart: boolean }[] = [];
  let word: { text: string; quotedStart: boolean } | null = null;
  let quote: "'" | '"' | null = null;
  let expands = false;

  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quote) {
      if (c === quote) quote = null;
      else if (quote === '"' && c === "\\" && '"\\$`'.includes(text[i + 1] ?? " ")) {
        word!.text += text[++i];
      } else {
        if (quote === '"' && (c === "$" || c === "`")) expands = true;
        word!.text += c;
      }
      continue;
    }
    if (/\s/.test(c)) {
      word = null;
      continue;
    }
    if (";&|".includes(c)) return null;
    if (!word) {
      word = { text: "", quotedStart: c === "'" || c === '"' || c === "\\" };
      words.push(word);
    }
    if (c === "'" || c === '"') quote = c;
    else if (c === "\\") word.text += text[++i] ?? "";
    else {
      if ("$`*?[{<>()".includes(c)) expands = true;
      word.text += c;
    }
  }

  if (quote) return { error: "The closing quote is missing." };
  if (expands) return { error: NEEDS_FULL_PATH };
  if (words[0]?.text === "--") words.shift();
  if (words.length > 1) {
    return { error: "cd takes one folder. Put quotes around a name with spaces." };
  }
  const only = words[0];
  if (!only) return { target: "~" };
  if (only.text === "") return { target: "." };
  if (only.text.startsWith("~")) {
    if (only.quotedStart) return { target: `./${only.text}` };
    if (only.text !== "~" && !only.text.startsWith("~/")) return { error: NEEDS_FULL_PATH };
  }
  return { target: only.text };
}

export function resolveCd(cwd: string, previous: string, target: string): string {
  if (target === "-") return previous;
  const home = target === "~" || target.startsWith("~/");
  const out = home ? ["root"] : target.startsWith("/") ? [] : cwd.split("/").filter(Boolean);
  for (const seg of (home ? target.slice(1) : target).split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") out.pop();
    else out.push(seg);
  }
  return `/${out.join("/")}`;
}
