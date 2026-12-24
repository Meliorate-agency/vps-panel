import "server-only";
import { agent, type CreateSite, type CreateSiteResponse } from "@/lib/agent";
import { boundAppOf, changeAppPort } from "@/lib/appPort";
import { db } from "@/lib/db";
import { pollSslTaskAndReconcile } from "@/lib/sslReconciler";
import {
  optionalBoolean,
  optionalNumber,
  optionalString,
  requireString,
  type Tool,
} from "../types";

function routeArgs(args: Record<string, unknown>): Omit<CreateSite, "domain"> {
  return {
    mode: requireString(args, "mode") as CreateSite["mode"],
    upstream_port: optionalNumber(args, "upstream_port") ?? null,
    folder_path: optionalString(args, "folder_path") ?? null,
    force_www_redirect: optionalBoolean(args, "force_www_redirect") ?? false,
    issue_ssl: optionalBoolean(args, "issue_ssl") ?? true,
  };
}

function recordSite(domain: string, r: Omit<CreateSite, "domain">, resp: CreateSiteResponse): void {
  db()
    .prepare(
      `INSERT INTO sites (domain, mode, upstream_port, folder_path, force_www_redirect, ssl_requested)
       VALUES (?, ?, ?, ?, ?, ?)
       ON CONFLICT(domain) DO UPDATE SET
         mode = excluded.mode, upstream_port = excluded.upstream_port,
         folder_path = excluded.folder_path, force_www_redirect = excluded.force_www_redirect,
         ssl_requested = excluded.ssl_requested`,
    )
    .run(
      domain,
      r.mode,
      r.mode === "port" ? r.upstream_port : null,
      r.mode === "folder" ? r.folder_path : null,
      r.force_www_redirect ? 1 : 0,
      r.issue_ssl ? 1 : 0,
    );
  if (resp.task_id) {
    db().prepare(`UPDATE sites SET last_ssl_error = NULL WHERE domain = ?`).run(domain);
    pollSslTaskAndReconcile(domain, resp.task_id, null);
  }
}

export const TOOLS: Tool[] = [
  {
    page: "Domains",
    name: "sites.list",
    description:
      "List nginx sites the agent owns. Each entry has a kind: 'site' (panel-managed), 'app' (panel-deployed app's vhost), 'panel-host' (the panel UI vhost), or 'external' (manually-written vhost in /etc/nginx/sites-available).",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.sites.list(),
  },
  {
    page: "Domains",
    name: "sites.status",
    description: "SSL certificate status for one site: cert_exists, cert_not_after, days_remaining.",
    inputSchema: {
      type: "object",
      properties: { domain: { type: "string", description: "Site domain (e.g. example.com)." } },
      required: ["domain"],
      additionalProperties: false,
    },
    call: async (args) => agent.sites.status(requireString(args, "domain")),
  },
  {
    page: "Domains",
    name: "sites.create",
    description:
      "Create an nginx vhost routing a domain to either an upstream port (reverse proxy) or a folder on disk (static site). Optionally issue a Let's Encrypt cert. For port mode set upstream_port; for folder mode set folder_path.",
    inputSchema: {
      type: "object",
      properties: {
        domain: { type: "string", description: "Hostname (e.g. app.example.com)." },
        mode: {
          type: "string",
          description: "'port' = reverse proxy to 127.0.0.1:<upstream_port>. 'folder' = serve static files from folder_path.",
          enum: ["port", "folder"],
        },
        upstream_port: {
          type: "integer",
          description: "For mode='port', the loopback port to proxy to. Required when mode='port'.",
          minimum: 1,
          maximum: 65535,
        },
        folder_path: {
          type: "string",
          description: "For mode='folder', the directory to serve. Required when mode='folder'.",
        },
        force_www_redirect: {
          type: "boolean",
          description: "If true, also write a www.<domain> vhost that 301-redirects to <domain>.",
          default: false,
        },
        issue_ssl: {
          type: "boolean",
          description: "Issue a Let's Encrypt cert via HTTP-01 after the vhost is up. Requires public DNS to already point at this host.",
          default: true,
        },
      },
      required: ["domain", "mode"],
      additionalProperties: false,
    },
    call: async (args) => {
      const domain = requireString(args, "domain");
      const route = routeArgs(args);
      const resp = await agent.sites.create({ domain, ...route });
      recordSite(domain, route, resp);
      return resp;
    },
  },
  {
    page: "Domains",
    name: "sites.update",
    description: 
      "Modify an existing site's routing mode/target and optionally re-issue SSL. When the site is an app's domain and upstream_port changes, the app moves with it: PORT is rewritten and a running app is restarted (a stopped one stays stopped). If the app does not come up on the new port, app and domain go back to the old one and the call fails with the reason.",
    inputSchema: {
      type: "object",
      properties: {
        domain: { type: "string", description: "Site to update." },
        mode: { type: "string", enum: ["port", "folder"] },
        upstream_port: { type: "integer", minimum: 1, maximum: 65535 },
        folder_path: { type: "string" },
        force_www_redirect: { type: "boolean", default: false },
        issue_ssl: { type: "boolean", default: true },
      },
      required: ["domain", "mode"],
      additionalProperties: false,
    },
    call: async (args) => {
      const domain = requireString(args, "domain");
      const route = routeArgs(args);
      const bound = boundAppOf(domain);
      if (bound && route.mode !== "port") {
        throw new Error(
          `${domain} is the domain of app "${bound.name}", so it cannot show a folder - take the app off it with apps.set_domain first`,
        );
      }
      const moved =
        bound && route.upstream_port ? await changeAppPort(null, domain, route.upstream_port) : null;
      const resp = await agent.sites.update(domain, route);
      recordSite(domain, route, resp);
      return moved ? { ...resp, app: moved } : resp;
    },
  },
  {
    page: "Domains",
    name: "sites.get_nginx_custom",
    description:
      "Read the custom nginx directives of a site or app domain: the text the panel includes inside the domain's server blocks (port 80 and 443), right after server_name. Empty when none are set.",
    inputSchema: {
      type: "object",
      properties: { domain: { type: "string", description: "Site or app domain (e.g. app.example.com)." } },
      required: ["domain"],
      additionalProperties: false,
    },
    call: async (args) => agent.nginxCustom.get(requireString(args, "domain")),
  },
  {
    page: "Domains",
    name: "sites.set_nginx_custom",
    description:
      "Replace the custom nginx directives of a site or app domain. The text goes inside the domain's server blocks (server context, port 80 and 443), so use server-level directives such as client_max_body_size, add_header, or extra location blocks (not `location /`, which the panel already writes). Only directives meant for one site are accepted; server_name, listen, include and certificate files are refused, and the error names the line. The panel runs nginx -t before reloading; if nginx refuses the text, the previous directives are put back, nginx is not reloaded, and the error says why. An empty string removes them. They survive routing and SSL changes, and are removed with the domain's vhost (deleting the site, or moving an app to another domain).",
    inputSchema: {
      type: "object",
      properties: {
        domain: { type: "string", description: "Site or app domain (e.g. app.example.com)." },
        directives: {
          type: "string",
          description: "The full set of directives, one per line, e.g. \"client_max_body_size 200m;\". Replaces what is there; empty removes all.",
        },
      },
      required: ["domain", "directives"],
      additionalProperties: false,
    },
    call: async (args) => {
      const domain = requireString(args, "domain");
      const directives = args.directives;
      if (typeof directives !== "string") throw new Error("argument directives must be a string");
      return agent.nginxCustom.put(domain, directives);
    },
  },
];
