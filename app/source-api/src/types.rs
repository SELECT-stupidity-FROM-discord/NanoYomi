use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UpdateStrategy {
    #[default]
    AlwaysUpdate,
    OnlyFetchOnce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TriState {
    Ignore,
    Include,
    Exclude,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SManga {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub url: String,
    pub title: Option<String>,
    pub thumbnail_url: Option<String>,
    pub artist: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub genre: Option<String>,
    pub status: i32,
    pub update_strategy: UpdateStrategy,
    pub initialized: bool,
    pub memo: Map<String, Value>,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Option::<String>::deserialize(deserializer).map(Option::unwrap_or_default)
}

impl Default for SManga {
    fn default() -> Self {
        Self {
            url: String::new(),
            title: None,
            thumbnail_url: None,
            artist: None,
            author: None,
            description: None,
            genre: None,
            status: 0,
            update_strategy: UpdateStrategy::AlwaysUpdate,
            initialized: false,
            memo: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SChapter {
    pub url: String,
    pub name: String,
    pub chapter_number: f32,
    pub scanlator: Option<String>,
    pub date_upload: i64,
    pub memo: Map<String, Value>,
}

impl Default for SChapter {
    fn default() -> Self {
        Self {
            url: String::new(),
            name: String::new(),
            chapter_number: -1.0,
            scanlator: None,
            date_upload: 0,
            memo: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub index: i32,
    pub url: String,
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangasPage {
    pub mangas: Vec<SManga>,
    pub has_next_page: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSelection {
    pub index: i32,
    pub ascending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Filter {
    Header {
        name: String,
    },
    Separator {
        name: String,
    },
    Select {
        name: String,
        values: Vec<String>,
        default: i32,
    },
    Text {
        name: String,
        default: String,
    },
    CheckBox {
        name: String,
        default: bool,
    },
    TriState {
        name: String,
        default: TriState,
    },
    Sort {
        name: String,
        values: Vec<String>,
        default: Option<SortSelection>,
    },
    Group {
        name: String,
        filters: Vec<Self>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterChange {
    pub position: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select_state: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_box_state: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tri_state: Option<TriState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_state: Option<SortSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_change: Option<Box<Self>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum Preference {
    SwitchPreference {
        key: Option<String>,
        title: Option<String>,
        summary: Option<String>,
        visible: bool,
        enabled: bool,
        current_value: Option<bool>,
        default: bool,
    },
    CheckBoxPreference {
        key: Option<String>,
        title: Option<String>,
        summary: Option<String>,
        visible: bool,
        enabled: bool,
        current_value: Option<bool>,
        default: bool,
    },
    EditTextPreference {
        key: Option<String>,
        title: Option<String>,
        summary: Option<String>,
        visible: bool,
        enabled: bool,
        current_value: Option<String>,
        default: Option<String>,
        dialog_title: Option<String>,
        dialog_message: Option<String>,
        text: Option<String>,
    },
    ListPreference {
        key: Option<String>,
        title: Option<String>,
        summary: Option<String>,
        visible: bool,
        enabled: bool,
        current_value: Option<String>,
        default: Option<String>,
        entries: Vec<String>,
        entry_values: Vec<String>,
    },
    MultiSelectListPreference {
        key: Option<String>,
        title: Option<String>,
        summary: Option<String>,
        visible: bool,
        enabled: bool,
        current_value: Option<Vec<String>>,
        default: Option<Vec<String>>,
        dialog_title: Option<String>,
        dialog_message: Option<String>,
        entries: Vec<String>,
        entry_values: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: i64,
    pub name: String,
    pub lang: String,
    pub supports_latest: bool,
    pub is_configurable: bool,
    pub display_name: String,
    pub base_url: Option<String>,
    pub home_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MangaUpdate {
    pub manga: SManga,
    pub chapters: Vec<SChapter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fetched {
    pub content_type: String,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Urls {
    pub manga_url: Option<String>,
    pub chapter_urls: Vec<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PrefValue {
    Bool(bool),
    Text(String),
    Multi(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    Progress { progress_token: u64, percent: i32 },
    Log { level: String, msg: String },
}

impl Notification {
    #[must_use]
    pub fn from_rpc(method: &str, params: Option<&Value>) -> Option<Self> {
        let params = params?;
        match method {
            "progress" => Some(Self::Progress {
                progress_token: params.get("progressToken")?.as_u64()?,
                percent: i32::try_from(params.get("percent")?.as_i64()?).ok()?,
            }),
            "log" => Some(Self::Log {
                level: params.get("level")?.as_str()?.to_owned(),
                msg: params.get("msg")?.as_str()?.to_owned(),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manga_with_null_url_decodes_as_empty() {
        let manga: SManga = serde_json::from_value(serde_json::json!({
            "url": null, "title": "t", "thumbnail_url": null, "artist": null, "author": null,
            "description": null, "genre": null, "status": 0, "update_strategy": "ALWAYS_UPDATE",
            "initialized": true, "memo": {}
        }))
        .unwrap();
        assert_eq!(manga.url, "");
        assert_eq!(manga.title.as_deref(), Some("t"));
    }
}
