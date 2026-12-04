import "server-only";
import { getSettingNumber } from "./settings";

export const UPLOAD_LIMIT_KEY = "files.max_upload_mb";
export const UPLOAD_LIMIT_DEFAULT_MB = 100;
export const UPLOAD_LIMIT_MAX_MB = 5 * 1024;

export function uploadLimitMb(): number {
  const mb = Math.floor(getSettingNumber(UPLOAD_LIMIT_KEY, UPLOAD_LIMIT_DEFAULT_MB));
  return Math.min(Math.max(mb, 1), UPLOAD_LIMIT_MAX_MB);
}
