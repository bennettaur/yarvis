import { afterEach, describe, expect, it } from "bun:test";
import {
  forgetPlace,
  MAX_RECENT_PLACES,
  placeOnScreen,
  recentPlaces,
  visitPlace,
} from "./recentPlaces";

afterEach(() => {
  visitPlace(null);
  localStorage.removeItem("yarvis.recentPlaces");
});

describe("recentPlaces", () => {
  it("keeps the most recent visit first, without duplicates", () => {
    visitPlace({ kind: "workspace", id: "a" });
    visitPlace({ kind: "review", id: "r" });
    visitPlace({ kind: "workspace", id: "a" });
    expect(recentPlaces()).toEqual([
      { kind: "workspace", id: "a" },
      { kind: "review", id: "r" },
    ]);
  });

  it("tells a workspace and a review workspace with the same id apart", () => {
    visitPlace({ kind: "workspace", id: "x" });
    visitPlace({ kind: "review", id: "x" });
    expect(recentPlaces()).toHaveLength(2);
  });

  it("stops at the cap", () => {
    for (let i = 0; i < MAX_RECENT_PLACES + 5; i++) visitPlace({ kind: "workspace", id: `${i}` });
    expect(recentPlaces()).toHaveLength(MAX_RECENT_PLACES);
    expect(recentPlaces()[0]).toEqual({ kind: "workspace", id: `${MAX_RECENT_PLACES + 4}` });
  });

  it("tracks the place on screen and keeps the history when it closes", () => {
    visitPlace({ kind: "workspace", id: "a" });
    expect(placeOnScreen()).toEqual({ kind: "workspace", id: "a" });
    visitPlace(null);
    expect(placeOnScreen()).toBeNull();
    expect(recentPlaces()).toEqual([{ kind: "workspace", id: "a" }]);
  });

  it("forgets a place that is gone", () => {
    visitPlace({ kind: "workspace", id: "a" });
    visitPlace({ kind: "review", id: "r" });
    forgetPlace({ kind: "review", id: "r" });
    expect(recentPlaces()).toEqual([{ kind: "workspace", id: "a" }]);
    expect(placeOnScreen()).toBeNull();
  });

  it("ignores stored junk rather than failing", () => {
    localStorage.setItem("yarvis.recentPlaces", '[{"kind":"nope"},{"kind":"review","id":"r"}]');
    expect(recentPlaces()).toEqual([{ kind: "review", id: "r" }]);
    localStorage.setItem("yarvis.recentPlaces", "not json");
    expect(recentPlaces()).toEqual([]);
  });
});
