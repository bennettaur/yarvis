// What may be recorded of the pages the user views, and whether it is on.
//
// Everything that keeps a page private is decided here, before it leaves the
// browser: the switch, the sites left out, and cutting an address down to its
// site and path. history-recorder.js does the watching.

export const HISTORY_KEY = "history";

const MAX_TITLE_CHARS = 300;

/**
 * Sites left out until the user edits the list. It errs on leaving out too
 * much: a missed page is a smaller problem than a recorded bank or sign-in.
 */
export const DEFAULT_EXCLUDED = `# Banking and money
bank
*bank*
americanexpress.com
barclays.*
bmo.com
capitalone.com
chase.com
cibc.com
citi.com
coinbase.com
creditkarma.com
desjardins.com
fidelity.*
hsbc.*
interac.ca
kraken.com
monzo.com
natwest.com
paypal.com
questrade.com
rbc.com
revolut.com
robinhood.com
schwab.com
tangerine.ca
td.com
turbotax.intuit.com
usaa.com
vanguard.*
venmo.com
wealthsimple.com
wellsfargo.com
wise.com

# Health
*clinic*
*health*
*hospital*
*pharmacy*
*therapy*
23andme.com
betterhelp.com
getmaple.ca
goodrx.com
lifelabs.com
mychart.*
nhs.uk
plannedparenthood.org
talkspace.com
teladoc.com
webmd.com
zocdoc.com

# Password managers
1password.*
bitwarden.*
dashlane.com
keepersecurity.*
lastpass.com
nordpass.com
pass.proton.me
passwords.google.com
roboform.com
vault.*
vaultwarden.*

# Sign-in pages
account.*
accounts.*
auth.*
auth0.com
duosecurity.com
idp.*
login.*
oauth.*
okta.com
onelogin.com
signin.*
sso.*
*/*password*
*/2fa
*/auth
*/authorize
*/log-in*
*/login*
*/logon*
*/magic-link*
*/mfa
*/oauth*
*/saml*
*/sign-in*
*/sign_in*
*/signin*
*/sso
*/wp-login*
`;

/** Off unless the user turned it on. `excluded` is null until they edit the list. */
export async function loadHistoryConfig() {
  const stored = (await chrome.storage.local.get(HISTORY_KEY))[HISTORY_KEY];
  return {
    enabled: stored?.enabled === true,
    paused: stored?.paused === true,
    excluded: typeof stored?.excluded === "string" ? stored.excluded : null,
  };
}

export async function changeHistoryConfig(change) {
  const next = { ...(await loadHistoryConfig()), ...change };
  await chrome.storage.local.set({ [HISTORY_KEY]: next });
  return next;
}

export const isRecording = (config) => config.enabled && !config.paused;

/** Whether `text` matches a lowercase pattern in which `*` stands for anything. */
function globMatches(pattern, text) {
  const parts = pattern.split("*");
  if (parts.length === 1) return pattern === text;
  const first = parts[0];
  const last = parts[parts.length - 1];
  if (text.length < first.length + last.length) return false;
  if (!text.startsWith(first) || !text.endsWith(last)) return false;
  const end = text.length - last.length;
  let at = first.length;
  for (const part of parts.slice(1, -1)) {
    const found = text.indexOf(part, at);
    if (found === -1 || found + part.length > end) return false;
    at = found + part.length;
  }
  return true;
}

const segmentsOf = (path) => path.toLowerCase().split("/").filter(Boolean);

/** One line of the list as a host and path, or null when it can't be read. */
function parseLine(line) {
  const address = line
    .toLowerCase()
    .replace(/^[a-z]+:\/\//, "")
    .replace(/[?#].*$/, "");
  const slash = address.indexOf("/");
  const rawHost = slash === -1 ? address : address.slice(0, slash);
  // `*.example.com` means the same as `example.com`, which covers subdomains.
  const host = rawHost.replace(/:\d+$/, "").replace(/^(www|\*)\.(?=.)/, "");
  const path = slash === -1 ? [] : segmentsOf(address.slice(slash));
  if (host.includes("*")) return /^[a-z0-9.*-]+$/.test(host) ? { host, path } : null;
  if (!host || /\s/.test(host)) return null;
  try {
    // The form the browser reports, such as punycode for an accented name.
    return { host: new URL(`https://${host}`).hostname, path };
  } catch {
    return null;
  }
}

/** The list, one rule per line, and the lines that make no sense as one. */
export function parseExcluded(text) {
  const rules = [];
  const invalid = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const rule = parseLine(line);
    if (rule) rules.push(rule);
    else invalid.push(line);
  }
  return { rules, invalid };
}

/** A site covers its subdomains, so any tail of the host may match. */
function hostMatches(pattern, host) {
  const labels = host.split(".");
  return labels.some((_, i) => globMatches(pattern, labels.slice(i).join(".")));
}

/** A rule's path matches wherever its parts appear in a row in the address. */
function pathMatches(path, segments) {
  if (path.length === 0) return true;
  return segments.some((_, start) =>
    path.every((part, i) => {
      const segment = segments[start + i];
      return segment !== undefined && globMatches(part, segment);
    }),
  );
}

export function isExcluded(url, rules) {
  const { hostname, pathname, hash } = new URL(url);
  const host = hostname.replace(/^www\./, "").replace(/\.$/, "");
  // Some apps keep their page in the fragment, as in `/#/login`.
  const segments = [...segmentsOf(pathname), ...segmentsOf(hash.replace(/^#!?/, "").split("?")[0])];
  return rules.some((rule) => hostMatches(rule.host, host) && pathMatches(rule.path, segments));
}

/** The site and path of a web page's address, or null for anything else. */
export function cleanAddress(raw) {
  try {
    const url = new URL(raw);
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    return url.origin + url.pathname;
  } catch {
    return null;
  }
}

/** Drops what follows a ? or # from a word that looks like an address. */
function cutAddressWord(word) {
  const end = word.search(/[?#]/);
  return end !== -1 && word.lastIndexOf("/", end) !== -1 ? word.slice(0, end) : word;
}

/**
 * Chrome shows a page's address as its title while it loads, and for good when
 * the page has none, so a title can carry the query string that was cut off.
 */
export function cleanTitle(title, address) {
  const bare = (text) => text.replace(/^https?:\/\//i, "").replace(/^www\./i, "");
  const host = new URL(address).host;
  const text = (title ?? "").trim();
  const shown = bare(text).toLowerCase();
  if (shown === bare(host) || shown.startsWith(`${bare(host)}/`)) return "";
  return text.slice(0, MAX_TITLE_CHARS).split(/(\s+)/).map(cutAddressWord).join("");
}

/** What may be recorded of a tab: null for an incognito, excluded or non-web page. */
export function recordable(tab, rules) {
  if (!tab?.url || tab.incognito !== false) return null;
  const url = cleanAddress(tab.url);
  if (!url || isExcluded(tab.url, rules)) return null;
  return { tabId: tab.id, url, title: cleanTitle(tab.title, url) };
}
