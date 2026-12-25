import { afterEach, describe, expect, it } from "bun:test";
import {
  changeHistoryConfig,
  cleanAddress,
  cleanTitle,
  DEFAULT_EXCLUDED,
  isExcluded,
  loadHistoryConfig,
  parseExcluded,
  recordable,
} from "../../extension/history.js";

const defaults = parseExcluded(DEFAULT_EXCLUDED);
const excludedBy = (list: string, url: string) => isExcluded(url, parseExcluded(list).rules);

describe("the default excluded sites", () => {
  it("has no line it can't read", () => {
    expect(defaults.invalid).toEqual([]);
  });

  it.each([
    "https://www.bankofamerica.com/accounts",
    "https://secure.chase.com/",
    "https://my.bank/",
    "https://www.healthcare.gov/see-plans",
    "https://mychart.example.org/visits",
    "https://my.1password.com/vaults/all",
    "https://vault.bitwarden.com/",
    "https://accounts.google.com/v3/signin/identifier",
    "https://login.example.com/",
    "https://github.com/login",
    "https://example.com/users/sign_in",
    "https://example.com/wp-login.php",
    "https://example.com/oauth2/authorize",
    "https://example.com/account/reset-password/abc123",
    "https://app.example.com/#/login?next=%2F",
  ])("leaves out %s", (url) => {
    expect(isExcluded(url, defaults.rules)).toBe(true);
  });

  it.each([
    "https://github.com/bennettaur/yarvis/pull/1",
    "https://app.slack.com/client/T1/C1",
    "https://docs.google.com/document/d/abc/edit",
    "https://en.wikipedia.org/wiki/Otter",
  ])("records %s", (url) => {
    expect(isExcluded(url, defaults.rules)).toBe(false);
  });
});

describe("a line of the list", () => {
  it("covers a site and its subdomains, but not a site that ends the same way", () => {
    for (const line of ["example.com", "https://www.example.com/?q=1", "*.example.com"]) {
      expect(excludedBy(line, "https://example.com/a")).toBe(true);
      expect(excludedBy(line, "https://app.example.com/")).toBe(true);
      expect(excludedBy(line, "https://notexample.com/")).toBe(false);
    }
  });

  it("matches a path on that site, or on any site", () => {
    expect(excludedBy("example.com/private/notes", "https://example.com/private/notes/1")).toBe(
      true,
    );
    expect(excludedBy("example.com/private/notes", "https://example.com/private")).toBe(false);
    expect(excludedBy("*/Private", "https://other.example/team/private")).toBe(true);
  });

  it("matches an accented name the way the browser reports it", () => {
    expect(excludedBy("bücher.example", "https://bücher.example/")).toBe(true);
  });

  it("lets a star stand for anything, without reusing characters", () => {
    expect(excludedBy("mail.*", "https://mail.example.com/")).toBe(true);
    expect(excludedBy("mail.*", "https://eu.mail.example.com/")).toBe(true);
    expect(excludedBy("mail.*", "https://webmail.example.com/")).toBe(false);
    expect(excludedBy("a*ab*b", "https://ab/")).toBe(false);
    expect(excludedBy("a*ab*b", "https://a1ab2b/")).toBe(true);
  });

  it("reports what it can't read, and skips blank lines and comments", () => {
    const { rules, invalid } = parseExcluded("# mine\n\nexample.com\nmy bank\n/login");
    expect(rules).toHaveLength(1);
    expect(invalid).toEqual(["my bank", "/login"]);
  });
});

describe("cleanAddress", () => {
  it("keeps the site and path only", () => {
    expect(cleanAddress("https://me:pw@example.com:8443/a?token=1#frag")).toBe(
      "https://example.com:8443/a",
    );
  });

  it("refuses anything but a web page", () => {
    for (const url of ["chrome://settings", "file:///etc/hosts", "about:blank", ""]) {
      expect(cleanAddress(url)).toBeNull();
    }
  });
});

describe("cleanTitle", () => {
  const address = "https://www.example.com/reset";

  it("drops the address Chrome shows for a page with no title", () => {
    expect(cleanTitle("example.com/reset?token=secret words", address)).toBe("");
    expect(cleanTitle("https://www.example.com/reset?token=secret", address)).toBe("");
  });

  it("cuts the query string off an address inside a title", () => {
    expect(cleanTitle("Go to other.example/x?token=secret now", address)).toBe(
      "Go to other.example/x now",
    );
  });

  it("leaves an ordinary title alone", () => {
    expect(cleanTitle(" Why? #1 and/or 2 ", address)).toBe("Why? #1 and/or 2");
  });
});

describe("addresses that need care", () => {
  it("drops a session id after a semicolon and an address too long to store", () => {
    expect(cleanAddress("https://a.example/x;jsessionid=1/y")).toBe("https://a.example/x/y");
    expect(cleanAddress(`https://a.example/${"x".repeat(2_000)}`)).toBeNull();
  });

  it("matches a rule with an accent, and refuses two sites on one line", () => {
    const { rules, invalid } = parseExcluded("a.example/caf\u00e9\nb.example,c.example");
    expect(isExcluded("https://a.example/caf%C3%A9/menu", rules)).toBe(true);
    expect(invalid).toEqual(["b.example,c.example"]);
  });

  it("never leaves half an emoji at the end of a title", () => {
    const title = cleanTitle(`${"x".repeat(299)}\u{1F600}`, "https://a.example/");
    expect(title).toBe(`${"x".repeat(299)}\uFFFD`);
  });
});

describe("changeHistoryConfig", () => {
  const original = (globalThis as { chrome?: unknown }).chrome;
  afterEach(() => {
    Object.assign(globalThis, { chrome: original });
  });

  it("keeps the user's list and switch when only the pause changes", async () => {
    const data: Record<string, unknown> = {};
    const local = {
      get: async (key: string) => ({ [key]: data[key] }),
      set: async (values: object) => void Object.assign(data, values),
    };
    Object.assign(globalThis, { chrome: { storage: { local } } });
    await changeHistoryConfig({ enabled: true, excluded: "a.example" });
    await changeHistoryConfig({ paused: true });
    expect(await loadHistoryConfig()).toEqual({
      enabled: true,
      paused: true,
      excluded: "a.example",
    });
  });
});

describe("recordable", () => {
  const tab = { id: 1, url: "https://example.com/a?b=c", title: "A", incognito: false };

  it("gives the page without its query string", () => {
    expect(recordable(tab, [])).toEqual({ tabId: 1, url: "https://example.com/a", title: "A" });
  });

  it("takes an address out of the title too", () => {
    expect(recordable({ ...tab, title: "example.com/a?b=c" }, [])?.title).toBe("");
  });

  it("refuses a sign-in page named in the fragment", () => {
    const login = { ...tab, url: "https://example.com/#/login" };
    expect(recordable(login, parseExcluded("*/login").rules)).toBeNull();
  });

  it("refuses an incognito tab, and one that doesn't say", () => {
    expect(recordable({ ...tab, incognito: true }, [])).toBeNull();
    expect(recordable({ ...tab, incognito: undefined }, [])).toBeNull();
  });

  it("refuses an excluded site and a tab with no address", () => {
    expect(recordable(tab, parseExcluded("example.com").rules)).toBeNull();
    expect(recordable({ id: 1, incognito: false }, [])).toBeNull();
    expect(recordable(undefined, [])).toBeNull();
  });
});
