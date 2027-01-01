import { afterEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import { nativeInvoke } from "../test/nativeInvoke";
import { mountForInteraction, typeInto, waitFor } from "../test/render";

let rejectSave = false;
const animationSaves: unknown[] = [];
const sizeSaves: unknown[] = [];

mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: { value?: unknown }) => {
    const saves = ["set_color_theme", "set_attention_animation", "set_terminal_font_size"];
    if (saves.includes(command) && rejectSave) throw new Error("disk full");
    if (command === "set_terminal_font_size") {
      sizeSaves.push(args?.value);
      return;
    }
    if (command === "set_attention_animation") animationSaves.push(args?.value);
    return nativeInvoke(command);
  },
}));

const { getColorTheme, setColorTheme } = await import("../lib/theme");
const { getAttentionAnimation, loadAttentionAnimation } = await import("../lib/attentionAnimation");
const { getTerminalFontSize, loadTerminalFontSize } = await import("../lib/terminalFont");
const AppearanceSection = (await import("./AppearanceSection")).default;

let unmount: (() => void) | null = null;
afterEach(async () => {
  unmount?.();
  unmount = null;
  rejectSave = false;
  await setColorTheme("default");
  loadAttentionAnimation(null);
  animationSaves.length = 0;
  loadTerminalFontSize(null);
  sizeSaves.length = 0;
});

function choose(select: HTMLSelectElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(select, value);
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

describe("AppearanceSection", () => {
  it("offers both themes and shows the current one", async () => {
    await setColorTheme("palenight");
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    const select = mounted.host.querySelector("select") as HTMLSelectElement;
    expect([...select.options].map((o) => o.textContent)).toEqual(["Default", "Palenight"]);
    expect(select.value).toBe("palenight");
  });

  it("says so when the theme applied but couldn't be saved", async () => {
    rejectSave = true;
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    choose(mounted.host.querySelector("select") as HTMLSelectElement, "palenight");
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(getColorTheme()).toBe("palenight");
    expect(mounted.host.textContent).toContain("couldn't be saved");
  });

  const mountSize = async () => {
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    const field = mounted.host.querySelector('input[type="number"]') as HTMLInputElement;
    const leave = () => field.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
    return { host: mounted.host, field, leave };
  };

  it("applies a typed terminal text size once it is a whole size, and resets it", async () => {
    loadTerminalFontSize(12);
    const { host, field } = await mountSize();
    expect(field.value).toBe("12");

    typeInto(field, "1");
    await waitFor(() => field.value === "1", "the half-typed size");
    expect(getTerminalFontSize()).toBe(12);
    typeInto(field, "14");
    await waitFor(() => sizeSaves.length === 1, "the save");
    expect(getTerminalFontSize()).toBe(14);

    const reset = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Reset"),
    );
    reset?.click();
    await waitFor(() => sizeSaves.length === 2, "the reset to be saved");
    expect(getTerminalFontSize()).toBe(16);
    expect(sizeSaves).toEqual([14, null]);
  });

  it("brings a terminal text size outside the range back into it on leaving the field", async () => {
    const { field, leave } = await mountSize();
    typeInto(field, "99");
    await waitFor(() => field.value === "99", "the typed size");
    expect(getTerminalFontSize()).toBe(16);
    leave();
    await waitFor(() => field.value === "32", "the clamped size");
    expect(getTerminalFontSize()).toBe(32);
  });

  it("keeps the terminal text size when the field is left empty", async () => {
    loadTerminalFontSize(12);
    const { field, leave } = await mountSize();
    typeInto(field, "");
    await waitFor(() => field.value === "", "the emptied field");
    leave();
    await waitFor(() => field.value === "12", "the size to come back");
    expect(sizeSaves).toEqual([]);
  });

  it("says so when the terminal text size applied but couldn't be saved", async () => {
    rejectSave = true;
    const { host, field, leave } = await mountSize();
    typeInto(field, "14");
    await waitFor(() => !!host.textContent?.includes("couldn't be saved"), "the error");
    expect(getTerminalFontSize()).toBe(14);

    leave();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(host.textContent).toContain("couldn't be saved");
  });

  it("turns the attention animation off and back on, storing off as false and on as the default", async () => {
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    const box = mounted.host.querySelector('input[type="checkbox"]') as HTMLInputElement;
    expect(box.checked).toBe(true);

    box.click();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(getAttentionAnimation()).toBe(false);
    expect(box.checked).toBe(false);

    box.click();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(getAttentionAnimation()).toBe(true);
    expect(animationSaves).toEqual([false, null]);
  });

  it("shows the animation as off when it was stored off", async () => {
    loadAttentionAnimation(false);
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    const box = mounted.host.querySelector('input[type="checkbox"]') as HTMLInputElement;
    expect(box.checked).toBe(false);
  });

  it("says so when the animation toggled but couldn't be saved", async () => {
    rejectSave = true;
    const mounted = await mountForInteraction(createElement(AppearanceSection));
    unmount = mounted.unmount;
    (mounted.host.querySelector('input[type="checkbox"]') as HTMLInputElement).click();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(getAttentionAnimation()).toBe(false);
    expect(mounted.host.textContent).toContain("couldn't be saved");
  });
});
