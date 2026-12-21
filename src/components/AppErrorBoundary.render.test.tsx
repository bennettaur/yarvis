import { afterEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { mountForInteraction } from "../test/render";
import AppErrorBoundary from "./AppErrorBoundary";

function Broken(): never {
  throw new Error("Cannot read properties of undefined");
}

let unmount = () => {};
afterEach(() => unmount());

describe("AppErrorBoundary", () => {
  it("replaces a crashed tree with the error, Reload and Report this error", async () => {
    // React and the boundary both log the caught error; keep the run's output clean.
    const quiet = spyOn(console, "error").mockImplementation(() => {});
    const mounted = await mountForInteraction(
      createElement(AppErrorBoundary, null, createElement(Broken)),
    );
    unmount = mounted.unmount;
    quiet.mockRestore();
    const text = mounted.host.textContent ?? "";
    expect(text).toContain("Something went wrong");
    expect(text).toContain("Cannot read properties of undefined");
    const labels = Array.from(mounted.host.querySelectorAll("button")).map((b) => b.textContent);
    expect(labels).toContain("Reload");
    expect(labels).toContain("Report this error");
  });

  it("renders its children when nothing throws", async () => {
    const mounted = await mountForInteraction(
      createElement(AppErrorBoundary, null, createElement("p", null, "all good")),
    );
    unmount = mounted.unmount;
    expect(mounted.host.textContent).toBe("all good");
  });
});
