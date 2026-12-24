import assert from "node:assert/strict";
import nodeModule, { createRequire } from "node:module";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import type { DockerSpec } from "@/lib/agent";

const empty = pathToFileURL(createRequire(path.join(process.cwd(), "package.json")).resolve("next/dist/compiled/server-only/empty.js")).href;
type Resolve = (specifier: string, context: unknown, next: (specifier: string, context: unknown) => unknown) => unknown;
const resolve: Resolve = (specifier, context, next) =>
  specifier === "server-only" ? { url: empty, format: "commonjs", shortCircuit: true } : next(specifier, context);
(nodeModule as unknown as { registerHooks: (hooks: { resolve: Resolve }) => void }).registerHooks({ resolve });

const load = async () => (await import("./appsDocker")).dockerSpecFrom;

const saved: DockerSpec = {
  image: "shop:1",
  build: null,
  container_port: 8080,
  volumes: ["/app/data"],
  memory_mb: 2048,
  cpus: 2,
};
const savedBuild: DockerSpec = {
  ...saved,
  image: "",
  build: { context: "web", dockerfile: "Dockerfile.web", args: [{ key: "MODE", value: "live" }] },
};

test("a new image keeps the folders, port and limits of an existing app", async () => {
  const from = await load();
  assert.deepEqual(from({ image: "shop:2" }, saved), { ...saved, image: "shop:2" });
});

test("only the settings that are given change", async () => {
  const from = await load();
  assert.deepEqual(from({ memory_mb: 0 }, saved), { ...saved, memory_mb: 0 });
  assert.deepEqual(from({ volumes: [] }, saved), { ...saved, volumes: [] });
  assert.deepEqual(from({ dockerfile: "Dockerfile" }, savedBuild), {
    ...savedBuild,
    build: { ...savedBuild.build!, dockerfile: "Dockerfile" },
  });
  assert.deepEqual(from({ cpus: 1 }, savedBuild), { ...savedBuild, cpus: 1 });
});

test("nothing given leaves the saved settings to the agent", async () => {
  const from = await load();
  assert.equal(from({}, saved), undefined);
  assert.equal(from({ repo_url: "https://github.com/a/b.git" }, savedBuild), undefined);
  assert.equal(from({}, null), undefined);
});

test("a new app starts from the defaults", async () => {
  const from = await load();
  assert.deepEqual(from({ image: "shop:1", container_port: 80 }, null), {
    image: "shop:1",
    build: null,
    container_port: 80,
    volumes: [],
    memory_mb: 1024,
    cpus: 1,
  });
  assert.deepEqual(from({ repo_url: "https://github.com/a/b.git" }, null)?.build, {
    context: ".",
    dockerfile: "Dockerfile",
    args: [],
  });
});

test("an app moves between an image and a build with its other settings", async () => {
  const from = await load();
  assert.deepEqual(from({ image: "shop:2" }, savedBuild), { ...saved, image: "shop:2" });
  assert.deepEqual(from({ build_context: "." }, saved), {
    ...saved,
    image: "",
    build: { context: ".", dockerfile: "Dockerfile", args: [] },
  });
});
