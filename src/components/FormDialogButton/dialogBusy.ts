"use client";

import { createContext, useContext, useEffect } from "react";

export const DialogBusyContext = createContext<(busy: boolean) => void>(() => {});

export function useDialogBusy(busy: boolean): void {
  const report = useContext(DialogBusyContext);
  useEffect(() => {
    report(busy);
    return () => report(false);
  }, [report, busy]);
}
