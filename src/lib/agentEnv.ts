export const AGENT_ENV_PREFIX = "BY_AGENT_";
export const AGENT_ENV_KEY_RE = /^BY_AGENT_[A-Z0-9_]+$/;
export const AGENT_ENV_KEY_MAX = 128;
export const AGENT_ENV_VALUE_MAX = 8192;

export function checkAgentEnvKey(key: string): void {
  if (key.length > AGENT_ENV_KEY_MAX || !AGENT_ENV_KEY_RE.test(key)) {
    throw new Error(
      `invalid name: it must start with ${AGENT_ENV_PREFIX}, then use only A-Z, 0-9 and _ (at most ${AGENT_ENV_KEY_MAX} characters)`,
    );
  }
}

export function checkAgentEnvValue(value: string): void {
  if (Buffer.byteLength(value, "utf8") > AGENT_ENV_VALUE_MAX) {
    throw new Error(`value is too long (at most ${AGENT_ENV_VALUE_MAX} bytes)`);
  }
  if (/[\r\n\0]/.test(value)) {
    throw new Error("value must not contain line breaks or null bytes");
  }
}
