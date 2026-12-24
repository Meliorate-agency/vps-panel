import { Suspense } from "react";
import Link from "next/link";
import { agent, type AppRow, type DockerImageStatus, type GitStatusResp } from "@/lib/agent";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import QuickInstallStrip from "@/components/QuickInstallStrip/QuickInstallStrip";
import ActionForm from "@/components/ActionForm/ActionForm";
import ReadFailed from "@/components/ReadFailed/ReadFailed";
import {
  quickInstallAction,
  setBindAction,
  getRoundcubeSettingsAction,
  updateRoundcubeSettingsAction,
  getN8nSettingsAction,
  updateN8nSettingsAction,
  updateN8nAction,
  getN8nAutoCheck,
  setN8nAutoCheckAction,
  getPhpMyAdminSettingsAction,
  updatePhpMyAdminSettingsAction,
} from "@/server-actions/quickInstall";
import {
  restartExternalAppAction,
  updateAppAction,
  getAutoCheckUpdates,
  setAutoCheckUpdatesAction,
  refreshGitStatusAction,
  refreshImageStatusAction,
} from "@/server-actions/apps";
import {
  createAppFolderAction,
  deleteAppFolderAction,
  listAppFolders,
  listAppFolderAssignments,
  renameAppFolderAction,
  setAppFolderAction,
  toggleAppFolderCollapsedAction,
} from "@/server-actions/appFolders";
import { getServerAddress } from "@/lib/serverAddress";
import { getSession, requireSession } from "@/lib/auth";
import { tailscaleCard } from "@/lib/tailscale";
import styles from "@/components/page.module.css";
import { isAppName } from "./appName";
import DeployMethodButton from "./DeployMethodButton";
import { GitStatusSlot, ImageStatusSlot } from "./UpdateStatusSlot";
import CommentCell from "./CommentCell";
import { listAppComments, setAppCommentAction } from "@/server-actions/appComments";
import AutoUpdateCheckToggle from "./AutoUpdateCheckToggle";
import CheckStatusCell from "./CheckStatusCell";
import AppFolderSection from "./AppFolderSection";
import MoveToFolderButton from "./MoveToFolderButton";
import NewFolderButton from "./NewFolderButton";
import UpdateAllButton from "./UpdateAllButton";
import UpdateQueueStrip from "./UpdateQueueStrip";
import { QueueAwareUpdates, UpdateQueueProvider } from "./UpdateQueueContext";
import { AppSelectionProvider, SelectAppBox, UpdateSelectedButton } from "./AppSelection";
import { getSetting } from "@/lib/settings";

export const dynamic = "force-dynamic";

const SELECT_COLUMN = { key: "select", label: "", width: "40px" };

const COLUMNS = [
  { key: "name", label: "Name" },
  { key: "comment", label: "Comment", width: "200px" },
  { key: "subdomain", label: "Subdomain" },
  { key: "port", label: "Port", width: "70px" },
  { key: "git", label: "Updates", width: "180px" },
  { key: "status", label: "Status", width: "160px" },
  { key: "actions", label: "", width: "150px" },
];

