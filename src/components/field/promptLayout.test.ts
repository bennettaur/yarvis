import { describe, expect, it } from "bun:test";
import { layoutPrompts, type Size, type Slot } from "./promptLayout";

const NONE: ReadonlyMap<string, Slot> = new Map();
const names = (count: number) => Array.from({ length: count }, (_, i) => `p${i}`);

/** A repeatable stand-in for Math.random. */
function seeded(seed: number): () => number {
  let state = seed;
  return () => {
    state = (state * 16807) % 2147483647;
    return state / 2147483647;
  };
}

function expectOnScreenAndApart(slots: Map<string, Slot>, field: Size) {
  const all = [...slots.values()];
  for (const slot of all) {
    expect(slot.x).toBeGreaterThanOrEqual(0);
    expect(slot.y).toBeGreaterThanOrEqual(0);
    expect(slot.x + slot.width).toBeLessThanOrEqual(field.width);
    expect(slot.y + slot.height).toBeLessThanOrEqual(field.height);
  }
  all.forEach((a, i) => {
    for (const b of all.slice(i + 1)) {
      const apart =
        a.x + a.width <= b.x ||
        b.x + b.width <= a.x ||
        a.y + a.height <= b.y ||
        b.y + b.height <= a.y;
      expect(apart).toBe(true);
    }
  });
}

describe("layoutPrompts", () => {
  it("keeps prompts on screen and apart at any size", () => {
    for (let seed = 1; seed <= 200; seed++) {
      const random = seeded(seed * 7919);
      const field = { width: 300 + random() * 2300, height: 360 + random() * 1200 };
      const first = layoutPrompts(names(3), NONE, field, random);
      expect(first.size).toBeGreaterThan(0);
      expectOnScreenAndApart(first, field);
      const resized = { width: 300 + random() * 2300, height: 360 + random() * 1200 };
      expectOnScreenAndApart(layoutPrompts(names(8), first, resized, random), resized);
    }
  });

  it("varies where a prompt appears", () => {
    const field = { width: 1400, height: 900 };
    const places = new Set(
      Array.from({ length: 20 }, (_, i) => {
        const slot = layoutPrompts(["a"], NONE, field, seeded(i * 104729 + 1)).get("a");
        return `${slot?.x},${slot?.y}`;
      }),
    );
    expect(places.size).toBeGreaterThan(5);
  });

  it("leaves a shown prompt where it is as others come and go", () => {
    const field = { width: 1400, height: 900 };
    const first = layoutPrompts(["a", "b"], NONE, field, seeded(5));
    const second = layoutPrompts(["b", "c", "d"], first, field, seeded(6));
    expect(second.get("b")).toEqual(first.get("b") as Slot);
    expect(second.has("a")).toBe(false);
    expect(second.size).toBe(3);
  });

  it("makes later prompts wait for room, and gives it to them once there is some", () => {
    const field = { width: 500, height: 500 };
    const first = layoutPrompts(["a", "b"], NONE, field);
    expect([...first.keys()]).toEqual(["a"]);
    expect([...layoutPrompts(["b"], first, field).keys()]).toEqual(["b"]);
  });

  it("moves a prompt only when the field shrinks past it", () => {
    const wide = { width: 1400, height: 500 };
    const narrow = { width: 600, height: 500 };
    const left = layoutPrompts(["a"], NONE, wide, () => 0);
    expect(layoutPrompts(["a"], left, narrow).get("a")).toEqual(left.get("a") as Slot);
    const right = layoutPrompts(["a"], NONE, wide, () => 0.99);
    const moved = layoutPrompts(["a"], right, narrow);
    expect(moved.get("a")).not.toEqual(right.get("a") as Slot);
    expectOnScreenAndApart(moved, narrow);
  });

  it("places nothing where a prompt's buttons would hide what they answer", () => {
    expect(layoutPrompts(["a"], NONE, { width: 0, height: 0 }).size).toBe(0);
    expect(layoutPrompts(["a"], NONE, { width: 1400, height: 220 }).size).toBe(0);
  });
});
