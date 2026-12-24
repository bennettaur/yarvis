import { afterEach, describe, expect, it } from "bun:test";
import { isPageKey, isWriting } from "./usePageKeys";

afterEach(() => {
  document.body.replaceChildren();
});

/** Whether `key` pressed on the element `html` starts with counts as the page's. */
function pressOn(html: string, init: KeyboardEventInit = {}): boolean {
  document.body.innerHTML = html;
  let result = false;
  const listener = (e: KeyboardEvent) => {
    result = isPageKey(e);
  };
  window.addEventListener("keydown", listener);
  (document.querySelector("[data-target]") ?? document.body).dispatchEvent(
    new KeyboardEvent("keydown", { key: "j", bubbles: true, ...init }),
  );
  window.removeEventListener("keydown", listener);
  return result;
}

describe("isPageKey", () => {
  it("takes keys pressed on the page, a button or a checkbox", () => {
    expect(pressOn("")).toBe(true);
    expect(pressOn("<button data-target></button>")).toBe(true);
    expect(pressOn('<input type="checkbox" data-target>')).toBe(true);
  });

  it("leaves keys to a field being typed in", () => {
    expect(pressOn("<input data-target>")).toBe(false);
    expect(pressOn("<textarea data-target></textarea>")).toBe(false);
    expect(pressOn("<select data-target></select>")).toBe(false);
  });

  it("ignores every modifier", () => {
    for (const mod of ["metaKey", "ctrlKey", "altKey", "shiftKey"]) {
      expect(pressOn("", { [mod]: true })).toBe(false);
    }
  });

  it("stays quiet under a dialog or menu, wherever focus is", () => {
    expect(pressOn('<div role="dialog"></div>')).toBe(false);
    expect(pressOn('<div role="alertdialog"></div>')).toBe(false);
    expect(pressOn('<div role="menu"></div>')).toBe(false);
    expect(pressOn("<div data-page-keys-off></div>")).toBe(false);
  });

  it("works beside the attention bar's answer panel, but not inside it", () => {
    expect(pressOn('<div role="dialog" data-page-keys-on></div>')).toBe(true);
    expect(
      pressOn('<div role="dialog" data-page-keys-on><button data-target></button></div>'),
    ).toBe(false);
  });
});

describe("isWriting", () => {
  it("counts a box with text in it, or the one being used", () => {
    document.body.innerHTML = "<div><textarea></textarea></div>";
    const root = document.body.firstElementChild;
    const box = document.querySelector("textarea");
    expect(isWriting(root)).toBe(false);
    if (box) box.value = "half a thought";
    expect(isWriting(root)).toBe(true);
    if (box) box.value = "";
    box?.focus();
    expect(isWriting(root)).toBe(true);
  });
});
