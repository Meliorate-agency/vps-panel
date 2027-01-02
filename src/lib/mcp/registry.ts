import "server-only";
import type { Tool } from "./types";
import { TOOLS as DASHBOARD } from "./tools/dashboard";
import { TOOLS as APPS } from "./tools/apps";
import { TOOLS as MAIL } from "./tools/mail";
import { TOOLS as DATABASES } from "./tools/databases";
import { TOOLS as DOMAINS } from "./tools/domains";
import { TOOLS as SITES } from "./tools/sites";
import { TOOLS as NETWORKS } from "./tools/networks";
import { TOOLS as SSL } from "./tools/ssl";
import { TOOLS as SERVICES } from "./tools/services";
import { TOOLS as FIREWALL } from "./tools/firewall";
import { TOOLS as CRON } from "./tools/cron";
import { TOOLS as BACKUPS } from "./tools/backups";
import { TOOLS as SSH } from "./tools/ssh";
import { TOOLS as TASKS } from "./tools/tasks";
import { TOOLS as PRIVACY } from "./tools/privacy";
import { TOOLS as IPV6 } from "./tools/ipv6";
import { TOOLS as TRANSFERS } from "./tools/transfers";

const READ_ONLY_TOOLS = new Set([
  "sysinfo",
  "health",
  "apps.list",
  "apps.get",
  "apps.git_status",
  "apps.source_state",
  "apps.list_env_names",
  "apps.update_queue_status",
  "apps.list_commands",
  "db.list_users",
  "db.list_databases",
  "dns.list_zones",
  "dns.list_records",
  "domains.ipv6",
  "sites.list",
  "sites.status",
  "sites.get_nginx_custom",
  "networks.status",
  "transfers.list_incoming",
  "transfers.inventory",
  "transfers.list",
  "ssl.list",
  "mail.list_domains",
  "mail.list_mailboxes",
  "mail.mailbox_usage",
  "mail.list_aliases",
  "mail.ip_settings",
  "mail.ip_check",
  "mail.domain_dns_check",
  "services.list",
  "system.services",
  "firewall.status",
  "firewall.jails",
  "firewall.failed_by_ip",
  "backups.list",
  "backups.status",
  "ssh.list_keys",
  "ssh.get_server_config",
  "tasks.list",
  "privacy.status",
  "ipv6.status",
  "dns.ns_pair",
  "dns.public_check",
]);

const DESTRUCTIVE_TOOLS = new Set([
  "apps.stop",
  "apps.update",
  "apps.update_queue",
  "apps.replace_env",
  "apps.remove_command",
  "apps.run_command",
  "apps.set_domain",
  "backups.set_schedule",
  "dns.update_record",
  "domains.set_ipv6",
  "firewall.deny",
  "ipv6.set",
  "mail.update_mailbox",
  "privacy.set",
  "privacy.subject_erase",
  "sites.update",
  "sites.set_nginx_custom",
]);

const IDEMPOTENT_TOOLS = new Set([
  "apps.add_command",
  "apps.remove_command",
  "apps.start",
  "apps.stop",
  "apps.update_queue_stop",
  "apps.replace_env",
  "apps.set_domain",
  "backups.set_schedule",
  "dns.create_zone",
  "domains.set_ipv6",
  "firewall.allow",
  "firewall.unban",
  "ipv6.set",
  "mail.ensure_ssl",
  "mail.set_default_ip_protocol",
  "mail.set_domain_ip_preference",
  "privacy.set",
  "sites.set_nginx_custom",
  "ssl.renew",
]);

const OPEN_WORLD_TOOLS = new Set([
  "apps.create",
  "apps.git_status",
  "apps.run_command",
  "apps.update",
  "apps.update_queue",
  "dns.public_check",
  "domains.ipv6",
  "mail.domain_dns_check",
  "mail.ip_check",
  "ssl.renew",
]);

const ALL: Tool[] = [
  ...DASHBOARD,
  ...APPS,
  ...DOMAINS,
  ...SITES,
  ...NETWORKS,
  ...TRANSFERS,
  ...SSL,
  ...MAIL,
  ...DATABASES,
  ...SERVICES,
  ...FIREWALL,
  ...CRON,
  ...BACKUPS,
  ...SSH,
  ...TASKS,
  ...PRIVACY,
  ...IPV6,
];

const seen = new Set<string>();
for (const t of ALL) {
  if (seen.has(t.name)) {
    throw new Error(`MCP tool registry: duplicate tool name "${t.name}"`);
  }
  seen.add(t.name);
}

for (const t of ALL) t.readOnly = READ_ONLY_TOOLS.has(t.name);
for (const name of READ_ONLY_TOOLS) {
  if (!seen.has(name)) throw new Error(`MCP tool registry: READ_ONLY_TOOLS names unknown tool "${name}"`);
}

const WRITE_HINT_SETS: [string, Set<string>][] = [
  ["DESTRUCTIVE_TOOLS", DESTRUCTIVE_TOOLS],
  ["IDEMPOTENT_TOOLS", IDEMPOTENT_TOOLS],
];
for (const [label, set] of [...WRITE_HINT_SETS, ["OPEN_WORLD_TOOLS", OPEN_WORLD_TOOLS] as [string, Set<string>]]) {
  for (const name of set) {
    if (!seen.has(name)) throw new Error(`MCP tool registry: ${label} names unknown tool "${name}"`);
  }
}
for (const [label, set] of WRITE_HINT_SETS) {
  for (const name of set) {
    if (READ_ONLY_TOOLS.has(name)) throw new Error(`MCP tool registry: ${label} names read-only tool "${name}"`);
  }
}

for (const t of ALL) {
  const ro = READ_ONLY_TOOLS.has(t.name);
  t.annotations = {
    readOnlyHint: ro,
    destructiveHint: !ro && DESTRUCTIVE_TOOLS.has(t.name),
    idempotentHint: ro || IDEMPOTENT_TOOLS.has(t.name),
    openWorldHint: OPEN_WORLD_TOOLS.has(t.name),
  };
}

const BY_NAME = new Map<string, Tool>(ALL.map((t) => [t.name, t]));

export function listTools(): Tool[] {
  return ALL;
}

export function listToolsByPage(): { page: string; tools: Tool[] }[] {
  const groups = new Map<string, Tool[]>();
  for (const t of ALL) {
    let bucket = groups.get(t.page);
    if (!bucket) {
      bucket = [];
      groups.set(t.page, bucket);
    }
    bucket.push(t);
  }
  return Array.from(groups, ([page, tools]) => ({ page, tools }));
}

export function getTool(name: string): Tool | null {
  return BY_NAME.get(name) ?? null;
}
