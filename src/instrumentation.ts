export async function register() {
  if (process.env.NEXT_RUNTIME !== "nodejs" || process.env.NEXT_PHASE === "phase-production-build") return;
  const { startHeartbeat } = await import("./lib/networks/heartbeat");
  startHeartbeat();
  const { startTransfers } = await import("./lib/transfers/flow");
  startTransfers();
  const { startHousekeeping } = await import("./lib/housekeeping");
  startHousekeeping();
}
