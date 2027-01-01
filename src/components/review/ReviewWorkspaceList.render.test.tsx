import { afterEach, describe, it } from "bun:test";
import { clearResourceCache, primeCache } from "../../lib/resourceCache";
import type { ReviewWorkspaceSummary } from "../../lib/reviewWorkspaces/api";
import { REVIEW_WORKSPACES_KEY } from "../../lib/reviewWorkspaces/cache";
import { mountForInteraction, waitFor } from "../../test/render";
import ReviewWorkspaceList from "./ReviewWorkspaceList";

let unmount = () => {};
afterEach(() => {
  unmount();
  clearResourceCache();
});

describe("ReviewWorkspaceList", () => {
  it("returns focus to the Archive button when archiving is cancelled", async () => {
    primeCache(REVIEW_WORKSPACES_KEY, [
      {
        id: "ws",
        name: "Cache review",
        status: "active",
        createdAt: "2027-01-01T00:00:00Z",
        lastOpenedAt: null,
        prs: [],
      } as unknown as ReviewWorkspaceSummary,
    ]);
    const mounted = await mountForInteraction(<ReviewWorkspaceList onSelect={() => {}} />);
    unmount = mounted.unmount;
    const button = (label: string) =>
      [...mounted.host.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);
    await waitFor(() => button("Archive") !== undefined, "the list");
    const archive = button("Archive") as HTMLButtonElement;
    archive.click();
    await waitFor(() => document.activeElement === button("Cancel"), "Cancel to take focus");
    button("Cancel")?.click();
    await waitFor(() => document.activeElement === archive, "focus on Archive");
  });
});
