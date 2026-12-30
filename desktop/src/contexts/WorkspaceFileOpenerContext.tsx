import { createContext, useContext, type ReactNode } from "react";
import type { WorkspaceFileStatStore } from "../lib/workspaceFileStat";

export interface OpenWorkspaceFileOptions {
  line?: number;
}

export interface WorkspaceFileOpener {
  threadId: string;
  workspaceRoot: string | null;
  preferredWorktree: string | null;
  statStore: WorkspaceFileStatStore;
  openFile: (relPath: string, options?: OpenWorkspaceFileOptions) => void;
}

const WorkspaceFileOpenerContext = createContext<WorkspaceFileOpener | null>(null);

export function WorkspaceFileOpenerProvider({
  value,
  children,
}: {
  value: WorkspaceFileOpener | null;
  children: ReactNode;
}) {
  return (
    <WorkspaceFileOpenerContext.Provider value={value}>
      {children}
    </WorkspaceFileOpenerContext.Provider>
  );
}

export function useOptionalWorkspaceFileOpener(): WorkspaceFileOpener | null {
  return useContext(WorkspaceFileOpenerContext);
}
