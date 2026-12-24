INSTALL_DIR="/opt/vps-panel"
APP_DIR="$INSTALL_DIR/app"
PREV_DIR="$INSTALL_DIR/app.prev"
BUILDING="$INSTALL_DIR/.update-building"
AGENT_BIN=/usr/local/bin/vps-panel-agent
AGENT_PREV="$AGENT_BIN.prev"
UNIT_DIR=/etc/systemd/system
UNITS_PREV=/var/backups/vps-panel-config/units.prev
UNITS=(vps-panel-agent.service vps-panel.service)
PANEL_SOCKET=vps-panel.socket
UPDATE_LOCK=/run/vps-panel-update.lock
INSTALLED_COMMIT=/etc/vps-panel/installed-commit
PENDING_COMMIT=/etc/vps-panel/installed-commit.pending
FAILED_UPDATE=/etc/vps-panel/failed-update
PANEL_DB=/var/lib/vps-panel/panel.db

build_panel() {
  rsync -a --delete \
    --exclude=node_modules --exclude=.next --exclude=target --exclude=.git \
    --exclude=.env.local \
    "$REPO_DIR/" "$APP_DIR/" &&
  { [[ ! -f "$PREV_DIR/.env.local" ]] || cp -a "$PREV_DIR/.env.local" "$APP_DIR/.env.local"; } &&
  chown -R vps-panel:vps-panel "$APP_DIR" &&
  (cd "$APP_DIR" && sudo -u vps-panel HOME=/var/lib/vps-panel npm ci --no-audit --no-fund) &&
  (cd "$APP_DIR" && sudo -u vps-panel HOME=/var/lib/vps-panel NEXT_TELEMETRY_DISABLED=1 npm run build) &&
  (
    cd "$APP_DIR" &&
    if [[ -d .next/standalone ]]; then
      { sudo -u vps-panel cp -r public .next/standalone/public 2>/dev/null || true; } &&
      sudo -u vps-panel cp -r .next/static .next/standalone/.next/static
    fi
  ) &&
  [[ -d "$APP_DIR/.next" ]]
}

restore_panel() {
  if [[ -d "$PREV_DIR" ]]; then
    rm -rf "$APP_DIR"
    mv "$PREV_DIR" "$APP_DIR"
  fi
  rm -f "$BUILDING"
}

save_agent() {
  local u
  rm -f "$AGENT_PREV"
  rm -rf "$UNITS_PREV"
  install -d -m 0700 "$(dirname "$UNITS_PREV")" "$UNITS_PREV"
  if [[ -f "$AGENT_BIN" ]]; then
    cp -a "$AGENT_BIN" "$AGENT_PREV"
  fi
  for u in "${UNITS[@]}" "$PANEL_SOCKET"; do
    if [[ -f "$UNIT_DIR/$u" ]]; then
      cp -a "$UNIT_DIR/$u" "$UNITS_PREV/$u"
    fi
  done
}

restore_agent() {
  local u
  if [[ -f "$AGENT_PREV" ]]; then
    install -m 0755 -o root -g root "$AGENT_PREV" "$AGENT_BIN" \
      || echo "could not put $AGENT_PREV back as $AGENT_BIN" >&2
  fi
  for u in "${UNITS[@]}" "$PANEL_SOCKET"; do
    if [[ -f "$UNITS_PREV/$u" ]]; then
      install -m 0644 "$UNITS_PREV/$u" "$UNIT_DIR/$u" \
        || echo "could not put $UNITS_PREV/$u back" >&2
    fi
  done
  if [[ -f "$UNITS_PREV/vps-panel.service" && ! -f "$UNITS_PREV/$PANEL_SOCKET" ]]; then
    remove_panel_socket
  fi
  systemctl daemon-reload || true
}

remove_panel_socket() {
  if [[ -f "$UNIT_DIR/$PANEL_SOCKET" ]]; then
    systemctl disable --now "$PANEL_SOCKET" >/dev/null 2>&1 || true
    rm -f "$UNIT_DIR/$PANEL_SOCKET"
  fi
}

