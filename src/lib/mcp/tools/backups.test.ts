import assert from "node:assert/strict";
import nodeModule, { createRequire } from "node:module";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const empty = pathToFileURL(createRequire(path.join(process.cwd(), "package.json")).resolve("next/dist/compiled/server-only/empty.js")).href;
type Resolve = (specifier: string, context: unknown, next: (specifier: string, context: unknown) => unknown) => unknown;
const resolve: Resolve = (specifier, context, next) =>
  specifier === "server-only" ? { url: empty, format: "commonjs", shortCircuit: true } : next(specifier, context);
(nodeModule as unknown as { registerHooks: (hooks: { resolve: Resolve }) => void }).registerHooks({ resolve });

const load = async () => {
  process.env.JWT_SECRET ??= "x".repeat(40);
  process.env.AGENT_TOKEN ??= "x".repeat(40);
  return import("./backups");
};

test("an agent changes only what it names, in the panel's own values", async () => {
  const { scheduleChange } = await load();
  assert.deepEqual(scheduleChange({ enabled: true }), { enabled: true });
  assert.deepEqual(scheduleChange({ every: "week", weekday: "Sunday", time: "04:30" }), { every: "week", weekday: 6, time: "04:30" });
  assert.throws(() => scheduleChange({ every: "hour" }), /6h, 12h, day, week/);
  assert.throws(() => scheduleChange({ weekday: "someday" }), /monday/);
});

test("how many backups are kept and the copy outside the server are not open to agents", async () => {
  const { TOOLS, scheduleChange } = await load();
  assert.deepEqual(scheduleChange({ keep: 3, offsite: false, password: "x" }), {});
  const tool = TOOLS.find((t) => t.name === "backups.set_schedule");
  assert.deepEqual(Object.keys((tool!.inputSchema as { properties: object }).properties), ["enabled", "every", "time", "weekday"]);
});
