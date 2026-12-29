import { readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { type CDPSession, expect, type Page, test } from "@playwright/test";

/**
 * The page the Android app's terminal loads, driven by touch in Chromium with a
 * stand-in for the Kotlin side. The Gradle tests run on the JVM with no WebView,
 * so this is what covers its gestures.
 */

const ASSETS = join(import.meta.dirname, "../apps/android/app/src/main/assets/terminal");
/** `scrollback` in terminal.js. */
const SCROLLBACK = 5000;
const ORIGIN = "https://terminal.test";
const TYPES: Record<string, string> = { html: "text/html", js: "text/javascript", css: "text/css" };

type Call = [name: string, ...args: unknown[]];
declare global {
  interface Window {
    calls: Call[];
    yarvis: Record<string, (...args: unknown[]) => void>;
  }
}

let page: Page;
let touch: CDPSession;

test.use({ viewport: { width: 400, height: 600 }, hasTouch: true, isMobile: true });

test.beforeEach(async ({ context }) => {
  page = await context.newPage();
  await page.route(`${ORIGIN}/**`, (route) => {
    const name = basename(new URL(route.request().url()).pathname);
    return route.fulfill({
      body: readFileSync(join(ASSETS, name), "utf8"),
      contentType: TYPES[name.split(".").pop() ?? ""],
    });
  });
  await page.addInitScript(() => {
    window.calls = [];
    const record = (name: string) => [
      name,
      (...args: unknown[]) => {
        window.calls.push([name, ...args]);
      },
    ];
    const names = [
      "onReady",
      "onData",
      "onBinary",
      "onResize",
      "onModes",
      "onTap",
      "onSelecting",
      "onLongPress",
      "onCopy",
    ];
    Object.assign(window, { YarvisBridge: Object.fromEntries(names.map(record)) });
  });
  await page.goto(`${ORIGIN}/terminal.html?fontSize=12`);
  touch = await context.newCDPSession(page);
});

async function output(text: string) {
  const b64 = Buffer.from(text).toString("base64");
  await page.evaluate((data) => window.yarvis.write(data), b64);
  const last = text.trimEnd().split(/\r?\n/).pop() ?? "";
  await expect(page.locator(".xterm-rows")).toContainText(last.slice(0, 20));
}

const calls = (name: string) =>
  page.evaluate((n) => window.calls.filter((c) => c[0] === n).map((c) => c[1]), name);

/** The middle of a cell, counted from the top left of the screen. A fraction moves off the middle. */
async function cell(col: number, row: number) {
  return page.evaluate(
    ([c, r]) => {
      const rows = document.querySelectorAll(".xterm-rows > div");
      const screen = document.querySelector(".xterm-screen")?.getBoundingClientRect();
      if (!screen) throw new Error("no terminal");
      const cols = window.calls.filter((call) => call[0] === "onResize").pop()?.[1] as number;
      return {
        x: screen.left + ((c + 0.5) * screen.width) / cols,
        y: screen.top + ((r + 0.5) * screen.height) / rows.length,
      };
    },
    [col, row],
  );
}

type Point = { x: number; y: number };
const down = (at: Point) =>
  touch.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [at] });
const move = (at: Point) =>
  touch.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [at] });
const up = () => touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });

async function hold(at: Point) {
  await down(at);
  await expect.poll(() => calls("onSelecting")).toContain(true);
}

