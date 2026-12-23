import { describe, expect, it } from "bun:test";
import { ANY_TIME, isReversed, quickRange, rangeBounds } from "./eventRange";

// Built from local parts, so the assertions hold in any time zone.
const local = (y: number, m: number, d: number, h = 0, min = 0) =>
  new Date(y, m - 1, d, h, min).toISOString();

describe("quickRange", () => {
  const now = new Date(2026, 2, 3, 14, 30);

  it("covers whole days", () => {
    expect(quickRange("today", now)).toEqual({ from: "2026-03-03T00:00", to: "2026-03-03T23:59" });
    expect(quickRange("yesterday", now)).toEqual({
      from: "2026-03-02T00:00",
      to: "2026-03-02T23:59",
    });
  });

  it("counts today in the last 7 days, across a month end", () => {
    expect(quickRange("week", now)).toEqual({ from: "2026-02-25T00:00", to: "2026-03-03T23:59" });
  });
});

// The tests run in America/Toronto, where the clocks go forward on 8 March 2026.
it("counts calendar days across a clock change", () => {
  expect(quickRange("week", new Date(2026, 2, 10, 0, 30)).from).toBe("2026-03-04T00:00");
});

describe("rangeBounds", () => {
  it("reads the input as local time and includes the whole of the end minute", () => {
    expect(rangeBounds({ from: "2026-03-03T09:15", to: "2026-03-03T23:59" })).toEqual({
      since: local(2026, 3, 3, 9, 15),
      before: local(2026, 3, 4),
    });
  });

  it("ignores a year that is half typed or too long", () => {
    for (const from of ["0202-03-03T09:00", "20266-03-03T09:00"]) {
      expect(rangeBounds({ from, to: "" }).since).toBeUndefined();
      expect(isReversed({ from: "2026-03-03T09:00", to: from })).toBe(false);
    }
  });

  it("leaves an empty end open", () => {
    expect(rangeBounds(ANY_TIME)).toEqual({ since: undefined, before: undefined });
  });
});

describe("isReversed", () => {
  it("allows a single minute but not an end before the start", () => {
    expect(isReversed({ from: "2026-03-03T09:00", to: "2026-03-03T09:00" })).toBe(false);
    expect(isReversed({ from: "2026-03-03T09:01", to: "2026-03-03T09:00" })).toBe(true);
    expect(isReversed({ from: "2026-03-03T09:01", to: "" })).toBe(false);
  });
});
