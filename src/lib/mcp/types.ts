import "server-only";

export type Tool = {
  page: string;
  name: string;
  description: string;
  inputSchema: ToolInputSchema;
  call: (args: Record<string, unknown>) => Promise<unknown>;
  readOnly?: boolean;
  annotations?: ToolAnnotations;
};

export type ToolAnnotations = {
  readOnlyHint: boolean;
  destructiveHint: boolean;
  idempotentHint: boolean;
  openWorldHint: boolean;
};

export type ToolInputSchema = {
  type: "object";
  properties: Record<string, ToolProperty>;
  required?: string[];
  additionalProperties?: false;
};

export type ToolProperty = {
  type: "string" | "number" | "integer" | "boolean" | "array" | "object";
  description?: string;
  enum?: readonly (string | number)[];
  items?: ToolProperty | { type: "object"; properties: Record<string, ToolProperty>; required?: string[] };
  properties?: Record<string, ToolProperty>;
  required?: string[];
  default?: unknown;
  minimum?: number;
  maximum?: number;
  sensitive?: boolean;
};

export function requireString(args: Record<string, unknown>, key: string): string {
  const v = args[key];
  if (typeof v !== "string" || v.length === 0) {
    throw new Error(`missing required string argument: ${key}`);
  }
  return v;
}

export function optionalString(args: Record<string, unknown>, key: string): string | undefined {
  const v = args[key];
  if (v === undefined || v === null) return undefined;
  if (typeof v !== "string") {
    throw new Error(`argument ${key} must be a string`);
  }
  return v;
}

export function requireNumber(args: Record<string, unknown>, key: string): number {
  const v = args[key];
  if (typeof v !== "number" || !Number.isFinite(v)) {
    throw new Error(`missing required number argument: ${key}`);
  }
  return v;
}

export function optionalNumber(args: Record<string, unknown>, key: string): number | undefined {
  const v = args[key];
  if (v === undefined || v === null) return undefined;
  if (typeof v !== "number" || !Number.isFinite(v)) {
    throw new Error(`argument ${key} must be a number`);
  }
  return v;
}

export function optionalBoolean(args: Record<string, unknown>, key: string): boolean | undefined {
  const v = args[key];
  if (v === undefined || v === null) return undefined;
  if (typeof v !== "boolean") {
    throw new Error(`argument ${key} must be a boolean`);
  }
  return v;
}
