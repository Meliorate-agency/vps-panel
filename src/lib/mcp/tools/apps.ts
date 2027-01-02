import "server-only";
import { agent, AgentError, type CreateApp, type DockerSpec } from "@/lib/agent";
import { applyAppRouting } from "@/lib/appRouting";
import { recordAppDeploy, recordedApp, slotConflict } from "@/lib/appRows";
import { writeAudit } from "@/lib/audit";
import {
  addCommand,
  allowedCommand,
  commandsLimited,
  listMcpCommands,
  removeCommand,
  type ListChange,
} from "@/lib/mcpCommands";
import { checkAgentEnvKey, checkAgentEnvValue, checkReplaceEnvKey } from "@/lib/agentEnv";
import {
  optionalBoolean,
  optionalNumber,
  optionalString,
  requireNumber,
  requireString,
  type Tool,
} from "../types";
import { dockerSpecFrom, givesBuild } from "./appsDocker";

const APPS_BASE_DIR = "/srv/apps";

async function savedDockerSpec(name: string): Promise<DockerSpec | null> {
  try {
    return (await agent.apps.dockerInfo(name)).spec;
  } catch (e) {
    if (e instanceof AgentError && e.status === 404) return null;
    throw e;
  }
}

export const TOOLS: Tool[] = [
  {
    page: "Apps",
    name: "apps.list",
    description:
      "List every deployed app (Node.js from Git, or a Docker image). Returns one row per app with name, runtime ('node' / 'docker'), image (Docker apps), subdomain, upstream port, source folder, systemd active/sub-state, and source-folder state ('missing' / 'empty' / 'populated', 'none' for Docker apps). Includes drift-detected external apps (folders under /srv/apps not created by the panel).",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.apps.list(),
  },
  {
    page: "Apps",
    name: "apps.get",
    description: "Fetch full details for one app by name.",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "App name (matches /srv/apps/<name>)." },
      },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.get(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.git_status",
    description:
      "For an app whose source folder is a git checkout, report whether the local HEAD is ahead/behind the upstream. Cheap — runs `git fetch` then compares SHAs.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.gitStatus(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.source_state",
    description:
      "Check whether /srv/apps/<name>/ exists and contains code. Returns 'missing' | 'empty' | 'populated'. Useful to confirm a deploy is safe to run.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.sourceState(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.create",
    description:
      "Deploy a new app or re-run a stage on an existing one. runtime 'node' (default): optionally clones a git repo into /srv/apps/<name>, runs npm ci + npm run build, writes the systemd unit (vps-app-<name>.service), and starts it. runtime 'docker': runs a container from the same unit, published on 127.0.0.1:<port> only, with the given env, kept folders (named volumes) and limits. Its image is either pulled from a public registry (image; steps pull / deploy / all) or built from the Dockerfile in repo_url (cloned into /srv/apps/<name> like a Node app; build_context, dockerfile, build_args; steps pull / build / deploy / all). Returns a task_id whose log can be streamed via tasks.get.",
    inputSchema: {
      type: "object",
      properties: {
        name: {
          type: "string",
          description: "App identifier (lowercase, digits, hyphens; 2-32 chars). Becomes the folder name under /srv/apps/ and the systemd unit suffix.",
        },
        subdomain: {
          type: "string",
          description: "Fully-qualified hostname the panel should route to this app (e.g. myapp.example.com). Must already exist as a port-mode site under /domains.",
        },
        port: {
          type: "integer",
          description: "Loopback port the app should bind to (PORT env var). Must match the upstream_port of the chosen port-mode site.",
          minimum: 1024,
          maximum: 65535,
        },
        runtime: {
          type: "string",
          description:
            "'node' (code from Git in /srv/apps/<name>) or 'docker' (an image from a registry). Omit on a re-run to keep the app's runtime; an app never switches runtime (delete it first).",
          enum: ["node", "docker"],
        },
        image: {
          type: "string",
          description:
            "Docker apps: image reference, e.g. louislam/uptime-kuma:1 or ghcr.io/owner/app:1.4. Public registries only. On a re-run every Docker setting left out (image, container_port, volumes, memory_mb, cpus, build settings) keeps its saved value.",
        },
        build_context: {
          type: "string",
          description:
            "Docker apps built from Git: the repository folder sent to docker build, relative to its root. A new app gets '.'. Giving it (or dockerfile / build_args) with repo_url and no image means a build.",
        },
        dockerfile: {
          type: "string",
          description: "Docker apps built from Git: the Dockerfile, relative to build_context (as in Docker Compose). A new app gets 'Dockerfile'.",
        },
        build_args: {
          type: "array",
          description:
            "Docker apps built from Git: --build-arg values for the Dockerfile's ARG lines. They are stored in the image: no secrets (use env).",
          items: {
            type: "object",
            properties: { key: { type: "string" }, value: { type: "string" } },
            required: ["key", "value"],
          },
        },
        container_port: {
          type: "integer",
          description: "Docker apps: the port the app listens on inside the container (often the image's EXPOSE).",
          minimum: 1,
          maximum: 65535,
        },
        volumes: {
          type: "array",
          description:
            "Docker apps: folders inside the container to keep across restarts and updates (named volumes, included in backups), e.g. ['/app/data']. For an existing app the list replaces the saved one: give every folder to keep, [] for none, or leave it out to change nothing.",
          items: { type: "string" },
        },
        memory_mb: {
          type: "integer",
          description: "Docker apps: memory limit in MB, 0 = none. A new app gets 1024.",
          minimum: 0,
        },
        cpus: {
          type: "number",
          description: "Docker apps: CPU limit in cores (e.g. 0.5), 0 = none. A new app gets 1.",
          minimum: 0,
        },
        exec_start: {
          type: "string",
          description: "The start command, run from inside source_dir as the apps user: one plain command that begins with the program, e.g. /usr/bin/node dist/main. Characters in front of the program and a second command after ; are refused. Omit to keep the app's current one on a re-deploy (a new app gets /usr/bin/npm start).",
        },
        env: {
          type: "array",
          description: "Environment variables for the systemd unit's EnvironmentFile; they are also exported to npm run build. Only for an app that does not exist yet: refused for an existing app, whose env file is never replaced over MCP (add new variables with apps.add_env). Omit on a re-deploy to keep the current file.",
          items: {
            type: "object",
            properties: {
              key: { type: "string" },
              value: { type: "string" },
            },
            required: ["key", "value"],
          },
        },
        repo_url: {
          type: "string",
          description: "Optional git remote to clone into source_dir before deploying. Use git@<alias>:owner/repo for private repos where <alias> matches an entry in root's ~/.ssh/config.",
        },
        step: {
          type: "string",
          description: "Run only one stage of the pipeline instead of the full deploy. Default 'all' runs pull→install→build→deploy (Docker apps: pull→deploy; they have no install or build).",
          enum: ["pull", "install", "build", "deploy", "all"],
          default: "all",
        },
        issue_ssl: {
          type: "boolean",
          description: "Issue Let's Encrypt cert for the subdomain if the port-mode site doesn't already own one. Default false (the site usually owns SSL).",
          default: false,
        },
      },
      required: ["name", "subdomain", "port"],
      additionalProperties: false,
    },
    call: async (args) => {
      const name = requireString(args, "name");
      const image = optionalString(args, "image");
      const recorded = recordedApp(name);
      if (args.env !== undefined && args.env !== null) {
        const exists =
          recorded !== null ||
          (await agent.apps.getEnv(name)).env.length > 0 ||
          (await agent.apps.list()).some((r) => r.name === name);
        if (exists) {
          throw new Error(
            `app ${name} already exists: its env file is never replaced over MCP. Leave env out to keep it, and add new variables with apps.add_env.`,
          );
        }
      }
      const runtime =
        optionalString(args, "runtime") ??
        (image || givesBuild(args) ? "docker" : (recorded?.runtime ?? "node"));
      const docker =
        runtime === "docker" ? dockerSpecFrom(args, await savedDockerSpec(name)) : undefined;
      const body: CreateApp = {
        name,
        source_dir:
          runtime !== "docker"
            ? `${APPS_BASE_DIR}/${name}`
            : !docker
              ? (recorded?.source_dir ?? "")
              : docker.build
                ? recorded?.source_dir || `${APPS_BASE_DIR}/${name}`
                : "",
        subdomain: requireString(args, "subdomain"),
        port: requireNumber(args, "port"),
        runtime,
        docker,
        exec_start: optionalString(args, "exec_start"),
        env: Array.isArray(args.env)
          ? (args.env as { key: string; value: string }[]).filter(
              (e) => typeof e?.key === "string" && typeof e?.value === "string",
            )
          : undefined,
        issue_ssl: optionalBoolean(args, "issue_ssl") ?? false,
        skip_dns_check: true,
        repo_url: optionalString(args, "repo_url"),
        step: (optionalString(args, "step") as CreateApp["step"]) ?? "all",
      };
      const persistsRow = body.step === "deploy" || body.step === "all";
      if (persistsRow) {
        const conflict = slotConflict(body.name, body.port, body.subdomain);
        if (conflict) throw new Error(conflict);
      }
      const accepted = await agent.apps.create(body);
      if (persistsRow) recordAppDeploy(body, accepted.task_id);
      return accepted;
    },
  },
  {
    page: "Apps",
    name: "apps.start",
    description: "Start a stopped app (systemctl start vps-app-<name>.service). Refused (409) while the app has no domain assigned - use apps.set_domain first.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.start(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.stop",
    description: "Stop a running app (systemctl stop vps-app-<name>.service). Reversible via apps.start.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.stop(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.restart",
    description: "Restart an app's systemd unit. Brief interruption of whatever it's serving. Refused (409) while the app has no domain assigned.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.restart(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.set_domain",
    description:
      "Move an app to another routing slot (a port-mode site under /domains that no other app is bound to) or take it off its slot by omitting domain. Moving rewrites PORT and restarts the app; unassigning stops AND disables it until a slot is assigned again. Returns { state, domain, port, bound, log } - bound=false means the app did not come up on the new port (log holds the journal tail).",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "App name." },
        domain: {
          type: "string",
          description:
            "FQDN of a free port-mode site (see sites.list / the /apps/new picker). Omit to unassign.",
        },
      },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) =>
      applyAppRouting(
        null,
        requireString(args, "name"),
        optionalString(args, "domain") ?? null,
      ),
  },
  {
    page: "Apps",
    name: "apps.update",
    description:
      "Node apps: pull latest code, reinstall deps (npm ci or install), run build (if defined in package.json), run the command an admin set for this app to run before a restart (if any, usually database migrations), then restart. If a step fails or the new version does not stay up, the previous build and the previous commit are put back, so the update is still offered; after a failed command the app is started again on the previous build, and database changes are not undone. Docker apps: pull the image tag again and, if it changed, restart on it (rolled back to the previous image if it does not come up). Returns a task_id; stream the log via tasks.get. While Update all (the /apps queue) runs, the app joins that queue instead of building next to it, and the task_id is the queue's: its log names the app's own update task when its turn comes.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => agent.apps.update(requireString(args, "name")),
  },
  {
    page: "Apps",
    name: "apps.update_queue",
    description:
      "Queue apps for update in the exact order given, one at a time, never two builds at once (the same queue as Update all / Update selected on /apps). For each app the panel first checks for something new (new commits, or a newer image on its registry) and updates only the apps that have it; an app whose new version fails to build or does not come up is put back on its previous build and commit and the queue goes on with the next. An app that was stopped gets the new version but stays stopped. Omit names (or pass []) to queue every app the panel manages. If a queue is already running the apps join its end; an app already waiting or in progress is not queued twice. Returns { task_id, added } where task_id is the queue's task (follow it with apps.update_queue_status or tasks.get) and added lists the apps queued, in order.",
    inputSchema: {
      type: "object",
      properties: {
        names: {
          type: "array",
          items: { type: "string" },
          description: "App names in the order to update them, e.g. ['api', 'web']. Omit for every app.",
        },
      },
      additionalProperties: false,
    },
    call: async (args) => {
      const raw = args.names;
      if (raw !== undefined && !Array.isArray(raw)) throw new Error("argument names must be an array of strings");
      const names: string[] = [];
      for (const n of (raw as unknown[] | undefined) ?? []) {
        if (typeof n !== "string" || n.trim() === "") throw new Error("argument names must be an array of app names");
        if (!names.includes(n.trim())) names.push(n.trim());
      }
      return agent.apps.updateAll(names);
    },
  },
  {
    page: "Apps",
    name: "apps.update_queue_status",
    description:
      "The app update queue as it stands: { running, task_id, current: { name, step: 'checking' | 'updating', task_id } | null, waiting: [names in order], done: [{ name, result: 'updated' | 'up_to_date' | 'failed' | 'skipped', detail, task_id }] }. done holds the last run's results until a new run starts.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.apps.updateQueue(),
  },
  {
    page: "Apps",
    name: "apps.update_queue_stop",
    description:
      "Stop the app update queue after the app in progress: the apps still waiting are taken out (recorded as skipped); the one being checked or updated finishes. Returns the queue as apps.update_queue_status does.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.apps.stopUpdateQueue(),
  },
  {
    page: "Apps",
    name: "apps.list_commands",
    description:
      "What apps.run_command may run, the same for every Node app; change the list with apps.add_command and apps.remove_command, or on the panel's MCP page (Commands tab). Returns { limited, commands }: with limited true (the default) only the entries of commands may run, e.g. 'npm run db:migrate'; with limited false any command may run and commands is empty. Only an admin in the panel can change limited.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => {
      const limited = commandsLimited();
      return { limited, commands: limited ? listMcpCommands() : [] };
    },
  },
  {
    page: "Apps",
    name: "apps.run_command",
    description:
      "Run a command in a Node app's source folder, e.g. 'npm run db:migrate' after a deploy. Check apps.list_commands first. While it says limited: true, the command must match one of its entries exactly: no extra arguments, no shell syntax (&&, |, $VAR), one command per call. While it says limited: false, any bash command or script is accepted, at most 8000 bytes; run an install on its own, since chained with other commands it gets the app's NODE_ENV and may skip devDependencies. The command runs as the unprivileged apps user with the app's own environment variables (installs run without them, as in a deploy), has no input to answer prompts, and is stopped after 30 minutes. Returns { task_id }: follow it with tasks.get, whose status ends as 'succeeded' or 'failed' and whose log holds the output, with the app's env values replaced by their names. Only one deploy, update or command runs per app at a time (409 otherwise). An install or build that fails puts the previous node_modules and build back. The app is NOT restarted: call apps.restart to run a new build. To pull new code, install, build and restart in one go use apps.update. Docker apps are refused.",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "App name." },
        command: { type: "string", description: "While limited, one entry of apps.list_commands exactly as listed; otherwise any bash command." },
      },
      required: ["name", "command"],
      additionalProperties: false,
    },
    call: async (args) => {
      const name = requireString(args, "name");
      const requested = requireString(args, "command");
      const audit = (result: "ok" | "error", message: string) =>
        writeAudit({ actorId: null, action: "apps.run_command", target: name, result, message });
      try {
        const { command, shell } = allowedCommand(requested);
        const accepted = await agent.apps.runCommand(name, command, shell);
        audit("ok", `${shell ? "no limit; " : ""}task=${accepted.task_id}; ${command.slice(0, 2000)}`);
        return accepted;
      } catch (e) {
        audit("error", `${JSON.stringify(requested.slice(0, 200))}: ${e instanceof Error ? e.message : String(e)}`);
        throw e;
      }
    },
  },
  {
    page: "Apps",
    name: "apps.add_command",
    description:
      "Add ONE command to the approved list apps.run_command runs from, e.g. 'npm run db:seed'. The list is shared by every Node app on this server, so add only what the user asked for or the task needs. One plain command of at most 200 characters: letters, digits, spaces and _ @ : . / = , + % - only, starting with a program name; no shell syntax (&&, |, ;, quotes, $VAR) and no VAR=value in front. At most 50 commands. Nothing is run. Returns { command, added, commands }: added is false when it was already there, commands is the list after the change.",
    inputSchema: {
      type: "object",
      properties: { command: { type: "string", description: "The command exactly as it will be run, e.g. 'npm run db:seed'." } },
      required: ["command"],
      additionalProperties: false,
    },
    call: async (args) => {
      const r = changeCommands("added", requireString(args, "command"), addCommand);
      return { command: r.command, added: r.changed, commands: listMcpCommands() };
    },
  },
  {
    page: "Apps",
    name: "apps.remove_command",
    description:
      "Take ONE command off the approved list, so apps.run_command refuses it while the list applies. Refused while an app is set to run it before its restart. To change a command, add the new one and remove the old one. Returns { command, removed, commands }: removed is false when it was not on the list, commands is the list after the change.",
    inputSchema: {
      type: "object",
      properties: { command: { type: "string", description: "A command exactly as on the list." } },
      required: ["command"],
      additionalProperties: false,
    },
    call: async (args) => {
      const r = changeCommands("removed", requireString(args, "command"), removeCommand);
      return { command: r.command, removed: r.changed, commands: listMcpCommands() };
    },
  },
  {
    page: "Apps",
    name: "apps.list_env_names",
    description:
      "List the NAMES of the variables in an app's EnvironmentFile, sorted, without values (values are never returned by any tool). Use it to find the exact name for apps.replace_env, or to check that a BY_AGENT_ name is free before apps.add_env.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", description: "App name." } },
      required: ["name"],
      additionalProperties: false,
    },
    call: async (args) => {
      const r = await agent.apps.envNames(requireString(args, "name"));
      return { names: Array.isArray(r.names) ? r.names.filter((n) => typeof n === "string") : [] };
    },
  },
  {
    page: "Apps",
    name: "apps.add_env",
    description:
      "Add ONE new environment variable to an existing app's EnvironmentFile. Append-only: the name must be new and start with BY_AGENT_ (then only A-Z, 0-9, _), e.g. BY_AGENT_STRIPE_KEY; a name that already exists is refused and never overwritten (change an existing variable with apps.replace_env). No tool returns values or deletes variables (apps.list_env_names gives names only). The value may not contain line breaks or null bytes (max 8 KB) and is never returned. The app is NOT restarted: the variable takes effect at the next restart (apps.restart) or, for build-time variables, after apps.update. Returns { ok, key, restarted: false, backup } where backup is the path of the copy of the file taken before the change.",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "App name." },
        key: {
          type: "string",
          description: "Exact full variable name. Must match ^BY_AGENT_[A-Z0-9_]+$ and must not exist yet.",
        },
        value: {
          type: "string",
          description: "Variable value. Single line, no line breaks or null bytes, at most 8 KB.",
          sensitive: true,
        },
      },
      required: ["name", "key", "value"],
      additionalProperties: false,
    },
    call: async (args) =>
      envWrite(args, "apps.add_env", checkAgentEnvKey, (n, k, v) => agent.apps.appendAgentEnv(n, k, v)),
  },
  {
    page: "Apps",
    name: "apps.replace_env",
    description:
      "Overwrite the value of ONE variable that already exists in an app's EnvironmentFile. You must give its exact name (case-sensitive); a name that does not exist is refused and nothing is created (new variables go through apps.add_env). Variables that control how programs start (PORT, PATH, NODE_OPTIONS, LD_*, DYLD_*, PYTHONPATH, BASH_ENV and similar) are protected and refused. No tool returns values or deletes variables, and the old value is never returned; apps.list_env_names gives the exact names. The value may not contain line breaks or null bytes (max 8 KB). The app is NOT restarted: the new value takes effect at the next restart (apps.restart) or, for build-time variables, after apps.update. Returns { ok, key, restarted: false, backup } where backup is the path of the copy of the file taken before the change.",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "App name." },
        key: { type: "string", description: "Exact name of an existing variable, e.g. DATABASE_URL." },
        value: {
          type: "string",
          description: "New value. Single line, no line breaks or null bytes, at most 8 KB.",
          sensitive: true,
        },
      },
      required: ["name", "key", "value"],
      additionalProperties: false,
    },
    call: async (args) =>
      envWrite(args, "apps.replace_env", checkReplaceEnvKey, (n, k, v) => agent.apps.replaceAgentEnv(n, k, v)),
  },
];

