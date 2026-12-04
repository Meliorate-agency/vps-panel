export function passphraseProblem(p: string): string | null {
  const len = [...p].length;
  if (len < 12) return "At least 12 characters.";
  if (len >= 20) return null;
  const kinds = [/\p{Ll}/u, /\p{Lu}/u, /[0-9]/, /[^\p{L}\p{N}]/u].filter((re) => re.test(p)).length;
  if (kinds < 3) {
    return "Under 20 characters it needs three of: lowercase, uppercase, digits, other characters.";
  }
  return null;
}

export function generatePassphrase(): string {
  const alphabet = "abcdefghijkmnpqrstuvwxyz23456789";
  const bytes = new Uint8Array(30);
  crypto.getRandomValues(bytes);
  const chars = [...bytes].map((b) => alphabet[b % alphabet.length]);
  const groups: string[] = [];
  for (let i = 0; i < chars.length; i += 5) groups.push(chars.slice(i, i + 5).join(""));
  return groups.join("-");
}
