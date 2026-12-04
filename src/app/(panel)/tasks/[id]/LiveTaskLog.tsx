"use client";

import { useRouter } from "next/navigation";
import TaskProgress from "@/components/TaskProgress/TaskProgress";

export default function LiveTaskLog({ taskId }: { taskId: string }) {
  const router = useRouter();
  return <TaskProgress taskId={taskId} onComplete={() => router.refresh()} />;
}
