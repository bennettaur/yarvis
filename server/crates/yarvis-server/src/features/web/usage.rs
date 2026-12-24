//! What a chat turn or specialist run did on the web, and the limits that
//! follow from it.
//!
//! A search query and a fetched URL both leave this machine, so once the
//! user's signed-in browser has been read, no search may be sent, and a
//! research run may fetch nothing: whatever was on the page could be in them.
//! A chat's own fetches ask the user instead. That is held here, in code,
//! rather than asked of the model.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use regex::Regex;
use url::Url;

use super::provenance::{links_in, url_key};

/// Searches one turn or run may make. Each is a paid call.
pub const MAX_SEARCHES: usize = 12;
/// Pages a research run may fetch. With [`MAX_RUN_PAGE_CHARS`] and the caps on
/// searches and browser reads, this keeps a run inside a 200k-token window.
pub const MAX_RUN_PAGES: usize = 15;
/// The most text a research run gets from one page.
pub const MAX_RUN_PAGE_CHARS: usize = 20_000;
/// Browser tool calls a research run may make.
pub const MAX_RUN_BROWSER_READS: usize = 8;

const SIGNED_IN_READ: &str = "Not sent: the user's signed-in browser, or their history of viewed pages, has been read here, and a search query or URL could carry what it showed. Work with what you already have.";
const WRAP_UP: &str = "This run is nearly out of time or steps, so nothing more can be fetched. Write your final report now from what you have, and say what you didn't get to.";

/// The rules of a research run: a specialist run that can search the web with
/// nobody approving each call.
struct RunRules {
    /// After this, only the report is left to write.
    wrap_up_at: Instant,
    /// Every link the run was given, found or read, as `url_key` writes it,
    /// and once more in full when it has a fragment. The run may fetch and
    /// cite only these, so a page can't have it build a URL from its task. A
    /// page can still pass on a few bits by which of its links it asks for.
    links: Mutex<HashSet<String>>,
}

#[derive(Default)]
pub struct WebUse {
    /// Signed-in text reached this turn some other way than a browser tool.
    holds_signed_in_text: AtomicBool,
    wrap_up: AtomicBool,
    searches: AtomicUsize,
    /// Fetches tried, which is what the cap counts.
    fetches: AtomicUsize,
    pages: AtomicUsize,
    browser_reads: AtomicUsize,
    run: Option<RunRules>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageCounts {
    pub searches: usize,
    pub pages_read: usize,
    pub browser_reads: usize,
}

impl WebUse {
    /// A chat turn. `read_browser_before` carries over an earlier turn's
    /// browser read, since the replies written from it are still in the chat.
    pub fn for_chat(read_browser_before: bool) -> Self {
        Self {
            holds_signed_in_text: AtomicBool::new(read_browser_before),
            ..Self::default()
        }
    }

    /// A research run that starts out knowing the links in `given`.
    pub fn for_research<'a>(given: impl IntoIterator<Item = &'a str>, wrap_up_at: Instant) -> Self {
        let web = Self {
            run: Some(RunRules {
                wrap_up_at,
                links: Mutex::default(),
            }),
            ..Self::default()
        };
        for text in given {
            web.learn_links(text);
        }
        web
    }

    pub fn is_research(&self) -> bool {
        self.run.is_some()
    }

    /// Counts a look at the browser, or says why a research run can't take
    /// one. Called before the browser is asked, so a search in the same step
    /// can't slip in after the answer.
    pub fn start_browser_read(&self) -> Result<(), String> {
        if !self.is_research() {
            self.browser_reads.fetch_add(1, Ordering::SeqCst);
            return Ok(());
        }
        self.check_time()?;
        count_up_to(&self.browser_reads, MAX_RUN_BROWSER_READS).map_err(|()| {
            format!("Already looked at the browser {MAX_RUN_BROWSER_READS} times, the most a run may. Write the report from what you have.")
        })
    }