panel_runs_from_prev() {
  local pid cwd
  pid="$(systemctl show -p MainPID --value vps-panel.service 2>/dev/null || true)"
  [[ "$pid" =~ ^[1-9][0-9]*$ ]] || return 1
  cwd="$(readlink "/proc/$pid/cwd" 2>/dev/null || true)"
  [[ "$cwd" == "$PREV_DIR" ]]
}

recover_stopped_update() {
  if [[ -e "$BUILDING" && -d "$PREV_DIR" ]]; then
    echo "the last update stopped during the panel build - putting the previous panel install back first"
    restore_panel
  elif [[ -d "$PREV_DIR" ]] && panel_runs_from_prev; then
    echo "the last update stopped before it restarted the panel - putting the previous version back first"
    restore_agent
    restore_panel
  fi
  rm -f "$BUILDING"
}

set_panel_aside() {
  rm -rf "$PREV_DIR"
  save_agent
  trap 'echo "interrupted - restoring the previous panel install" >&2; restore_panel; exit 130' INT TERM HUP
  if [[ -d "$APP_DIR" ]]; then
    touch "$BUILDING"
    mv "$APP_DIR" "$PREV_DIR"
  fi
}

install_units() {
  local u
  for u in "${UNITS[@]}" "$PANEL_SOCKET"; do
    install -m 0644 "$REPO_DIR/scripts/systemd/$u" "$UNIT_DIR/$u"
  done
  systemctl daemon-reload
}

roll_back() {
  echo "putting the previous agent, unit files and panel install back" >&2
  systemctl stop vps-panel.service || true
  restore_agent
  restore_panel
  systemctl restart vps-panel-agent.service || true
  sleep 1
  systemctl restart vps-panel.service || true
  sleep 3
  local unit down=0
  for unit in "${UNITS[@]}"; do
    if ! systemctl is-active --quiet "$unit"; then
      echo "$unit is not running on the previous version either. Check: journalctl -u $unit -n 50" >&2
      down=1
    fi
  done
  if [[ $down -eq 0 ]]; then
    echo "the update was rolled back: the previous version is running again. The checkout stays at the new commit; run the update again to try it once more." >&2
  else
    echo "the update was rolled back, but not everything came up (see above)." >&2
  fi
}

claim_panel_port() {
  systemctl enable "$PANEL_SOCKET" >/dev/null 2>&1 || true
  if systemctl is-active --quiet "$PANEL_SOCKET"; then
    return 0
  fi
  systemctl stop vps-panel.service || true
  systemctl reset-failed "$PANEL_SOCKET" 2>/dev/null || true
  local _
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if systemctl start "$PANEL_SOCKET" 2>/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  echo "port 10000 on 127.0.0.1 is in use by another program, and the panel needs it. It is held by:" >&2
  ss -Hltnp 'sport = :10000' >&2 || true
  return 1
}

unit_restarts() {
  local n
  n="$(systemctl show -p NRestarts --value "$1" 2>/dev/null || true)"
  [[ "$n" =~ ^[0-9]+$ ]] || n=0
  echo "$n"
}

restart_and_watch() {
  local down="" agent_restarts panel_restarts _
  claim_panel_port || return 1
  systemctl restart vps-panel-agent.service || true
  agent_restarts="$(unit_restarts vps-panel-agent.service)"
  sleep 1
  systemctl restart vps-panel.service || true
  panel_restarts="$(unit_restarts vps-panel.service)"
  for _ in 1 2 3 4 5 6; do
    sleep 1
    if ! systemctl is-active --quiet vps-panel-agent.service \
       || [[ "$(unit_restarts vps-panel-agent.service)" -gt "$agent_restarts" ]]; then
      down=vps-panel-agent.service
    elif ! systemctl is-active --quiet vps-panel.service \
       || [[ "$(unit_restarts vps-panel.service)" -gt "$panel_restarts" ]]; then
      down=vps-panel.service
    fi
    [[ -z "$down" ]] || break
  done
  if [[ -n "$down" ]]; then
    echo "$down did not stay up. Its last log lines:" >&2
    journalctl -u "$down" -n 30 --no-pager >&2 || true
    return 1
  fi
  return 0
}

runs_inside_agent() {
  grep -qs '/vps-panel-agent\.service' /proc/self/cgroup
}

