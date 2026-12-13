pub mod call;
#[cfg(target_arch = "wasm32")]
pub mod guest;
#[cfg(target_arch = "wasm32")]
mod guest_v2;
pub mod http;
pub mod types;

use std::fmt;

pub use call::{Call, Descriptor, Manifest, Package, decode_error, encode_error};
pub use http::{Http, Request, Response};
pub use types::{
    Fetched, Filter, FilterChange, MangaUpdate, MangasPage, Notification, Page, PrefValue,
    Preference, SChapter, SManga, SortSelection, SourceInfo, TriState, UpdateStrategy, Urls,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SourceError {
    Http { code: u16 },
    Io { host_unreachable: bool },
    Unsupported,
    NotFound,
    Other(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http { code } => write!(formatter, "HTTP error: {code}"),
            Self::Io { host_unreachable } => {
                write!(formatter, "IO error (host unreachable: {host_unreachable})")
            }
            Self::Unsupported => write!(formatter, "unsupported operation"),
            Self::NotFound => write!(formatter, "source not found"),
            Self::Other(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for SourceError {}

pub type ProgressTx = tokio::sync::mpsc::Sender<i32>;

#[async_trait::async_trait]
pub trait Source: Send + Sync {
    fn info(&self) -> &SourceInfo;

    async fn popular(&self, page: i32) -> Result<MangasPage, SourceError>;

    async fn latest(&self, page: i32) -> Result<MangasPage, SourceError>;

    async fn search(
        &self,
        page: i32,
        query: &str,
        filters: &[FilterChange],
    ) -> Result<MangasPage, SourceError>;

    async fn filters(&self) -> Result<Vec<Filter>, SourceError>;

    async fn manga_update(
        &self,
        manga: SManga,
        chapters: Vec<SChapter>,
        details: bool,
        chapters_requested: bool,
    ) -> Result<MangaUpdate, SourceError>;

    async fn prepare_chapters(
        &self,
        _manga: &SManga,
        chapters: Vec<SChapter>,
    ) -> Result<Vec<SChapter>, SourceError> {
        Ok(chapters)
    }

    async fn urls(
        &self,
        manga: Option<&SManga>,
        chapters: &[SChapter],
    ) -> Result<(Option<String>, Vec<Option<String>>), SourceError>;

    async fn page_list(&self, chapter: &SChapter) -> Result<Vec<Page>, SourceError>;

    async fn image_url(&self, page: &Page) -> Result<String, SourceError>;

    async fn fetch_image(
        &self,
        page: &Page,
        progress: Option<ProgressTx>,
    ) -> Result<Fetched, SourceError>;

    async fn fetch_thumbnail(&self, url: &str) -> Result<Fetched, SourceError>;

    async fn preferences(&self) -> Result<Vec<Preference>, SourceError> {
        Ok(Vec::new())
    }

    async fn set_preference(
        &self,
        position: usize,
        value: PrefValue,
    ) -> Result<Vec<Preference>, SourceError>;
}
