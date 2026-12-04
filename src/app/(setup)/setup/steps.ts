export const SETUP_STEPS = [
  "welcome",
  "acme",
  "hostname",
  "services",
  "nameservers",
  "security",
  "apps",
  "password",
] as const;

export type SetupStep = (typeof SETUP_STEPS)[number];