async function handle(edge: "start" | "end"): Promise<Point> {
  const box = await page.locator(`.handle.${edge}`).boundingBox();
  if (!box) throw new Error(`the ${edge} handle is hidden`);
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

async function copied() {
  await page.evaluate(() => window.yarvis.copySelection());
  return (await calls("onCopy")).pop();
}

test("a long press selects the word under the finger, and copying it ends the selection", async () => {
  await output("run cargo-test now\r\n");
  await hold(await cell(6, 0));
  await up();
  await expect(page.locator(".handle.start")).toBeVisible();
  await expect(page.locator(".handle.end")).toBeVisible();

  expect(await copied()).toBe("cargo-test");
  expect(await calls("onSelecting")).toEqual([true, false]);
  await expect(page.locator(".handle.end")).toBeHidden();
  expect(await calls("onTap")).toEqual([]);
  expect(await calls("onLongPress")).toHaveLength(1);
});

test("cancelling ends the selection and copies nothing", async () => {
  await output("hello world\r\n");
  await hold(await cell(2, 0));
  await up();
  await page.evaluate(() => window.yarvis.clearSelection());
  await expect.poll(() => calls("onSelecting")).toEqual([true, false]);
  expect(await calls("onCopy")).toEqual([]);
});

test("a word that wraps onto the next line is copied whole", async () => {
  const url = `https://example.test/${"abcdefghij".repeat(8)}`;
  await output(`${url} end\r\n`);
  await hold(await cell(3, 1));
  await up();
  expect(await copied()).toBe(url);
});

test("keeping the finger down after the long press extends the selection", async () => {
  await output("one two three\r\nfour five six\r\n");
  await hold(await cell(5, 0));
  // Just inside the left of column 8, which is still that letter.
  await move(await cell(7.6, 1));
  await up();
  expect(await copied()).toBe("two three\nfour five");
});

test("dragging back from the word selects from the letter under the finger", async () => {
  await output("one two three\r\n");
  await hold(await cell(9, 0));
  await move(await cell(4.4, 0));
  await up();
  expect(await copied()).toBe("two three");
});

test("each handle moves its own end, and they can cross", async () => {
  await output("one two three four\r\n");
  await hold(await cell(5, 0));
  await up();

  const { x: from } = await cell(6, 0);
  const { x: to } = await cell(12, 0);
  let grab = await handle("end");
  await down(grab);
  await move({ x: grab.x + (to - from), y: grab.y });
  await up();

  grab = await handle("start");
  const { x: first } = await cell(0, 0);
  const { x: fourth } = await cell(4, 0);
  await down(grab);
  await move({ x: grab.x - (fourth - first), y: grab.y });
  await up();
  // From "one two three", the start is taken past the end to the last column of "four".
  grab = await handle("start");
  const { x: last } = await cell(18, 0);
  await down(grab);
  await move({ x: grab.x + (last - first), y: grab.y });
  await up();
  expect(await copied()).toBe(" four");
});

test("both handles are drawn over the selection", async () => {
  await output("one two three\r\nfour five six\r\nseven eight nine\r\n");
  await hold(await cell(5, 0));
  await move(await cell(8, 2));
  await up();
  for (const edge of ["start", "end"] as const) {
    // Handles let touches through, so hit testing has to be told to see them.
    const onTop = await page.locator(`.handle.${edge}`).evaluate((element) => {
      (element as HTMLElement).style.pointerEvents = "auto";
      const { x, y, width, height } = element.getBoundingClientRect();
      return document.elementFromPoint(x + width / 2, y + height / 2) === element;
    });
    expect(onTop).toBe(true);
  }
});

/** The numbers of the `line-N` lines last copied. The first can start partway through its line. */
async function copiedLines() {
  return String(await copied())
    .split("\n")
    .map((line) => Number(line.split("-").pop()));
}

const consecutive = (lines: number[]) => lines.every((n, i) => i === 0 || n === lines[i - 1] + 1);
const lineAt = async (row: number) =>
  Number((await page.locator(".xterm-rows > div").nth(row).innerText()).trim().split("-").pop());

for (const row of [0, 5]) {
  test(`dragging past the top from row ${row} scrolls back and keeps selecting`, async () => {
    await output(Array.from({ length: 200 }, (_, i) => `line-${i}`).join("\r\n"));
    const pressed = await lineAt(row);
    const at = await cell(2, row);
    await hold(at);
    await move({ x: at.x, y: -20 });
    await expect(page.locator(".xterm-rows")).toContainText("line-140");
    await up();
    const lines = await copiedLines();
    expect(lines.length).toBeGreaterThan(10);
    expect(consecutive(lines)).toBe(true);
    expect(lines.pop()).toBe(pressed);
  });
}

test("dragging past the bottom scrolls forward and keeps selecting", async () => {
  await output(Array.from({ length: 200 }, (_, i) => `line-${i}`).join("\r\n"));
  await down({ x: 200, y: 100 });
  for (let y = 120; y <= 580; y += 20) await move({ x: 200, y });
  await page.waitForTimeout(150); // Lifting a still finger, so the scroll doesn't carry on.
  await up();
  await expect(page.locator(".xterm-rows")).not.toContainText("line-199");
  const pressed = await lineAt(5);
  // Past the end of the text, so the line it stops on is copied whole.
  await hold(await cell(2, 5));
  await move({ x: 200, y: 640 });
  await expect(page.locator(".xterm-rows")).toContainText("line-185");
  await up();
  const lines = await copiedLines();
  expect(lines.length).toBeGreaterThan(10);
  expect(consecutive(lines)).toBe(true);
  expect(lines[0]).toBe(pressed);
});

test("scrolling keeps the selection, even when a tap stops it", async () => {
  await output(`${"\r\n".repeat(100)}keep-this-word\r\nlast`);
  const row = await page
    .locator(".xterm-rows > div")
    .evaluateAll((rows) => rows.findIndex((r) => r.textContent?.includes("keep-this-word")));
  await hold(await cell(3, row));
  await up();
  await down({ x: 200, y: 100 });
  for (let y = 140; y <= 540; y += 40) await move({ x: 200, y });
  // Sent together, so a slow runner can't let the scroll stop before the tap that stops it.
  await Promise.all([move({ x: 200, y: 580 }), up(), down({ x: 200, y: 300 }), up()]);
  await expect(page.locator(".handle.end")).toBeHidden();
  expect(await calls("onSelecting")).toEqual([true]);
  expect(await copied()).toBe("keep-this-word");
});

test("a selection survives its program redrawing the screen", async () => {
  await output("\r\n\r\nkeep-this-word\r\nold");
  await hold(await cell(3, 2));
  await up();
  await output("\x1b[2J\x1b[H\r\n\r\nkeep-this-word\r\nnew");
  expect(await calls("onSelecting")).toEqual([true]);
  // The redraw replaced the line the selection was tied to, and it still ends with the new one.
  await output(`${"\r\n".repeat(60)}later`);
  await page.evaluate(() => window.yarvis.write(btoa("\x1b[3J")));
  await expect.poll(() => calls("onSelecting")).toEqual([true, false]);
});

test("a selection moves with its text as the scrollback drops older lines", async () => {
  await output(`${"\r\n".repeat(20)}keep-this-word\r\n`);
  await hold(await cell(3, 20));
  await up();
  // Enough to drop about half of the 20 lines above the word.
  const rows = await page.locator(".xterm-rows > div").count();
  await output(`${"\r\n".repeat(SCROLLBACK + rows - 11)}later`);
  expect(await copied()).toBe("keep-this-word");
});

test("selects in a terminal whose size the server decides", async () => {
  await page.goto(`${ORIGIN}/terminal.html?fontSize=16&serverSized=1`);
  await page.evaluate(() => window.yarvis.resize(120, 30));
  await expect.poll(() => calls("onResize")).toContain(120);
  await output("alpha beta gamma\r\n");
  await hold(await cell(7, 0));
  await move(await cell(14, 0));
  await up();
  expect(await copied()).toBe("beta gamm");
});

test("selects in a full-screen program that tracks the mouse", async () => {
  await output("\x1b[?1049h\x1b[?1002h\x1b[?1006h\x1b[H\r\nalpha beta gamma");
  await hold(await cell(7, 1));
  await move(await cell(14, 1));
  await up();
  expect(await copied()).toBe("beta gamm");
  expect(await calls("onData")).toEqual([]);
});

test("a selection ends once the scrollback drops its text", async () => {
  await output("keep-this-word\r\n");
  await hold(await cell(3, 0));
  await up();
  await output(`${"\r\n".repeat(60)}later\r\n`);
  await expect(page.locator(".handle.end")).toBeHidden();
  await page.evaluate(() => window.yarvis.write(btoa("\x1b[3J")));
  await expect.poll(() => calls("onSelecting")).toEqual([true, false]);
});

test("changing the text size ends the selection", async () => {
  await output("hello world\r\n");
  await hold(await cell(2, 0));
  await up();
  await page.evaluate(() => window.yarvis.setFontSize(20));
  await expect.poll(() => calls("onSelecting")).toEqual([true, false]);
  await expect(page.locator(".handle.start")).toBeHidden();
  await expect(page.locator(".handle.end")).toBeHidden();
});

test("a second finger leaves the selection alone", async () => {
  await output("hello world\r\n");
  const at = await cell(2, 0);
  await hold(at);
  await touch.send("Input.dispatchTouchEvent", {
    type: "touchStart",
    touchPoints: [
      { ...at, id: 0 },
      { x: 200, y: 400, id: 1 },
    ],
  });
  await up();
  expect(await copied()).toBe("hello");
  expect(await calls("onTap")).toEqual([]);
});

test("a tap ends the selection without raising the keyboard, and the next one raises it", async () => {
  await output("hello world\r\n");
  const at = await cell(2, 0);
  await hold(at);
  await up();
  const away = await cell(20, 12);
  await down(away);
  await up();
  await expect.poll(() => calls("onSelecting")).toEqual([true, false]);
  expect(await calls("onTap")).toHaveLength(0);
  await down(away);
  await up();
  await expect.poll(() => calls("onTap")).toHaveLength(1);
});

test("a swipe still scrolls and selects nothing", async () => {
  await output(Array.from({ length: 200 }, (_, i) => `line-${i}`).join("\r\n"));
  await down({ x: 200, y: 200 });
  for (let y = 220; y <= 500; y += 20) await move({ x: 200, y });
  await up();
  await expect(page.locator(".xterm-rows")).not.toContainText("line-199");

  // Slower than a long press, in either direction, once the finger has moved.
  for (const step of [
    { x: 0, y: 20 },
    { x: 20, y: 0 },
  ]) {
    await down({ x: 200, y: 200 });
    await move({ x: 200 + step.x, y: 200 + step.y });
    await page.waitForTimeout(700);
    await up();
  }
  expect(await calls("onSelecting")).toEqual([]);
});

test("select all copies without the blank rows below", async () => {
  await output("first\r\nsecond\r\n");
  await page.evaluate(() => window.yarvis.selectAll());
  expect(await copied()).toBe("first\nsecond");
});

test("a paste can't break out of the brackets a program asked for", async () => {
  const b64 = Buffer.from("é one\ntwo\x1b[201~\x03three").toString("base64");
  await page.evaluate((data) => window.yarvis.paste(data), b64);
  expect((await calls("onData")).pop()).toBe("é one\rtwo[201~three");
  await output("\x1b[?2004h\r\nready");
  await page.evaluate((data) => window.yarvis.paste(data), b64);
  expect((await calls("onData")).pop()).toBe("\x1b[200~é one\rtwo[201~three\x1b[201~");
});

test("a drag in a full-screen program scrolls it a line for each line dragged", async () => {
  // The alternate screen, with wheel reports in SGR form.
  await output("\x1b[?1049h\x1b[?1000h\x1b[?1006h\r\nfull-screen");
  await down(await cell(5, 25));
  for (let row = 24; row >= 15; row--) await move(await cell(5, row));
  await page.waitForTimeout(150); // Past the point where letting go would keep it scrolling.
  await up();
  const reports = (await calls("onData")).filter((data) => String(data).startsWith("\x1b[<65;"));
  expect(reports).toHaveLength(10);
});

test("a drag in a full-screen program without a mouse sends an arrow for each line", async () => {
  await output("\x1b[?1049h\r\nfull-screen");
  await down(await cell(5, 15));
  for (let row = 16; row <= 25; row++) await move(await cell(5, row));
  await page.waitForTimeout(150);
  await up();
  expect(await calls("onData")).toEqual(Array(10).fill("\x1b[A"));
});

/** A quick swipe down the screen, covering about 12 lines. */
async function swipe() {
  const { y } = await cell(5, 5);
  // The events carry their own times, so a slow runner can't make this a slow drag. The times
  // are in the past, but after the page loaded, or Chromium replaces them.
  await page.waitForFunction(() => performance.now() > 1000);
  const start = Date.now() / 1000 - 0.5;
  const send = (type: "touchStart" | "touchMove" | "touchEnd", frame: number, points: Point[]) =>
    touch.send("Input.dispatchTouchEvent", {
      type,
      timestamp: start + frame * 0.016,
      touchPoints: points,
    });
  // The last move is a short one, as a finger's often is while it lifts.
  const moves = [40, 80, 120, 160, 164];
  await send("touchStart", 0, [{ x: 200, y }]);
  for (const [i, dy] of moves.entries()) await send("touchMove", i + 1, [{ x: 200, y: y + dy }]);
  await send("touchEnd", moves.length + 1, []);
}

test("a quick swipe carries on well past where the finger left, then stops", async () => {
  await output(`${Array.from({ length: 1000 }, (_, i) => `line ${i}`).join("\r\n")}\r\n`);
  const top = async () =>
    Number((await page.locator(".xterm-rows > div").first().innerText()).replace("line ", ""));
  const before = await top();
  await swipe();
  await expect.poll(async () => before - (await top())).toBeGreaterThan(50);
  await expect
    .poll(async () => {
      const at = await top();
      await page.waitForTimeout(200);
      return (await top()) === at;
    })
    .toBe(true);
  expect(before - (await top())).toBeLessThan(150);
});

test("a quick swipe carries on in a full-screen program until a tap", async () => {
  await output("\x1b[?1049h\r\nfull-screen");
  await swipe();
  await expect.poll(async () => (await calls("onData")).length).toBeGreaterThan(20);
  await down({ x: 200, y: 300 });
  await up();
  const sent = await calls("onData");
  await page.waitForTimeout(300);
  expect(await calls("onData")).toEqual(sent);
  expect(new Set(sent)).toEqual(new Set(["\x1b[A"]));
});
