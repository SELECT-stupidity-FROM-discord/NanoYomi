//! Offline reader fixture. Only built by tests, never packaged with Nano.
use suwayomi_source_api::*;

struct Fixture(SourceInfo);

export_extension!(
    guest::Header {
        pkg: "nano.fixture",
        name: "Offline",
        lang: "en",
        version_code: 1,
        content_warning: 0
    },
    |_| -> guest::Sources {
        vec![Box::new(Fixture(SourceInfo {
            id: 9007199254740993,
            name: "Offline".into(),
            lang: "en".into(),
            supports_latest: true,
            is_configurable: false,
            display_name: "Offline".into(),
            base_url: None,
            home_url: None,
        }))]
    }
);

#[async_trait::async_trait]
impl Source for Fixture {
    fn info(&self) -> &SourceInfo {
        &self.0
    }
    async fn popular(&self, _: i32) -> Result<MangasPage, SourceError> {
        Ok(MangasPage {
            mangas: vec![SManga {
                url: "/book".into(),
                title: Some("Offline".into()),
                thumbnail_url: Some("/cover".into()),
                ..Default::default()
            }],
            has_next_page: false,
        })
    }
    async fn latest(&self, page: i32) -> Result<MangasPage, SourceError> {
        self.popular(page).await
    }
    async fn search(
        &self,
        page: i32,
        query: &str,
        _: &[FilterChange],
    ) -> Result<MangasPage, SourceError> {
        if query == "sandbox" {
            if std::fs::read_dir(".").is_ok() || std::env::vars().next().is_some() {
                return Err(SourceError::Other("Unexpected host access".into()));
            }
        }
        self.popular(page).await
    }
    async fn filters(&self) -> Result<Vec<Filter>, SourceError> {
        Ok(vec![])
    }
    async fn manga_update(
        &self,
        manga: SManga,
        _: Vec<SChapter>,
        _: bool,
        _: bool,
    ) -> Result<MangaUpdate, SourceError> {
        Ok(MangaUpdate {
            manga,
            chapters: vec![SChapter {
                url: "/chapter".into(),
                name: "One".into(),
                chapter_number: 1.,
                ..Default::default()
            }],
        })
    }
    async fn urls(
        &self,
        manga: Option<&SManga>,
        chapters: &[SChapter],
    ) -> Result<(Option<String>, Vec<Option<String>>), SourceError> {
        Ok((
            manga.map(|m| m.url.clone()),
            chapters.iter().map(|c| Some(c.url.clone())).collect(),
        ))
    }
    async fn page_list(&self, c: &SChapter) -> Result<Vec<Page>, SourceError> {
        if c.chapter_number != 1. {
            return Err(SourceError::NotFound);
        }
        Ok(vec![Page {
            index: 0,
            url: "/page".into(),
            image_url: None,
        }])
    }
    async fn image_url(&self, _: &Page) -> Result<String, SourceError> {
        Ok("/pixel".into())
    }
    async fn fetch_image(&self, p: &Page, _: Option<ProgressTx>) -> Result<Fetched, SourceError> {
        if p.image_url.as_deref() != Some("/pixel") {
            return Err(SourceError::NotFound);
        }
        self.fetch_thumbnail("/pixel").await
    }
    async fn fetch_thumbnail(&self, _: &str) -> Result<Fetched, SourceError> {
        Ok(Fetched{content_type:"image/gif".into(),body:b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;".to_vec()})
    }
    async fn set_preference(&self, _: usize, _: PrefValue) -> Result<Vec<Preference>, SourceError> {
        Err(SourceError::Unsupported)
    }
}
