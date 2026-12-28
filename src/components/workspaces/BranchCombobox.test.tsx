import { afterEach, describe, expect, it } from "bun:test";
import { createElement, useState } from "react";
import { flushSync } from "react-dom";
import { mountForInteraction, renderToHtml, typeInto } from "../../test/render";
import BranchCombobox, { filterBranches } from "./BranchCombobox";

const branches = ["main", "feature/login", "feature/logout", "release-1.2"];

describe("BranchCombobox", () => {
  it("renders a typeable input defaulting to the New branch placeholder", async () => {
    const html = await renderToHtml(
      createElement(BranchCombobox, { branches, value: "", onChange: () => {} }),
    );
    expect(html).toContain('role="combobox"');
    expect(html).toContain('placeholder="New branch"');
  });

  it("shows the committed branch as the input value", async () => {
    const html = await renderToHtml(
      createElement(BranchCombobox, { branches, value: "main", onChange: () => {} }),
    );
    expect(html).toContain('value="main"');
  });

  it.each(["loading", "error"] as const)("stays typeable in the %s state", async (state) => {
    const html = await renderToHtml(
      createElement(BranchCombobox, { branches: state, value: "pasted", onChange: () => {} }),
    );
    expect(html).not.toContain("disabled");
    expect(html).toContain('value="pasted"');
  });
});

/** Holds its own value, as the form does. */
function Field({
  list,
  onCommit,
  onSetter,
}: {
  list: string[] | "loading";
  onCommit: (value: string) => void;
  onSetter: (set: (next: string[]) => void) => void;
}) {
  const [value, setValue] = useState("");
  const [shown, setShown] = useState(list);
  onSetter(setShown);
  return (
    <BranchCombobox
      branches={shown}
      value={value}
      onChange={(next) => {
        onCommit(next);
        setValue(next);
      }}
    />
  );
}

describe("BranchCombobox typing", () => {
  let unmount: (() => void) | null = null;
  afterEach(() => {
    unmount?.();
    unmount = null;
  });

  /** Mounts the field holding its own value, as the form does. */
  async function mountField(list: string[] | "loading") {
    const committed: string[] = [];
    let arrive: (next: string[]) => void = () => {};
    const mounted = await mountForInteraction(
      <Field
        list={list}
        onCommit={(next) => committed.push(next)}
        onSetter={(set) => {
          arrive = set;
        }}
      />,
    );
    unmount = mounted.unmount;
    const input = mounted.host.querySelector("input")!;
    return {
      input,
      committed,
      host: mounted.host,
      arrive: (next: string[]) => flushSync(() => arrive(next)),
    };
  }

  const press = (input: HTMLInputElement, key: string) =>
    flushSync(() => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    });

  it("keeps a name that matches no branch through Enter and blur", async () => {
    const { input, committed } = await mountField(branches);
    input.focus();
    flushSync(() => typeInto(input, "not-listed"));
    press(input, "Enter");
    flushSync(() => input.blur());
    expect(input.value).toBe("not-listed");
    expect(committed[committed.length - 1]).toBe("not-listed");
  });

  it("keeps the typed text on Enter when branches match it", async () => {
    const { input } = await mountField(branches);
    input.focus();
    flushSync(() => typeInto(input, "feature/log"));
    press(input, "Enter");
    expect(input.value).toBe("feature/log");
  });

  it("picks the suggestion the arrow keys highlight", async () => {
    const { input } = await mountField(branches);
    input.focus();
    flushSync(() => typeInto(input, "logout"));
    press(input, "ArrowDown");
    press(input, "ArrowDown");
    press(input, "Enter");
    expect(input.value).toBe("feature/logout");
  });

  it("lists every branch when reopened on a picked one", async () => {
    const { input, host } = await mountField(branches);
    input.focus();
    flushSync(() => typeInto(input, "logout"));
    const option = host.querySelectorAll('[role="option"]')[1]!;
    flushSync(() => {
      option.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
    });
    expect(input.value).toBe("feature/logout");
    flushSync(() => input.blur());
    flushSync(() => input.focus());
    expect(host.querySelectorAll('[role="option"]')).toHaveLength(branches.length + 1);
  });

  it("takes typed text while branches are still loading", async () => {
    const { input, host, arrive } = await mountField("loading");
    input.focus();
    flushSync(() => typeInto(input, "pasted"));
    press(input, "ArrowDown");
    press(input, "Enter");
    expect(input.value).toBe("pasted");
    expect(host.querySelector('[role="listbox"]')).toBeNull();

    // An arrow pressed before the list arrived must not leave a row highlighted.
    press(input, "ArrowDown");
    arrive(branches);
    press(input, "Enter");
    expect(input.value).toBe("pasted");
  });
});

describe("filterBranches", () => {
  it("always offers the New branch reset first", () => {
    const [first] = filterBranches(branches, "");
    expect(first).toEqual({ label: "New branch", value: "" });
  });

  it("lists every branch when the query is empty", () => {
    const opts = filterBranches(branches, "");
    expect(opts.map((o) => o.value)).toEqual(["", ...branches]);
  });

  it("filters to branches matching the typed text, case-insensitively", () => {
    const opts = filterBranches(branches, "LOGIN");
    expect(opts.map((o) => o.value)).toEqual(["", "feature/login"]);
  });

  it("matches on a substring anywhere in the name", () => {
    const opts = filterBranches(branches, "feature/log");
    expect(opts.map((o) => o.value)).toEqual(["", "feature/login", "feature/logout"]);
  });

  it("returns only the reset when nothing matches", () => {
    const opts = filterBranches(branches, "nope");
    expect(opts.map((o) => o.value)).toEqual([""]);
  });

  it("treats a whitespace-only query as no search and lists everything", () => {
    const opts = filterBranches(branches, "   ");
    expect(opts.map((o) => o.value)).toEqual(["", ...branches]);
  });

  it("trims surrounding whitespace before matching", () => {
    const opts = filterBranches(branches, "  login  ");
    expect(opts.map((o) => o.value)).toEqual(["", "feature/login"]);
  });

  it("treats loading/error sentinels as an empty branch list", () => {
    expect(filterBranches("loading", "x")).toEqual([{ label: "New branch", value: "" }]);
    expect(filterBranches("error", "")).toEqual([{ label: "New branch", value: "" }]);
  });
});
