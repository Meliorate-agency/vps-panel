export type SslTaskResult =
  | { ok: true; taskId: string | null; message?: string }
  | { ok: false; error: string };
