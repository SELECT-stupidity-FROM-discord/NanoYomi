// Adapted from koma-reader/koma-server, source-host (MPL-2.0).
use serde_json::{Map, Value};
use suwayomi_source_api::Manifest;

use super::SourceError;
use super::types::{
    Fetched, Filter, FilterChange, MangaUpdate, MangasPage, Page, PrefValue, Preference, SChapter,
    SManga, SortSelection, SourceInfo, TriState, UpdateStrategy,
};

wasmtime::component::bindgen!({
    path: "source-api/wit",
    world: "extension-v2",
    imports: { default: async },
    exports: { default: async },
});

pub(crate) use suwayomi::extension::types as wit;

const MAX_FILTER_DEPTH: usize = 16;

fn encode_memo(memo: &Map<String, Value>) -> Option<String> {
    (!memo.is_empty()).then(|| serde_json::to_string(memo).unwrap_or_default())
}

fn decode_memo(memo: Option<&str>) -> Map<String, Value> {
    memo.filter(|text| !text.is_empty())
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

fn to_wit_strategy(strategy: UpdateStrategy) -> wit::UpdateStrategy {
    match strategy {
        UpdateStrategy::AlwaysUpdate => wit::UpdateStrategy::AlwaysUpdate,
        UpdateStrategy::OnlyFetchOnce => wit::UpdateStrategy::OnlyFetchOnce,
    }
}

fn from_wit_strategy(strategy: wit::UpdateStrategy) -> UpdateStrategy {
    match strategy {
        wit::UpdateStrategy::AlwaysUpdate => UpdateStrategy::AlwaysUpdate,
        wit::UpdateStrategy::OnlyFetchOnce => UpdateStrategy::OnlyFetchOnce,
    }
}

fn to_wit_tri_state(state: TriState) -> wit::TriState {
    match state {
        TriState::Ignore => wit::TriState::Ignore,
        TriState::Include => wit::TriState::Include,
        TriState::Exclude => wit::TriState::Exclude,
    }
}

fn from_wit_tri_state(state: wit::TriState) -> TriState {
    match state {
        wit::TriState::Ignore => TriState::Ignore,
        wit::TriState::Include => TriState::Include,
        wit::TriState::Exclude => TriState::Exclude,
    }
}

pub(crate) fn to_wit_manga(manga: &SManga) -> wit::SManga {
    wit::SManga {
        url: manga.url.clone(),
        title: manga.title.clone(),
        thumbnail_url: manga.thumbnail_url.clone(),
        artist: manga.artist.clone(),
        author: manga.author.clone(),
        description: manga.description.clone(),
        genre: manga.genre.clone(),
        status: manga.status,
        update_strategy: to_wit_strategy(manga.update_strategy),
        initialized: manga.initialized,
        memo: encode_memo(&manga.memo),
    }
}

pub(crate) fn from_wit_manga(manga: wit::SManga) -> SManga {
    SManga {
        url: manga.url,
        title: manga.title,
        thumbnail_url: manga.thumbnail_url,
        artist: manga.artist,
        author: manga.author,
        description: manga.description,
        genre: manga.genre,
        status: manga.status,
        update_strategy: from_wit_strategy(manga.update_strategy),
        initialized: manga.initialized,
        memo: decode_memo(manga.memo.as_deref()),
    }
}

pub(crate) fn to_wit_chapter(chapter: &SChapter) -> wit::SChapter {
    wit::SChapter {
        url: chapter.url.clone(),
        name: chapter.name.clone(),
        chapter_number: chapter.chapter_number,
        scanlator: chapter.scanlator.clone(),
        date_upload: chapter.date_upload,
        memo: encode_memo(&chapter.memo),
    }
}

pub(crate) fn from_wit_chapter(chapter: wit::SChapter) -> SChapter {
    SChapter {
        url: chapter.url,
        name: chapter.name,
        chapter_number: chapter.chapter_number,
        scanlator: chapter.scanlator,
        date_upload: chapter.date_upload,
        memo: decode_memo(chapter.memo.as_deref()),
    }
}

pub(crate) fn to_wit_page(page: &Page) -> wit::Page {
    wit::Page {
        index: page.index,
        url: page.url.clone(),
        image_url: page.image_url.clone(),
    }
}

pub(crate) fn from_wit_page(page: wit::Page) -> Page {
    Page {
        index: page.index,
        url: page.url,
        image_url: page.image_url,
    }
}

pub(crate) fn from_wit_mangas_page(page: wit::MangasPage) -> MangasPage {
    MangasPage {
        mangas: page.mangas.into_iter().map(from_wit_manga).collect(),
        has_next_page: page.has_next_page,
    }
}

pub(crate) fn from_wit_manga_update(update: wit::MangaUpdate) -> MangaUpdate {
    MangaUpdate {
        manga: from_wit_manga(update.manga),
        chapters: update.chapters.into_iter().map(from_wit_chapter).collect(),
    }
}

fn decode_filter_node(
    nodes: &[wit::FilterNode],
    index: u32,
    depth: usize,
) -> Result<Filter, SourceError> {
    if depth > MAX_FILTER_DEPTH {
        return Err(SourceError::Other(
            "filter nesting limit exceeded".to_owned(),
        ));
    }
    let idx = usize::try_from(index)
        .map_err(|_| SourceError::Other("filter index overflow".to_owned()))?;
    let node = nodes
        .get(idx)
        .ok_or_else(|| SourceError::Other(format!("filter index {index} out of bounds")))?;
    match node {
        wit::FilterNode::Header(name) => Ok(Filter::Header { name: name.clone() }),
        wit::FilterNode::Separator(name) => Ok(Filter::Separator { name: name.clone() }),
        wit::FilterNode::Select(select) => Ok(Filter::Select {
            name: select.name.clone(),
            values: select.values.clone(),
            default: select.default_value,
        }),
        wit::FilterNode::Text(text) => Ok(Filter::Text {
            name: text.name.clone(),
            default: text.default_value.clone(),
        }),
        wit::FilterNode::CheckBox(checkbox) => Ok(Filter::CheckBox {
            name: checkbox.name.clone(),
            default: checkbox.default_value,
        }),
        wit::FilterNode::TriState(tri) => Ok(Filter::TriState {
            name: tri.name.clone(),
            default: from_wit_tri_state(tri.default_value),
        }),
        wit::FilterNode::Sort(sort) => Ok(Filter::Sort {
            name: sort.name.clone(),
            values: sort.values.clone(),
            default: sort.default_value.map(|selection| SortSelection {
                index: selection.index,
                ascending: selection.ascending,
            }),
        }),
        wit::FilterNode::Group(group) => {
            let filters = group
                .children
                .iter()
                .map(|&child| decode_filter_node(nodes, child, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Filter::Group {
                name: group.name.clone(),
                filters,
            })
        }
    }
}

pub(crate) fn from_wit_filters(list: &wit::FilterList) -> Result<Vec<Filter>, SourceError> {
    list.roots
        .iter()
        .map(|&root| decode_filter_node(&list.nodes, root, 0))
        .collect()
}

pub(crate) fn to_wit_filter_change(change: &FilterChange) -> wit::FilterChange {
    let mut steps = Vec::new();
    let mut current = Some(change);
    while let Some(item) = current {
        steps.push(wit::FilterChangeStep {
            position: item.position,
            select_state: item.select_state,
            text_state: item.text_state.clone(),
            check_box_state: item.check_box_state,
            tri_state: item.tri_state.map(to_wit_tri_state),
            sort_state: item.sort_state.map(|selection| wit::SortSelection {
                index: selection.index,
                ascending: selection.ascending,
            }),
        });
        current = item.group_change.as_deref();
    }
    wit::FilterChange { steps }
}

pub(crate) fn from_wit_preference(pref: wit::Preference) -> Preference {
    match pref.kind {
        wit::PreferenceKind::SwitchPref(inner) => Preference::SwitchPreference {
            key: pref.key,
            title: pref.title,
            summary: pref.summary,
            visible: pref.visible,
            enabled: pref.enabled,
            current_value: inner.current_value,
            default: inner.default_value,
        },
        wit::PreferenceKind::CheckBoxPref(inner) => Preference::CheckBoxPreference {
            key: pref.key,
            title: pref.title,
            summary: pref.summary,
            visible: pref.visible,
            enabled: pref.enabled,
            current_value: inner.current_value,
            default: inner.default_value,
        },
        wit::PreferenceKind::EditTextPref(inner) => Preference::EditTextPreference {
            key: pref.key,
            title: pref.title,
            summary: pref.summary,
            visible: pref.visible,
            enabled: pref.enabled,
            current_value: inner.current_value,
            default: inner.default_value,
            dialog_title: inner.dialog_title,
            dialog_message: inner.dialog_message,
            text: inner.text,
        },
        wit::PreferenceKind::ListPref(inner) => Preference::ListPreference {
            key: pref.key,
            title: pref.title,
            summary: pref.summary,
            visible: pref.visible,
            enabled: pref.enabled,
            current_value: inner.current_value,
            default: inner.default_value,
            entries: inner.entries,
            entry_values: inner.entry_values,
        },
        wit::PreferenceKind::MultiSelectListPref(inner) => Preference::MultiSelectListPreference {
            key: pref.key,
            title: pref.title,
            summary: pref.summary,
            visible: pref.visible,
            enabled: pref.enabled,
            current_value: inner.current_value,
            default: inner.default_value,
            dialog_title: inner.dialog_title,
            dialog_message: inner.dialog_message,
            entries: inner.entries,
            entry_values: inner.entry_values,
        },
    }
}

pub(crate) fn to_wit_pref_value(value: &PrefValue) -> wit::PrefValue {
    match value {
        PrefValue::Bool(flag) => wit::PrefValue::BoolVal(*flag),
        PrefValue::Text(text) => wit::PrefValue::Text(text.clone()),
        PrefValue::Multi(items) => wit::PrefValue::Multi(items.clone()),
    }
}

pub(crate) fn from_wit_source_info(info: wit::SourceInfo) -> SourceInfo {
    SourceInfo {
        id: info.id,
        name: info.name,
        lang: info.lang,
        supports_latest: info.supports_latest,
        is_configurable: info.is_configurable,
        display_name: info.display_name,
        base_url: info.base_url,
        home_url: info.home_url,
    }
}

pub(crate) fn from_wit_manifest(manifest: wit::Manifest) -> Manifest {
    Manifest {
        pkg: manifest.pkg,
        name: manifest.name,
        lang: manifest.lang,
        version_code: manifest.version_code,
        content_warning: manifest.content_warning,
        sources: manifest
            .sources
            .into_iter()
            .map(from_wit_source_info)
            .collect(),
    }
}

pub(crate) fn from_wit_fetched(fetched: wit::Fetched) -> Fetched {
    Fetched {
        content_type: fetched.content_type,
        body: fetched.body,
    }
}

pub(crate) fn from_wit_urls(urls: wit::Urls) -> (Option<String>, Vec<Option<String>>) {
    (urls.manga_url, urls.chapter_urls)
}

pub(crate) fn from_wit_error(error: wit::SourceError) -> SourceError {
    match error {
        wit::SourceError::Http(code) => SourceError::Http { code },
        wit::SourceError::Io(host_unreachable) => SourceError::Io { host_unreachable },
        wit::SourceError::Unsupported => SourceError::Unsupported,
        wit::SourceError::NotFound => SourceError::NotFound,
        wit::SourceError::Other(message) => SourceError::Other(message),
    }
}
