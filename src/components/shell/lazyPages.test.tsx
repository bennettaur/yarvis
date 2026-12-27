import { afterEach, describe, expect, it } from "bun:test";
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { createElement, Suspense } from "react";
import { firstPaintOf, mountForInteraction, waitFor } from "../../test/render";
import { lazyPage, PAGES, preloadPagesWhenIdle } from "./lazyPages";

const Page = ({ name }: { name: string }) => <p>page {name}</p>;

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});

async function mount(Lazy: ReturnType<typeof lazyPage<{ name: string }>>) {
  const fallback = <p>fallback</p>;
  const mounted = await mountForInteraction(
    createElement(Suspense, { fallback }, <Lazy name="one" />),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

describe("lazyPage", () => {
  it("imports the page when first shown", async () => {
    let imports = 0;
    const Lazy = lazyPage(async () => {
      imports++;
      return { default: Page };
    });
    expect(imports).toBe(0);
    const host = await mount(Lazy);
    await waitFor(() => host.textContent === "page one", "the page");
  });

  it("renders a preloaded page without the fallback", async () => {
    const Lazy = lazyPage(async () => ({ default: Page }));
    await Lazy.preload();
    // The first frame, before anything suspended could resolve.
    const painted = firstPaintOf(
      createElement(Suspense, { fallback: "fallback" }, <Lazy name="one" />),
    );
    unmount = painted.unmount;
    expect(painted.text).toBe("page one");
  });

  it("keeps a mounted page when a preload finishes", async () => {
    const Lazy = lazyPage(async () => ({ default: Page }));
    const element = () => createElement(Suspense, { fallback: "fallback" }, <Lazy name="one" />);
    const mounted = await mountForInteraction(element());
    unmount = mounted.unmount;
    await waitFor(() => mounted.host.querySelector("p") !== null, "the page");
    const shown = mounted.host.querySelector("p");
    await Lazy.preload();
    mounted.rerender(element());
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mounted.host.querySelector("p")).toBe(shown);
  });

  it("offers a reload when the chunk can't be imported", async () => {
    const Lazy = lazyPage<{ name: string }>(() =>
      Promise.reject(new TypeError("Failed to fetch dynamically imported module")),
    );
    // A preload that fails says nothing; opening the page reports it.
    await Lazy.preload();
    const host = await mount(Lazy);
    await waitFor(() => host.textContent?.includes("Reload") ?? false, "the reload offer");
    expect(host.textContent).toContain("couldn't be loaded");
  });

  it("preloads every page in turn once idle", async () => {
    const started: number[] = [];
    let finishFirst = () => {};
    const first = new Promise<void>((resolve) => {
      finishFirst = resolve;
    });
    const page = (n: number, done: Promise<void>) => ({
      preload: () => {
        started.push(n);
        return done;
      },
    });
    const cancel = preloadPagesWhenIdle([page(1, first), page(2, Promise.resolve())]);
    expect(started).toEqual([]);
    await waitFor(() => started.length === 1, "the first preload", 4_000);
    expect(started).toEqual([1]);
    finishFirst();
    await waitFor(() => started.length === 2, "the second preload");
    cancel();
  });

  it("preloads nothing once cancelled before idle", () => {
    let idle: IdleRequestCallback | undefined;
    const original = {
      requestIdleCallback: window.requestIdleCallback,
      cancelIdleCallback: window.cancelIdleCallback,
    };
    window.requestIdleCallback = (callback) => {
      idle = callback;
      return 1;
    };
    window.cancelIdleCallback = () => {
      idle = undefined;
    };
    try {
      preloadPagesWhenIdle([])();
      expect(idle).toBeUndefined();
    } finally {
      window.requestIdleCallback = original.requestIdleCallback;
      window.cancelIdleCallback = original.cancelIdleCallback;
    }
  });
});

/** Every file `entry` pulls into its own chunk, following static imports only. */
function eagerFiles(entry: string): Set<string> {
  const transpiler = new Bun.Transpiler({ loader: "tsx" });
  const seen = new Set([entry]);
  // A Set's iteration reaches what is added while it runs.
  for (const file of seen) {
    for (const { kind, path } of transpiler.scanImports(readFileSync(file, "utf8"))) {
      if (kind !== "import-statement" || !path.startsWith(".")) continue;
      const base = resolve(dirname(file), path);
      const target = ["", ".ts", ".tsx", "/index.ts", "/index.tsx"]
        .map((ext) => base + ext)
        .find((p) => existsSync(p) && statSync(p).isFile());
      if (target && /\.tsx?$/.test(target)) seen.add(target);
    }
  }
  return seen;
}

it("keeps every lazy page out of the entry chunk", () => {
  const list = resolve(import.meta.dir, "lazyPages.tsx");
  const eager = eagerFiles(resolve(import.meta.dir, "../../main.tsx"));
  expect(eager).toContain(list);
  const pages = [...readFileSync(list, "utf8").matchAll(/import\("([^"]+)"\)/g)].map(
    ([, path]) => `${resolve(import.meta.dir, path)}.tsx`,
  );
  // A page left out of PAGES would never be preloaded.
  expect(pages).toHaveLength(PAGES.length);
  expect(pages.filter((page) => !existsSync(page) || eager.has(page))).toEqual([]);
});
