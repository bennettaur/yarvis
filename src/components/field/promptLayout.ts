/** Places the Agent Field's prompts: somewhere random, but on screen and never overlapping. */

export interface Size {
  width: number;
  height: number;
}

export interface Slot extends Size {
  x: number;
  y: number;
}

/** The most room a prompt gets. A longer one scrolls inside its slot. */
const MAX_WIDTH = 420;
const MAX_HEIGHT = 400;
/**
 * Less than this and a permission prompt's buttons would show without the
 * command they answer for.
 */
const MIN_WIDTH = 260;
const MIN_HEIGHT = 300;
const MARGIN = 16;
const GAP = 16;
/** Leaves room above the prompts for the count of those still waiting. */
const TOP = 40;

const overlaps = (a: Slot, b: Slot) =>
  a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

/**
 * Gives each prompt the full slot it may grow into, so one that loads more
 * content later can't reach its neighbour. A prompt keeps its slot for as long
 * as that is on screen. The rest get a random free cell of a grid, and a random
 * spot within it, in the order of `keys`.
 *
 * @returns The slot of every prompt that fits. The others wait for room.
 */
export function layoutPrompts(
  keys: readonly string[],
  previous: ReadonlyMap<string, Slot>,
  field: Size,
  random: () => number = Math.random,
): Map<string, Slot> {
  const slots = new Map<string, Slot>();
  const areaWidth = field.width - 2 * MARGIN;
  const areaHeight = field.height - TOP - MARGIN;
  if (areaWidth < MIN_WIDTH || areaHeight < MIN_HEIGHT) return slots;

  for (const key of keys) {
    const slot = previous.get(key);
    if (
      slot &&
      slot.x + slot.width <= MARGIN + areaWidth &&
      slot.y + slot.height <= TOP + areaHeight
    ) {
      slots.set(key, slot);
    }
  }

  const width = Math.min(MAX_WIDTH, areaWidth);
  const height = Math.min(MAX_HEIGHT, areaHeight);
  const columns = Math.floor((areaWidth + GAP) / (width + GAP));
  const rows = Math.floor((areaHeight + GAP) / (height + GAP));
  const cellWidth = (areaWidth - GAP * (columns - 1)) / columns;
  const cellHeight = (areaHeight - GAP * (rows - 1)) / rows;
  const cells: Slot[] = [];
  for (let row = 0; row < rows; row++) {
    for (let column = 0; column < columns; column++) {
      cells.push({
        x: MARGIN + column * (cellWidth + GAP),
        y: TOP + row * (cellHeight + GAP),
        width: cellWidth,
        height: cellHeight,
      });
    }
  }

  for (const key of keys) {
    if (slots.has(key)) continue;
    const taken = [...slots.values()];
    const free = cells.filter((cell) => !taken.some((slot) => overlaps(cell, slot)));
    if (free.length === 0) break;
    const cell = free[Math.floor(random() * free.length)];
    slots.set(key, {
      x: Math.floor(cell.x + random() * (cell.width - width)),
      y: Math.floor(cell.y + random() * (cell.height - height)),
      width,
      height,
    });
  }
  return slots;
}