function buildAppRow(
  a: AppRow,
  gitStatuses: Map<string, Promise<GitStatusResp | undefined>>,
  imageStatuses: Map<string, Promise<DockerImageStatus | undefined>>,
  comments: Record<string, string>,
  folderMeta: {
    currentFolderId: number | null;
    folders: { id: number; name: string }[];
  } | null,
  autoCheck: boolean,
) {
  const isExternal = a.kind === "external";
  const isDocker = a.runtime === "docker";
  const isImageApp = isDocker && !a.docker_build;
  const hasUnit = !!a.active;
  const statusText = a.sub || a.active || (isExternal ? "no unit" : "unknown");
  const updatesCell = autoCheck && isImageApp ? (
    <ImageStatusSlot appName={a.name} status={imageStatuses.get(a.name) ?? Promise.resolve(undefined)} />
  ) : autoCheck ? (
    <GitStatusSlot
      appName={a.name}
      status={gitStatuses.get(a.name) ?? Promise.resolve(undefined)}
      isExternal={isExternal}
      docker={!!a.docker_build}
    />
  ) : isExternal ? (
    <span className={styles.muted}>—</span>
  ) : (
    <CheckStatusCell
      appName={a.name}
      imageApp={isImageApp}
      docker={a.docker_build}
      updateAction={updateAppAction}
      refreshGitAction={refreshGitStatusAction}
      refreshImageAction={refreshImageStatusAction}
    />
  );
  return {
    _key: a.name,
    select: isExternal ? <span /> : <SelectAppBox appName={a.name} />,
    name: (
      <Link href={`/apps/${encodeURIComponent(a.name)}`}>
        <strong style={{ whiteSpace: "nowrap" }}>{a.name}</strong>
      </Link>
    ),
    comment: (
      <CommentCell
        appName={a.name}
        comment={comments[a.name] ?? ""}
        saveAction={setAppCommentAction}
      />
    ),
    subdomain: a.subdomain ? (
      <a
        href={`https://${a.subdomain}`}
        target="_blank"
        rel="noopener noreferrer"
        className={styles.code}
        title={`Open https://${a.subdomain} in a new tab`}
      >
        {a.subdomain}
      </a>
    ) : isExternal ? (
      <span className={styles.code}>-</span>
    ) : (
      <span title="Unassigned - stopped until a routing slot is picked on the app page">
        <StatusBadge text="no domain" tone="warn" />
      </span>
    ),
    port: a.port || "-",
    git: isExternal ? (
      updatesCell
    ) : (
      <QueueAwareUpdates appName={a.name}>{updatesCell}</QueueAwareUpdates>
    ),
    status: <StatusBadge text={statusText} />,
    actions: isExternal ? (
      hasUnit ? (
        <div style={{ display: "flex", gap: 6 }}>
          <ActionForm action={restartExternalAppAction.bind(null, a.name)}>
            <button type="submit" className={styles.btnGhost}>
              Restart
            </button>
          </ActionForm>
          <Link
            href={`/apps/${encodeURIComponent(a.name)}`}
            className={styles.btnGhost}
          >
            Open
          </Link>
        </div>
      ) : (
        <Link
          href={`/apps/${encodeURIComponent(a.name)}`}
          className={styles.btnGhost}
          title="Set up panel management for this folder"
        >
          Open
        </Link>
      )
    ) : (
      <div style={{ display: "flex", gap: 6, justifyContent: "flex-end" }}>
        <Link
          href={`/apps/${encodeURIComponent(a.name)}`}
          className={styles.btnGhost}
        >
          Open
        </Link>
        {folderMeta && (
          <MoveToFolderButton
            appName={a.name}
            currentFolderId={folderMeta.currentFolderId}
            folders={folderMeta.folders}
            moveAction={setAppFolderAction.bind(null, a.name)}
          />
        )}
      </div>
    ),
  };
}

async function CheckedQuickInstallStrip({
  recipes,
  stripProps,
}: {
  recipes: ReturnType<typeof agent.quickInstall.list>;
  stripProps: Omit<React.ComponentProps<typeof QuickInstallStrip>, "recipes">;
}) {
  return <QuickInstallStrip recipes={await recipes} {...stripProps} />;
}

