import { afterEach, describe, expect, it } from "bun:test";
import { ACTIVE_TAB_KEY, savedTab } from "./nav";

afterEach(() => localStorage.clear());

describe("savedTab", () => {
  it("reopens the page the user left", () => {
    localStorage.setItem(ACTIVE_TAB_KEY, "prs");
    expect(savedTab()).toBe("prs");
  });

  it("opens Chat when nothing is saved", () => {
    expect(savedTab()).toBe("chat");
  });

  it("opens Chat when the saved page no longer exists", () => {
    localStorage.setItem(ACTIVE_TAB_KEY, "dashboard");
    expect(savedTab()).toBe("chat");
  });
});