function changeCommands(done: "added" | "removed", requested: string, change: (command: string) => ListChange) {
  const r = change(requested);
  if (!r.ok) {
    writeAudit({
      actorId: null,
      action: "mcp.commands.update",
      result: "error",
      message: `via=mcp; not ${done}: ${JSON.stringify(requested.slice(0, 200))}: ${r.error}`,
    });
    throw new Error(r.error);
  }
  if (r.changed) {
    writeAudit({
      actorId: null,
      action: "mcp.commands.update",
      result: "ok",
      message: `via=mcp; ${done} ${JSON.stringify(r.command)}`,
    });
  }
  return r;
}

async function envWrite(
  args: Record<string, unknown>,
  action: string,
  checkKey: (key: string) => void,
  send: (name: string, key: string, value: string) => Promise<{ ok: boolean; key: string; backup: string }>,
) {
  const name = requireString(args, "name");
  const key = requireString(args, "key");
  const value = args.value;
  if (typeof value !== "string") throw new Error("missing required string argument: value");
  checkKey(key);
  checkAgentEnvValue(value);
  try {
    const r = await send(name, key, value);
    writeAudit({ actorId: null, action, target: `${name}:${key}`, result: "ok" });
    return { ok: r.ok, key: r.key, restarted: false, backup: r.backup };
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: null,
      action,
      target: `${name}:${key}`,
      result: "error",
      message: value.length >= 8 ? msg.split(value).join("[value]") : msg,
    });
    throw e;
  }
}
