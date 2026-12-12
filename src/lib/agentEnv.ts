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

const PROTECTED_NAMES = new Set([
  "PORT", "PATH", "HOME", "SHELL", "ENV", "BASH_ENV", "PROMPT_COMMAND", "SHELLOPTS", "BASHOPTS", "IFS",
  "NODE_OPTIONS", "NODE_PATH", "PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP", "PERL5OPT", "PERL5LIB",
  "PERLLIB", "RUBYOPT", "RUBYLIB", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS",
  "GIT_SSH_COMMAND", "GIT_EXEC_PATH",
]);

export function checkReplaceEnvKey(key: string): void {
  if (key.length > AGENT_ENV_KEY_MAX || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) {
    throw new Error(
      `invalid name: use the exact variable name (letters, digits and _, at most ${AGENT_ENV_KEY_MAX} characters)`,
    );
  }
  const upper = key.toUpperCase();
  if (PROTECTED_NAMES.has(upper) || upper.startsWith("LD_") || upper.startsWith("DYLD_")) {
    throw new Error(`${key} is protected: it controls how programs start and cannot be changed over MCP`);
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