note_build_commit() {
  BUILD_COMMIT="$(git -C "$REPO_DIR" rev-parse HEAD 2>/dev/null || true)"
}

record_installed() {
  if [[ -n "${BUILD_COMMIT:-}" ]]; then
    (umask 022; echo "$BUILD_COMMIT" > "$INSTALLED_COMMIT.new") && mv "$INSTALLED_COMMIT.new" "$INSTALLED_COMMIT"
  fi
  rm -f "$FAILED_UPDATE" "$PENDING_COMMIT"
}

record_failed() {
  local kind="$1" commit="${BUILD_COMMIT:-}" had_commit="" had_kind="" had_tries="" tries=1
  [[ -n "$commit" && -d /etc/vps-panel ]] || return 0
  if [[ -f "$FAILED_UPDATE" ]]; then
    read -r had_commit had_kind had_tries < "$FAILED_UPDATE" || true
  fi
  if [[ "$had_commit" == "$commit" ]]; then
    [[ ! "$had_tries" =~ ^[0-9]+$ ]] || tries=$((had_tries + 1))
    [[ "$had_kind" != restart ]] || kind=restart
  fi
  (umask 022; echo "$commit $kind $tries" > "$FAILED_UPDATE.new") \
    && mv "$FAILED_UPDATE.new" "$FAILED_UPDATE" || true
}

running_tasks() {
  python3 - "$PANEL_DB" <<'PY'
import sqlite3
import sys

db = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True, timeout=5)
rows = db.execute(
    "SELECT kind FROM tasks WHERE status IN ('pending', 'running')"
    " AND kind != 'system:self-update' ORDER BY started_at"
)
print(", ".join(kind for (kind,) in rows))
PY
}

wait_for_tasks() {
  local limit="${1:-900}" waited=0 running
  if ! systemctl is-active --quiet vps-panel-agent.service; then
    return 0
  fi
  while true; do
    if ! running="$(running_tasks 2>/dev/null)"; then
      echo "could not check for running tasks; going on" >&2
      return 0
    fi
    [[ -n "$running" ]] || return 0
    if [[ $waited -ge $limit ]]; then
      echo "these tasks are still running: $running. The restart would stop them, so the new version was not installed. Run this again when they are done." >&2
      return 1
    fi
    if [[ $waited -eq 0 ]]; then
      echo "waiting for running tasks to finish before the restart: $running"
    fi
    sleep 5
    waited=$((waited + 5))
  done
}

global_ipv4s() {
  ip -4 -o addr show scope global 2>/dev/null \
    | awk '$2 == "docker0" || $2 == "docker_gwbridge" || $2 ~ /^veth/ { next }
           $2 ~ /^br-[0-9a-f]+$/ && length($2) == 15 { next }
           { sub(/\/.*/, "", $4); print $4 }'
}

main_ipv4() {
  local public
  public="$(global_ipv4s \
    | grep -vE '^(10|127|172\.(1[6-9]|2[0-9]|3[01])|192\.168|169\.254|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7]))\.' \
    | head -1 || true)"
  if [[ -n "$public" ]]; then
    echo "$public"
  elif [[ -n "$(ip -4 route show default 2>/dev/null)" ]]; then
    global_ipv4s | head -1
  fi
}

other_default_vhost() {
  local f
  for f in /etc/nginx/sites-enabled/* /etc/nginx/conf.d/*.conf; do
    [[ -f "$f" ]] || continue
    case "$(basename "$f")" in vps-panel.conf | default) continue ;; esac
    if awk '
      { sub(/#.*/, ""); body = body " " $0 }
      END {
        n = split(body, part, ";")
        for (i = 1; i <= n; i++) {
          if (!match(part[i], /(^|[ \t{])listen[ \t]+/)) continue
          m = split(substr(part[i], RSTART + RLENGTH), word, /[ \t]+/)
          for (j = 1; j <= m; j++) {
            if (word[j] != "default_server") continue
            if (j == 1 || word[1] ~ /^((\*|0\.0\.0\.0|\[::\]):)?80$/) found = 1
          }
        }
        exit !found
      }' "$f"; then
      echo "$f"
      return 0
    fi
  done
  return 1
}
