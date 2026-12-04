export function originRefusal(headers: Headers): { status: 400 | 403; message: string } | null {
  const origin = headers.get("origin");
  if (!origin) return null;
  let originHost: string;
  try {
    originHost = new URL(origin).host.toLowerCase();
  } catch {
    return { status: 400, message: "invalid origin" };
  }
  const allowed = new Set(
    [
      headers.get("host"),
      headers.get("x-forwarded-host"),
      process.env.PANEL_HOST,
      process.env.PANEL_HOST ? `${process.env.PANEL_HOST}:10000` : null,
      "localhost:10000",
      "127.0.0.1:10000",
    ]
      .filter((h): h is string => !!h)
      .map((h) => h.toLowerCase()),
  );
  if (!allowed.has(originHost)) {
    return { status: 403, message: "origin mismatch" };
  }
  return null;
}
