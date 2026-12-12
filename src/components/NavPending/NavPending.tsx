"use client";

import { createContext, useCallback, useContext, useEffect, useState } from "react";
import SkeletonPage from "@/components/SkeletonPage/SkeletonPage";

type Ctx = { pending: boolean; report: (on: boolean) => void };

const NavPendingContext = createContext<Ctx>({ pending: false, report: () => {} });

export function NavPendingProvider({ children }: { children: React.ReactNode }) {
  const [count, setCount] = useState(0);
  const report = useCallback((on: boolean) => {
    setCount((c) => Math.max(0, c + (on ? 1 : -1)));
  }, []);
  return (
    <NavPendingContext.Provider value={{ pending: count > 0, report }}>
      {children}
    </NavPendingContext.Provider>
  );
}

export function useReportNavPending(pending: boolean) {
  const { report } = useContext(NavPendingContext);
  useEffect(() => {
    if (!pending) return;
    report(true);
    return () => report(false);
  }, [pending, report]);
}

export function NavPendingContent({ children }: { children: React.ReactNode }) {
  const { pending } = useContext(NavPendingContext);
  return (
    <>
      {pending && (
        <div role="status" aria-live="polite" aria-label="Loading page">
          <SkeletonPage />
        </div>
      )}
      <div style={{ display: pending ? "none" : "contents" }}>
        {children}
      </div>
    </>
  );
}
