import { useEffect, useState } from "react";
import { refKey } from "../../lib/pr/ref";
import type { PrRef } from "../../lib/pr/types";
import { findWorkspaceForPr, type WorkspaceForPr } from "../../lib/workspaces";

/** The Yarvis workspace the PR is connected to; null while looking and when there is none. */
export function useLinkedWorkspace(prRef: PrRef): WorkspaceForPr | null {
  const [workspace, setWorkspace] = useState<WorkspaceForPr | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on ref identity, not the unstable ref object
  useEffect(() => {
    let live = true;
    setWorkspace(null);
    findWorkspaceForPr(prRef)
      .then((w) => live && setWorkspace(w))
      .catch(() => live && setWorkspace(null));
    return () => {
      live = false;
    };
  }, [refKey(prRef)]);
  return workspace;
}
