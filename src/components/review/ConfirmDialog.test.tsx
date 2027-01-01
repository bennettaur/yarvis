import { afterEach, describe, expect, it } from "bun:test";
import { useRef, useState } from "react";
import { mountForInteraction, waitFor } from "../../test/render";
import ConfirmDialog from "./ConfirmDialog";

/** A button that opens the dialog and hands itself over as the opener. */
function Opener() {
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement>(null);
  return (
    <div>
      <button type="button" ref={opener} onClick={() => setOpen(true)}>
        Open
      </button>
      {open && (
        <ConfirmDialog
          title="Delete it?"
          confirmLabel="Delete"
          busyLabel="Deleting…"
          opener={opener.current}
          onConfirm={async () => {}}
          onClose={() => setOpen(false)}
        >
          Gone for good.
        </ConfirmDialog>
      )}
    </div>
  );
}

/** A dialog with nothing to hand focus back to, gone once it is cancelled. */
function NoOpener() {
  const [open, setOpen] = useState(true);
  return open ? (
    <ConfirmDialog
      title="Delete it?"
      confirmLabel="Delete"
      busyLabel="Deleting…"
      opener={null}
      onConfirm={async () => {}}
      onClose={() => setOpen(false)}
    >
      Gone for good.
    </ConfirmDialog>
  ) : null;
}

let unmount = () => {};
afterEach(() => unmount());

async function openDialog() {
  const mounted = await mountForInteraction(<Opener />);
  unmount = mounted.unmount;
  const button = (label: string) =>
    [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === label);
  const opener = button("Open") as HTMLButtonElement;
  // Not focused first: WebKit doesn't focus a pressed button.
  opener.click();
  await waitFor(() => document.activeElement === button("Cancel"), "Cancel to take focus");
  return { opener, button };
}

describe("ConfirmDialog", () => {
  it("returns focus to what opened it on Cancel", async () => {
    const { opener, button } = await openDialog();
    button("Cancel")?.click();
    await waitFor(() => document.activeElement === opener, "focus on the opener");
    expect(button("Cancel")).toBeUndefined();
  });

  it("leaves focus where something else moved it", async () => {
    const { button } = await openDialog();
    const elsewhere = document.body.appendChild(document.createElement("input"));
    elsewhere.focus();
    button("Cancel")?.click();
    await waitFor(() => button("Cancel") === undefined, "the dialog to close");
    expect(document.activeElement).toBe(elsewhere);
    elsewhere.remove();
  });

  it("closes without an opener", async () => {
    const mounted = await mountForInteraction(<NoOpener />);
    unmount = mounted.unmount;
    [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Cancel")?.click();
    await waitFor(() => mounted.host.textContent === "", "the dialog to close");
    expect(document.activeElement).toBe(document.body);
  });

  it("returns focus to what opened it on Escape", async () => {
    const { opener } = await openDialog();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await waitFor(() => document.activeElement === opener, "focus on the opener");
  });
});
