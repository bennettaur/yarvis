import { describe, expect, it } from "bun:test";
import { hiddenParts, showInvisible } from "./hiddenText";

describe("hiddenParts", () => {
  it("finds nothing in ordinary markdown", () => {
    const text =
      "# Refunds\n\nSee [the ticket](https://a.test/1) and [a.test/x](https://a.test/x). Done ✔️";
    expect(hiddenParts(text)).toEqual([]);
  });

  it("names comments, collapsed sections and invisible characters", () => {
    expect(hiddenParts("a\u200Bb\u202E <!-- psst --> <details>x</details>")).toEqual([
      "2 invisible or direction-changing character(s)",
      "1 HTML comment(s)",
      "1 collapsed section(s)",
    ]);
  });

  it("isn't fooled by a login in front of the host", () => {
    expect(hiddenParts("[bank.test](https://bank.test:x@evil.test/)")).toHaveLength(1);
    // A browser reads the backslash as a slash, so this opens evil.test.
    expect(hiddenParts("[bank.test](https://evil.test\\@bank.test/)")).toHaveLength(1);
  });

  it("names a link whose text claims another host", () => {
    expect(hiddenParts("[https://bank.test/login](https://evil.test/login)")).toEqual([
      'a link that reads "https://bank.test/login" but goes to https://evil.test/login',
    ]);
  });

  it("writes out characters hidden in the link it names", () => {
    expect(hiddenParts("[bank.test/\u202Ea](https://evil.test/\u202Eb)")[1]).toBe(
      'a link that reads "bank.test/⟦U+202E⟧a" but goes to https://evil.test/⟦U+202E⟧b',
    );
  });
});

it("writes invisible characters out", () => {
  expect(showInvisible("a\u200Bb\u{E0041}")).toBe("a⟦U+200B⟧b⟦U+E0041⟧");
});
