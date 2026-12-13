use serde::{Deserialize, Serialize};

use crate::{FilterChange, Page, PrefValue, SChapter, SManga, Source, SourceError, SourceInfo};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Call {
    Popular {
        page: i32,
    },
    Latest {
        page: i32,
    },
    Search {
        page: i32,
        query: String,
        filters: Vec<FilterChange>,
    },
    Filters,
    MangaUpdate {
        manga: SManga,
        chapters: Vec<SChapter>,
        details: bool,
        chapters_requested: bool,
    },
    PrepareChapters {
        manga: SManga,
        chapters: Vec<SChapter>,
    },
    Urls {
        manga: Option<SManga>,
        chapters: Vec<SChapter>,
    },
    PageList {
        chapter: SChapter,
    },
    ImageUrl {
        page: Page,
    },
    Preferences,
    SetPreference {
        position: usize,
        value: PrefValue,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub pkg: String,
    pub name: String,
    pub lang: String,
    pub version_code: i64,
    #[serde(default)]
    pub content_warning: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor<S> {
    pub package: Package,
    pub sites: Vec<S>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub pkg: String,
    pub name: String,
    pub lang: String,
    pub version_code: i64,
    pub content_warning: i64,
    pub sources: Vec<SourceInfo>,
}

fn encode(value: impl Serialize) -> Result<String, SourceError> {
    serde_json::to_string(&value).map_err(|error| SourceError::Other(error.to_string()))
}

impl Call {
    pub async fn run(self, source: &dyn Source) -> Result<String, SourceError> {
        match self {
            Self::Popular { page } => encode(source.popular(page).await?),
            Self::Latest { page } => encode(source.latest(page).await?),
            Self::Search {
                page,
                query,
                filters,
            } => encode(source.search(page, &query, &filters).await?),
            Self::Filters => encode(source.filters().await?),
            Self::MangaUpdate {
                manga,
                chapters,
                details,
                chapters_requested,
            } => encode(
                source
                    .manga_update(manga, chapters, details, chapters_requested)
                    .await?,
            ),
            Self::PrepareChapters { manga, chapters } => {
                encode(source.prepare_chapters(&manga, chapters).await?)
            }
            Self::Urls { manga, chapters } => encode(source.urls(manga.as_ref(), &chapters).await?),
            Self::PageList { chapter } => encode(source.page_list(&chapter).await?),
            Self::ImageUrl { page } => encode(source.image_url(&page).await?),
            Self::Preferences => encode(source.preferences().await?),
            Self::SetPreference { position, value } => {
                encode(source.set_preference(position, value).await?)
            }
        }
    }
}

#[must_use]
pub fn encode_error(error: &SourceError) -> String {
    serde_json::to_string(error).unwrap_or_else(|_| error.to_string())
}

#[must_use]
pub fn decode_error(text: &str) -> SourceError {
    serde_json::from_str(text).unwrap_or_else(|_| SourceError::Other(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_and_errors_round_trip_as_json() {
        let call = Call::Search {
            page: 2,
            query: "fox".to_owned(),
            filters: Vec::new(),
        };
        let text = serde_json::to_string(&call).unwrap();
        assert!(text.contains("\"method\":\"search\""));
        assert_eq!(serde_json::from_str::<Call>(&text).unwrap(), call);
        for error in [
            SourceError::Http { code: 503 },
            SourceError::Io {
                host_unreachable: true,
            },
            SourceError::NotFound,
            SourceError::Other("x".to_owned()),
        ] {
            assert_eq!(decode_error(&encode_error(&error)), error);
        }
        assert_eq!(decode_error("boom"), SourceError::Other("boom".to_owned()));
    }
}