    /// Takes back a [`Self::start_browser_read`] that found no browser to ask.
    pub fn no_browser_to_read(&self) {
        self.browser_reads.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn has_read_signed_in_page(&self) -> bool {
        self.holds_signed_in_text.load(Ordering::SeqCst)
            || self.browser_reads.load(Ordering::SeqCst) > 0
    }

    /// A specialist's report or an artifact may quote the browser, and the
    /// browsing history says what was open in it.
    pub fn mark_signed_in_page_read(&self) {
        self.holds_signed_in_text.store(true, Ordering::SeqCst);
    }

    /// Ends the run's fetching, for when its steps run low.
    pub fn wrap_up(&self) {
        self.wrap_up.store(true, Ordering::SeqCst);
    }

    /// Counts a search, or says why it can't be made.
    pub fn start_search(&self) -> Result<(), String> {
        self.may_send()?;
        count_up_to(&self.searches, MAX_SEARCHES).map_err(|()| {
            format!("Already made {MAX_SEARCHES} searches, the most allowed here. Work with what you have.")
        })
    }

    /// Counts a page fetch, or says why it can't be made. A chat turn's own
    /// fetches are approved by the user instead of capped here.
    pub fn start_fetch(&self, url: &str) -> Result<(), String> {
        if !self.is_research() {
            return Ok(());
        }
        self.may_send()?;
        if !self.knows(url) {
            return Err("Not fetched: this run may only open links from its task, its search results and the pages it has read, copied exactly.".into());
        }
        count_up_to(&self.fetches, MAX_RUN_PAGES).map_err(|()| {
            format!("Already opened {MAX_RUN_PAGES} pages, the most a run may. Write the report from what you have.")
        })
    }

    fn may_send(&self) -> Result<(), String> {
        if self.has_read_signed_in_page() {
            return Err(SIGNED_IN_READ.into());
        }
        self.check_time()
    }

    fn check_time(&self) -> Result<(), String> {
        let late = self
            .run
            .as_ref()
            .is_some_and(|run| Instant::now() >= run.wrap_up_at);
        if late || self.wrap_up.load(Ordering::SeqCst) {
            return Err(WRAP_UP.into());
        }
        Ok(())
    }

    pub fn record_fetched_page(&self, url: &str, content: &str) {
        self.pages.fetch_add(1, Ordering::SeqCst);
        self.learn_link(url);
        self.learn_links(content);
    }

    pub fn learn_link(&self, url: &str) {
        let spellings = spellings(url);
        if let Some(mut links) = self.links() {
            links.extend(spellings);
        }
    }

    pub fn learn_links(&self, text: &str) {
        if !self.is_research() {
            return;
        }
        let found: Vec<String> = links_in(text).iter().flat_map(|u| spellings(u)).collect();
        if let Some(mut links) = self.links() {
            links.extend(found);
        }
    }

    pub fn knows(&self, url: &str) -> bool {
        match (self.links(), url_key(url)) {
            (Some(links), Some(key)) => links.contains(&key),
            _ => false,
        }
    }

    /// `url` as the report may link it, or `None` for one the run never saw.
    /// Always the parsed form, since the text as written can hold more than
    /// what was compared, such as a segment that `..` drops. A fragment the
    /// run never saw is cut: it is not sent when a page is fetched, but the
    /// page can read it once the user clicks.
    pub fn citable(&self, url: &str) -> Option<String> {
        if !self.knows(url) {
            return None;
        }
        let mut full = in_full(url)?;
        if let Some(at) = full.find('#')
            && !self.links()?.contains(&full)
        {
            full.truncate(at);
        }
        // Markdown would read these as something else than was checked.
        (!full.contains('\\') && !CHARACTER_REFERENCE.is_match(&full)).then_some(full)
    }

    fn links(&self) -> Option<std::sync::MutexGuard<'_, HashSet<String>>> {
        let run = self.run.as_ref()?;
        Some(run.links.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn counts(&self) -> UsageCounts {
        UsageCounts {
            searches: self.searches.load(Ordering::SeqCst),
            pages_read: self.pages.load(Ordering::SeqCst),
            browser_reads: self.browser_reads.load(Ordering::SeqCst),
        }
    }
}

static CHARACTER_REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("&#?[A-Za-z0-9]+;").expect("valid regex"));

fn in_full(url: &str) -> Option<String> {
    Url::parse(url).ok().map(String::from)
}

fn spellings(url: &str) -> impl Iterator<Item = String> {
    let with_fragment = in_full(url).filter(|u| u.contains('#'));
    url_key(url)
        .into_iter()
        .flat_map(move |key| [Some(key), with_fragment.clone()])
        .flatten()
}

/// Adds one unless `count` is at `max`. Counted before the check, since a
/// model can make several calls at once.
fn count_up_to(count: &AtomicUsize, max: usize) -> Result<(), ()> {
    if count.fetch_add(1, Ordering::SeqCst) < max {
        return Ok(());
    }
    count.fetch_sub(1, Ordering::SeqCst);
    Err(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn research(given: &str) -> WebUse {
        WebUse::for_research([given], Instant::now() + Duration::from_secs(60))
    }

    #[test]
    fn a_run_opens_only_links_it_was_given_or_found() {
        let web = research("Compare https://a.test/one and see");
        assert!(web.start_fetch("https://a.test/one").is_ok());
        assert!(web.start_fetch("https://a.test/one?q=task+text").is_err());
        web.record_fetched_page("https://a.test/one", "[next](https://b.test/two)[x](/y)");
        assert!(web.start_fetch("https://b.test/two").is_ok());
        assert!(web.start_fetch("https://c.test/").is_err());
    }

    #[test]
    fn reading_the_browser_ends_searching_and_fetching() {
        let web = research("https://a.test/");
        assert!(web.start_search().is_ok());
        web.start_browser_read().unwrap();
        assert!(web.start_search().unwrap_err().contains("signed-in"));
        assert!(web.start_fetch("https://a.test/").is_err());

        assert!(WebUse::for_chat(true).start_search().is_err());
        assert!(WebUse::for_chat(false).start_search().is_ok());
    }

    #[test]
    fn a_browser_that_isnt_there_ends_nothing() {
        let web = research("https://a.test/");
        web.start_browser_read().unwrap();
        web.no_browser_to_read();
        assert!(web.start_search().is_ok());

        // One failed look doesn't undo another that answered.
        web.start_browser_read().unwrap();
        web.start_browser_read().unwrap();
        web.no_browser_to_read();
        assert!(web.start_search().is_err());
    }

    #[test]
    fn caps_browser_reads_in_a_run() {
        let web = research("");
        for _ in 0..MAX_RUN_BROWSER_READS {
            web.start_browser_read().unwrap();
        }
        assert!(web.start_browser_read().is_err());
        assert_eq!(web.counts().browser_reads, MAX_RUN_BROWSER_READS);
    }

    #[test]
    fn caps_searches_and_pages() {
        let web = research("https://a.test/");
        for _ in 0..MAX_SEARCHES {
            web.start_search().unwrap();
        }
        assert!(web.start_search().is_err());
        for _ in 0..MAX_RUN_PAGES {
            web.start_fetch("https://a.test/").unwrap();
        }
        assert!(web.start_fetch("https://a.test/").is_err());
        assert_eq!(web.counts().searches, MAX_SEARCHES);
    }

    #[test]
    fn stops_fetching_when_time_or_steps_run_low() {
        let late = WebUse::for_research(["https://a.test/"], Instant::now());
        assert!(late.start_search().unwrap_err().contains("final report"));
        let web = research("https://a.test/");
        web.wrap_up();
        assert!(web.start_fetch("https://a.test/").is_err());
        assert!(web.start_browser_read().is_err());
    }
}
