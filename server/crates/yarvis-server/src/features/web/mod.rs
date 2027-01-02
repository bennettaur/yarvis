//! Public pages read as an anonymous visitor (`read_web_page`), and web
//! searches through a search provider (`web_search`).

pub mod extract;
pub mod fetch;
pub(crate) mod page_check;
pub mod provenance;
pub mod search;
pub mod tools;
pub mod usage;

/// Where searches go and how pages are fetched.
#[derive(Clone, Default)]
pub struct State {
    pub fetch: fetch::FetchOptions,
    pub search: search::Endpoints,
}
