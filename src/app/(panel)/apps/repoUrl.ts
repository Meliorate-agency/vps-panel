export function withoutLogin(url: string): string {
  return url.replace(/^(https?:\/\/)[^/]*@/i, "$1");
}
