import { afterEach, describe, expect, it } from "bun:test";
import type * as Monaco from "monaco-editor";
import { mountForInteraction } from "../../../test/render";
import { type PlacedZone, useZonePortals } from "./useZonePortals";

const BLANK_LINE = 2;

/** Just the parts of an editor the zones use, keeping the zones it is given. */
function fakeEditor() {
  const zones: Monaco.editor.IViewZone[] = [];
  const listener = () => ({ dispose() {} });
  const editor = {
    getModel: () => ({
      getLineCount: () => 10,
      // Monaco throws for a line that doesn't exist.
      getLineMaxColumn: (line: number) => {
        if (line < 1) throw new Error("Illegal value for lineNumber");
        return line === BLANK_LINE ? 1 : 20;
      },
    }),
    changeViewZones: (change: (accessor: unknown) => void) =>
      change({
        addZone: (zone: Monaco.editor.IViewZone) => String(zones.push(zone)),
        removeZone() {},
        layoutZone() {},
      }),
    getLayoutInfo: () => ({ contentWidth: 100, verticalScrollbarWidth: 0 }),
    getScrollLeft: () => 0,
    onDidLayoutChange: listener,
    onDidScrollChange: listener,
    onDidChangeModel: listener,
  } as unknown as Monaco.editor.ICodeEditor;
  return { editor, zones };
}

function Zones({ placed }: { placed: PlacedZone[] }) {
  return <>{useZonePortals(placed)}</>;
}

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});

async function addZone(afterLine: number, ordinal?: number) {
  const { editor, zones } = fakeEditor();
  const zone = { id: "c", side: "RIGHT" as const, afterLine, render: () => null };
  ({ unmount } = await mountForInteraction(
    <Zones placed={[{ zone, editor, afterLine, ordinal }]} />,
  ));
  return zones[0];
}

describe("useZonePortals", () => {
  // Without these Monaco gives a zone before a fold no height, or draws it
  // below the "hidden lines" bar.
  it("anchors a zone to its own line, ahead of the fold bar", async () => {
    expect(await addZone(5)).toMatchObject({
      afterLineNumber: 5,
      afterColumn: 1,
      showInHiddenAreas: false,
      ordinal: 9999,
    });
  });

  it("always shows a zone on a blank line", async () => {
    expect(await addZone(BLANK_LINE)).toMatchObject({ showInHiddenAreas: true });
  });

  it("leaves a zone above the first line unanchored", async () => {
    expect((await addZone(0)).afterColumn).toBeUndefined();
  });

  it("takes the caller's ordinal", async () => {
    expect(await addZone(5, 10000)).toMatchObject({ ordinal: 10000 });
  });
});