export default async function AppsPage({
  searchParams,
}: {
  searchParams: Promise<{ folder_left?: string | string[] }>;
}) {
  await requireSession();
  const left = (await searchParams).folder_left;
  const folderLeft = typeof left === "string" && isAppName(left) ? left : null;
  const [autoCheck, n8nAutoCheck] = await Promise.all([
    getAutoCheckUpdates(),
    getN8nAutoCheck(),
  ]);

  const [appList, recipes, addr, folders, folderAssignments, tsStatus, session, comments, updateQueue] = await Promise.all([
    agent.apps.list().catch(() => null),
    agent.quickInstall.list({ checkUpdates: false }).catch(() => []),
    getServerAddress(),
    listAppFolders(),
    listAppFolderAssignments(),
    agent.tailscale.status().catch(() => null),
    getSession(),
    listAppComments(),
    agent.apps.updateQueue().catch(() => null),
  ]);
  const apps = appList ?? [];
  const serverAddress = addr.domain ?? addr.ip ?? null;
  const checkedRecipes = n8nAutoCheck
    ? agent.quickInstall.list({ checkUpdates: true }).catch(() => recipes)
    : null;
  const tailscale = recipes.some((r) => r.slug === "tailscale" && r.installed)
    ? { card: tailscaleCard(tsStatus), canManage: session?.role === "admin" }
    : null;

  const gitStatuses = new Map<string, Promise<GitStatusResp | undefined>>();
  const imageStatuses = new Map<string, Promise<DockerImageStatus | undefined>>();
  if (autoCheck) {
    for (const a of apps) {
      if (a.runtime === "docker" && !a.docker_build) {
        imageStatuses.set(a.name, agent.apps.imageStatus(a.name).catch(() => undefined));
      } else if (a.kind !== "external" && a.source_dir) {
        gitStatuses.set(a.name, agent.apps.gitStatus(a.name).catch(() => undefined));
      }
    }
  }

  const orphans = apps.filter(
    (a) =>
      a.kind !== "external" &&
      !(a.runtime === "docker" && !a.docker_build) &&
      (a.source_dir_state === "missing" || a.source_dir_state === "empty"),
  );

  const stripProps = {
    serverAddress: serverAddress,
    installAction: quickInstallAction,
    bindAction: setBindAction,
    getRoundcubeSettings: getRoundcubeSettingsAction,
    updateRoundcubeSettings: updateRoundcubeSettingsAction,
    getN8nSettings: getN8nSettingsAction,
    updateN8nSettings: updateN8nSettingsAction,
    updateN8n: updateN8nAction,
    n8nAutoCheck: n8nAutoCheck,
    setN8nAutoCheck: setN8nAutoCheckAction,
    getPhpMyAdminSettings: getPhpMyAdminSettingsAction,
    updatePhpMyAdminSettings: updatePhpMyAdminSettingsAction,
    showRouteButton: false,
    tailscale: tailscale,
  };

  const panelApps = apps.filter((a) => a.kind !== "external");
  const externalApps = apps.filter((a) => a.kind === "external");
  const folderList = folders.map((f) => ({ id: f.id, name: f.name }));
  const isAdmin = session?.role === "admin";
  const columns = isAdmin ? [SELECT_COLUMN, ...COLUMNS] : COLUMNS;
  const queueRunning = updateQueue?.running ?? false;

  const inFolder = (folderId: number) =>
    panelApps.filter((a) => folderAssignments[a.name] === folderId);
  const ungrouped = panelApps.filter(
    (a) =>
      folderAssignments[a.name] === null ||
      folderAssignments[a.name] === undefined,
  );

  const content = (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Apps</h1>
          <div className={styles.subtitle}>
            Node.js apps and Docker images, managed by systemd, served by nginx.
          </div>
          <AutoUpdateCheckToggle
            enabled={autoCheck}
            action={setAutoCheckUpdatesAction}
          />
        </div>
        <div className={styles.actions}>
          <NewFolderButton action={createAppFolderAction} />
          {isAdmin && (
            <>
              <UpdateSelectedButton validNames={panelApps.map((a) => a.name)} running={queueRunning} />
              <UpdateAllButton running={queueRunning} appCount={panelApps.length} />
            </>
          )}
          <DeployMethodButton />
        </div>
      </div>

      {folderLeft && (
        <div className={styles.notice} role="status" style={{ marginBottom: 16 }}>
          <strong>{folderLeft}</strong> was deleted, but its folder could not be removed and is
          still on the server. If you no longer need it, remove it under{" "}
          <Link href="/files">Files</Link>.
        </div>
      )}

      <UpdateQueueStrip
        dismissedTaskId={getSetting("apps.update_all_dismissed", "")}
        canManage={session?.role === "admin"}
      />

      {orphans.length > 0 && (
        <div
          style={{
            marginBottom: 16,
            padding: "10px 14px",
            background: "rgba(255, 196, 0, 0.08)",
            border: "1px solid rgba(255, 196, 0, 0.32)",
            borderRadius: 8,
            fontSize: 13,
            display: "flex",
            alignItems: "flex-start",
            gap: 10,
          }}
        >
          <span style={{ fontSize: 18, lineHeight: 1 }}>⚠️</span>
          <div>
            <strong>
              {orphans.length === 1
                ? `1 app has no source code on disk`
                : `${orphans.length} apps have no source code on disk`}
            </strong>{" "}
            ({orphans.map((a) => a.name).join(", ")}). Their systemd unit
            won&apos;t start until code is back in place: re-deploy each one under
            the same name from <strong>+ Deploy app</strong> (the pull stage clones
            into the empty folder), or copy the code back into its folder.
          </div>
        </div>
      )}

      {!appList ? (
        <ReadFailed what="The apps" />
      ) : panelApps.length === 0 && externalApps.length === 0 && folders.length === 0 ? (
        <div className={styles.empty}>
          No apps deployed yet. Click <strong>+ Deploy app</strong> to add one.
        </div>
      ) : (
        <>
          {folders.map((f) => {
            const folderApps = inFolder(f.id);
            return (
              <AppFolderSection
                key={f.id}
                folder={{ id: f.id, name: f.name, collapsed: f.collapsed }}
                columns={columns}
                rows={folderApps.map((a) =>
                  buildAppRow(
                    a,
                    gitStatuses,
                    imageStatuses,
                    comments,
                    { currentFolderId: f.id, folders: folderList },
                    autoCheck,
                  ),
                )}
                empty="No apps in this folder. Use the folder picker on any panel-managed app to move it here."
                renameAction={renameAppFolderAction.bind(null, f.id)}
                deleteAction={deleteAppFolderAction.bind(null, f.id)}
                toggleCollapsedAction={toggleAppFolderCollapsedAction.bind(null, f.id)}
              />
            );
          })}

          {(ungrouped.length > 0 || folders.length === 0) && (
            <AppFolderSection
              folder={null}
              fallbackLabel="Ungrouped"
              columns={columns}
              rows={ungrouped.map((a) =>
                buildAppRow(
                  a,
                  gitStatuses,
                  imageStatuses,
                  comments,
                  { currentFolderId: null, folders: folderList },
                  autoCheck,
                ),
              )}
              empty={
                folders.length === 0
                  ? "No panel-managed apps yet. Click + Deploy app to add one."
                  : "Every panel-managed app is in a folder."
              }
            />
          )}

          {externalApps.length > 0 && (
            <AppFolderSection
              folder={null}
              fallbackLabel="External"
              columns={columns}
              rows={externalApps.map((a) =>
                buildAppRow(a, gitStatuses, imageStatuses, comments, null, autoCheck),
              )}
              empty="No external apps."
            />
          )}
        </>
      )}

      <div style={{ marginTop: 24 }}>
        {n8nAutoCheck ? (
          <Suspense fallback={<QuickInstallStrip recipes={recipes} {...stripProps} />}>
            <CheckedQuickInstallStrip recipes={checkedRecipes!} stripProps={stripProps} />
          </Suspense>
        ) : (
          <QuickInstallStrip recipes={recipes} {...stripProps} />
        )}
      </div>
    </div>
  );
  return (
    <UpdateQueueProvider initial={updateQueue}>
      {isAdmin ? <AppSelectionProvider>{content}</AppSelectionProvider> : content}
    </UpdateQueueProvider>
  );
}
