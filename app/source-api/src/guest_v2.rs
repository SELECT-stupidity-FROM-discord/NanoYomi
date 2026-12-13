use serde_json::{Map, Value};

use crate::guest::bindings::suwayomi::extension::types as wit;
use crate::{
    Fetched, Filter, FilterChange, MangaUpdate, MangasPage, Manifest, Page, PrefValue, Preference,
    SChapter, SManga, SortSelection, SourceError, SourceInfo, TriState, UpdateStrategy, Urls,
};

fn encode_memo(memo: &Map<String, Value>) -> Option<String> {
    (!memo.is_empty()).then(|| serde_json::to_string(memo).unwrap_or_default())
}

fn decode_memo(memo: Option<&str>) -> Map<String, Value> {
    memo.filter(|text| !text.is_empty())
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

pub(crate) fn from_wit_strategy(strategy: wit::UpdateStrategy) -> UpdateStrategy {
    match strategy {
        wit::UpdateStrategy::AlwaysUpdate => UpdateStrategy::AlwaysUpdate,
        wit::UpdateStrategy::OnlyFetchOnce => UpdateStrategy::OnlyFetchOnce,
    }
}

pub(crate) fn to_wit_strategy(strategy: UpdateStrategy) -> wit::UpdateStrategy {
    match strategy {
        UpdateStrategy::AlwaysUpdate => wit::UpdateStrategy::AlwaysUpdate,
        UpdateStrategy::OnlyFetchOnce => wit::UpdateStrategy::OnlyFetchOnce,
    }
}

pub(crate) fn from_wit_tri_state(state: wit::TriState) -> TriState {
    match state {
        wit::TriState::Ignore => TriState::Ignore,
        wit::TriState::Include => TriState::Include,
        wit::TriState::Exclude => TriState::Exclude,
    }
}

pub(crate) fn to_wit_tri_state(state: TriState) -> wit::TriState {
    match state {
        TriState::Ignore => wit::TriState::Ignore,
        TriState::Include => wit::TriState::Include,
        TriState::Exclude => wit::TriState::Exclude,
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

pub(crate) fn to_wit_manga(manga: SManga) -> wit::SManga {
    let memo = encode_memo(&manga.memo);
    wit::SManga {
        url: manga.url,
        title: manga.title,
        thumbnail_url: manga.thumbnail_url,
        artist: manga.artist,
        author: manga.author,
        description: manga.description,
        genre: manga.genre,
        status: manga.status,
        update_strategy: to_wit_strategy(manga.update_strategy),
        initialized: manga.initialized,
        memo,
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

pub(crate) fn to_wit_chapter(chapter: SChapter) -> wit::SChapter {
    let memo = encode_memo(&chapter.memo);
    wit::SChapter {
        url: chapter.url,
        name: chapter.name,
        chapter_number: chapter.chapter_number,
        scanlator: chapter.scanlator,
        date_upload: chapter.date_upload,
        memo,
    }
}

pub(crate) fn from_wit_page(page: wit::Page) -> Page {
    Page {
        index: page.index,
        url: page.url,
        image_url: page.image_url,
    }
}

pub(crate) fn to_wit_page(page: Page) -> wit::Page {
    wit::Page {
        index: page.index,
        url: page.url,
        image_url: page.image_url,
    }
}

pub(crate) fn to_wit_mangas_page(page: MangasPage) -> wit::MangasPage {
    wit::MangasPage {
        mangas: page.mangas.into_iter().map(to_wit_manga).collect(),
        has_next_page: page.has_next_page,
    }
}

pub(crate) fn to_wit_manga_update(update: MangaUpdate) -> wit::MangaUpdate {
    wit::MangaUpdate {
        manga: to_wit_manga(update.manga),
        chapters: update.chapters.into_iter().map(to_wit_chapter).collect(),
    }
}

fn push_filter(nodes: &mut Vec<wit::FilterNode>, filter: Filter) -> u32 {
    let node = match filter {
        Filter::Header { name } => wit::FilterNode::Header(name),
        Filter::Separator { name } => wit::FilterNode::Separator(name),
        Filter::Select {
            name,
            values,
            default,
        } => wit::FilterNode::Select(wit::SelectFilter {
            name,
            values,
            default_value: default,
        }),
        Filter::Text { name, default } => wit::FilterNode::Text(wit::TextFilter {
            name,
            default_value: default,
        }),
        Filter::CheckBox { name, default } => wit::FilterNode::CheckBox(wit::CheckBoxFilter {
            name,
            default_value: default,
        }),
        Filter::TriState { name, default } => wit::FilterNode::TriState(wit::TriStateFilter {
            name,
            default_value: to_wit_tri_state(default),
        }),
        Filter::Sort {
            name,
            values,
            default,
        } => wit::FilterNode::Sort(wit::SortFilter {
            name,
            values,
            default_value: default.map(|selection| wit::SortSelection {
                index: selection.index,
                ascending: selection.ascending,
            }),
        }),
        Filter::Group { name, filters } => {
            let children = filters
                .into_iter()
                .map(|child| push_filter(nodes, child))
                .collect();
            wit::FilterNode::Group(wit::GroupFilter { name, children })
        }
    };
    let index = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
    nodes.push(node);
    index
}

pub(crate) fn to_wit_filters(filters: Vec<Filter>) -> wit::FilterList {
    let mut nodes = Vec::new();
    let roots = filters
        .into_iter()
        .map(|filter| push_filter(&mut nodes, filter))
        .collect();
    wit::FilterList { nodes, roots }
}

pub(crate) fn from_wit_filter_change(change: wit::FilterChange) -> Option<FilterChange> {
    let mut current: Option<FilterChange> = None;
    for step in change.steps.into_iter().rev() {
        current = Some(FilterChange {
            position: step.position,
            select_state: step.select_state,
            text_state: step.text_state,
            check_box_state: step.check_box_state,
            tri_state: step.tri_state.map(from_wit_tri_state),
            sort_state: step.sort_state.map(|selection| SortSelection {
                index: selection.index,
                ascending: selection.ascending,
            }),
            group_change: current.map(Box::new),
        });
    }
    current
}

fn wit_pref(
    key: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    visible: bool,
    enabled: bool,
    kind: wit::PreferenceKind,
) -> wit::Preference {
    wit::Preference {
        key,
        title,
        summary,
        visible,
        enabled,
        kind,
    }
}

fn to_wit_bool_pref(current_value: Option<bool>, default_value: bool) -> wit::BoolPreference {
    wit::BoolPreference {
        current_value,
        default_value,
    }
}

fn to_wit_list_pref(pref: Preference) -> wit::Preference {
    match pref {
        Preference::ListPreference {
            key,
            title,
            summary,
            visible,
            enabled,
            current_value,
            default,
            entries,
            entry_values,
        } => wit_pref(
            key,
            title,
            summary,
            visible,
            enabled,
            wit::PreferenceKind::ListPref(wit::ListPreference {
                current_value,
                default_value: default,
                entries,
                entry_values,
            }),
        ),
        Preference::MultiSelectListPreference {
            key,
            title,
            summary,
            visible,
            enabled,
            current_value,
            default,
            dialog_title,
            dialog_message,
            entries,
            entry_values,
        } => wit_pref(
            key,
            title,
            summary,
            visible,
            enabled,
            wit::PreferenceKind::MultiSelectListPref(wit::MultiSelectListPreference {
                current_value,
                default_value: default,
                dialog_title,
                dialog_message,
                entries,
                entry_values,
            }),
        ),
        other => to_wit_preference(other),
    }
}

pub(crate) fn to_wit_preference(pref: Preference) -> wit::Preference {
    match pref {
        Preference::SwitchPreference {
            key,
            title,
            summary,
            visible,
            enabled,
            current_value,
            default,
        } => wit_pref(
            key,
            title,
            summary,
            visible,
            enabled,
            wit::PreferenceKind::SwitchPref(to_wit_bool_pref(current_value, default)),
        ),
        Preference::CheckBoxPreference {
            key,
            title,
            summary,
            visible,
            enabled,
            current_value,
            default,
        } => wit_pref(
            key,
            title,
            summary,
            visible,
            enabled,
            wit::PreferenceKind::CheckBoxPref(to_wit_bool_pref(current_value, default)),
        ),
        Preference::EditTextPreference {
            key,
            title,
            summary,
            visible,
            enabled,
            current_value,
            default,
            dialog_title,
            dialog_message,
            text,
        } => wit_pref(
            key,
            title,
            summary,
            visible,
            enabled,
            wit::PreferenceKind::EditTextPref(wit::EditTextPreference {
                current_value,
                default_value: default,
                dialog_title,
                dialog_message,
                text,
            }),
        ),
        other => to_wit_list_pref(other),
    }
}

pub(crate) fn from_wit_pref_value(value: wit::PrefValue) -> PrefValue {
    match value {
        wit::PrefValue::BoolVal(value) => PrefValue::Bool(value),
        wit::PrefValue::Text(value) => PrefValue::Text(value),
        wit::PrefValue::Multi(value) => PrefValue::Multi(value),
    }
}

pub(crate) fn to_wit_source_info(info: SourceInfo) -> wit::SourceInfo {
    wit::SourceInfo {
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

pub(crate) fn to_wit_manifest(manifest: Manifest) -> wit::Manifest {
    wit::Manifest {
        pkg: manifest.pkg,
        name: manifest.name,
        lang: manifest.lang,
        version_code: manifest.version_code,
        content_warning: manifest.content_warning,
        sources: manifest
            .sources
            .into_iter()
            .map(to_wit_source_info)
            .collect(),
    }
}

pub(crate) fn to_wit_fetched(fetched: Fetched) -> wit::Fetched {
    wit::Fetched {
        content_type: fetched.content_type,
        body: fetched.body,
    }
}

pub(crate) fn to_wit_urls(urls: Urls) -> wit::Urls {
    wit::Urls {
        manga_url: urls.manga_url,
        chapter_urls: urls.chapter_urls,
    }
}

pub(crate) fn to_wit_error(error: SourceError) -> wit::SourceError {
    match error {
        SourceError::Http { code } => wit::SourceError::Http(code),
        SourceError::Io { host_unreachable } => wit::SourceError::Io(host_unreachable),
        SourceError::Unsupported => wit::SourceError::Unsupported,
        SourceError::NotFound => wit::SourceError::NotFound,
        SourceError::Other(message) => wit::SourceError::Other(message),
    }
}
