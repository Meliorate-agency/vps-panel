import type { DockerSpec } from "@/lib/agent";
import { optionalNumber, optionalString } from "../types";

function buildArgs(args: Record<string, unknown>): { key: string; value: string }[] | undefined {
  return Array.isArray(args.build_args)
    ? (args.build_args as { key: string; value: string }[]).filter(
        (e) => typeof e?.key === "string" && typeof e?.value === "string",
      )
    : undefined;
}

export function givesBuild(args: Record<string, unknown>): boolean {
  return (
    optionalString(args, "build_context") !== undefined ||
    optionalString(args, "dockerfile") !== undefined ||
    buildArgs(args) !== undefined
  );
}

export function dockerSpecFrom(
  args: Record<string, unknown>,
  saved: DockerSpec | null,
): DockerSpec | undefined {
  const image = optionalString(args, "image");
  const port = optionalNumber(args, "container_port");
  const memory = optionalNumber(args, "memory_mb");
  const cpus = optionalNumber(args, "cpus");
  const volumes = Array.isArray(args.volumes)
    ? (args.volumes as unknown[]).filter((v): v is string => typeof v === "string")
    : undefined;
  const newBuild = !image && (givesBuild(args) || (!saved && optionalString(args, "repo_url") !== undefined));
  const changesSaved = [port, memory, cpus, volumes].some((v) => v !== undefined);
  if (!image && !newBuild && !(saved && changesSaved)) return undefined;
  const before = saved?.build ?? null;
  const build = newBuild
    ? {
        context: optionalString(args, "build_context") ?? before?.context ?? ".",
        dockerfile: optionalString(args, "dockerfile") ?? before?.dockerfile ?? "Dockerfile",
        args: buildArgs(args) ?? before?.args ?? [],
      }
    : image
      ? null
      : before;
  return {
    image: build ? "" : (image ?? saved?.image ?? ""),
    build,
    container_port: port ?? saved?.container_port ?? 0,
    volumes: volumes ?? saved?.volumes ?? [],
    memory_mb: memory ?? saved?.memory_mb ?? 1024,
    cpus: cpus ?? saved?.cpus ?? 1,
  };
}
