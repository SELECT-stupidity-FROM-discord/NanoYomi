use super::*;
use serde_json::{Value, json};

fn rename(v: &mut Value, from: &str, to: &str) {
    if let Some(obj) = v.as_object_mut()
        && let Some(value) = obj.remove(from)
    {
        obj.insert(to.into(), value);
    }
}

fn manga(mut v: Value) -> Result<SManga, SourceError> {
    rename(&mut v, "thumbnailUrl", "thumbnail_url");
    rename(&mut v, "updateStrategy", "update_strategy");
    let mut fields = json!(SManga::default());
    fields
        .as_object_mut()
        .unwrap()
        .extend(v.as_object().ok_or(SourceError::NotFound)?.clone());
    serde_json::from_value(fields).map_err(error)
}

fn chapter(mut v: Value) -> Result<SChapter, SourceError> {
    rename(&mut v, "chapterNumber", "chapter_number");
    rename(&mut v, "dateUpload", "date_upload");
    let mut fields = json!(SChapter::default());
    fields
        .as_object_mut()
        .unwrap()
        .extend(v.as_object().ok_or(SourceError::NotFound)?.clone());
    serde_json::from_value(fields).map_err(error)
}

fn output(mut v: Value) -> Value {
    for m in v
        .get_mut("mangas")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        rename(m, "thumbnail_url", "thumbnailUrl");
        rename(m, "update_strategy", "updateStrategy");
    }
    if let Some(m) = v.get_mut("manga") {
        rename(m, "thumbnail_url", "thumbnailUrl");
        rename(m, "update_strategy", "updateStrategy");
    }
    if let Some(items) = v.get_mut("chapters").and_then(Value::as_array_mut) {
        for c in items {
            rename(c, "chapter_number", "chapterNumber");
            rename(c, "date_upload", "dateUpload");
        }
    }
    v
}

fn filters(items: &mut Value) {
    for item in items.as_array_mut().into_iter().flatten() {
        item["type"] = item["type"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .into();
        rename(item, "default", "state");
        match item["type"].as_str() {
            Some("group") => filters(&mut item["filters"]),
            Some("tristate") => {
                item["state"] = json!(match item["state"].as_str() {
                    Some("INCLUDE") => 1,
                    Some("EXCLUDE") => 2,
                    _ => 0,
                })
            }
            _ => (),
        }
    }
}

fn changes(items: &Value) -> Vec<FilterChange> {
    let mut result = vec![];
    for (i, item) in items.as_array().into_iter().flatten().enumerate() {
        let mut change = FilterChange {
            position: i as i32,
            ..Default::default()
        };
        let state = &item["state"];
        match item["type"].as_str().unwrap_or_default() {
            "group" => {
                for child in changes(&item["filters"]) {
                    result.push(FilterChange {
                        group_change: Some(Box::new(child)),
                        ..change.clone()
                    });
                }
                continue;
            }
            "tristate" => {
                change.tri_state = Some(match state.as_i64() {
                    Some(1) => TriState::Include,
                    Some(2) => TriState::Exclude,
                    _ => TriState::Ignore,
                })
            }
            "text" => change.text_state = state.as_str().map(str::to_owned),
            "checkbox" => change.check_box_state = state.as_bool(),
            "select" => change.select_state = state.as_i64().map(|i| i as i32),
            "sort" => change.sort_state = serde_json::from_value(state.clone()).ok(),
            _ => continue,
        }
        result.push(change);
    }
    result
}

fn setting(p: &Preference) -> Value {
    let mut v = json!(p);
    v["type"] = json!(match v["type"].as_str() {
        Some("ListPreference") => "list",
        Some("EditTextPreference") => "text",
        Some("MultiSelectListPreference") => "multi",
        _ => "switch",
    });
    v["value"] = if v["currentValue"].is_null() {
        v["default"].clone()
    } else {
        v["currentValue"].clone()
    };
    rename(&mut v, "entryValues", "values");
    rename(&mut v, "dialogMessage", "message");
    v
}

pub async fn apply(source: &wasm::WasmSource, key: &str, value: Value) -> Result<(), SourceError> {
    let prefs = source.preferences().await?;
    let index = prefs
        .iter()
        .position(|p| setting(p)["key"] == key)
        .ok_or(SourceError::NotFound)?;
    source
        .set_preference(index, serde_json::from_value(value).map_err(error)?)
        .await?;
    Ok(())
}

pub async fn call(
    source: &wasm::WasmSource,
    op: &str,
    p: Value,
    dir: &std::path::Path,
) -> Result<Value, SourceError> {
    let page = p["page"].as_i64().unwrap_or(1) as i32;
    let chapters = || {
        p["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .map(chapter)
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(match op {
        "popular" => output(json!(source.popular(page).await?)),
        "latest" => output(json!(source.latest(page).await?)),
        "search" => output(json!(
            source
                .search(
                    page,
                    p["query"].as_str().unwrap_or_default(),
                    &changes(&p["filters"])
                )
                .await?
        )),
        "filters" => {
            let mut v = json!(source.filters().await?);
            filters(&mut v);
            v
        }
        "update" => {
            let input = manga(p["manga"].clone())?;
            let mut update = source
                .manga_update(
                    input.clone(),
                    chapters()?,
                    p["needsDetails"].as_bool().unwrap_or(true),
                    p["needsChapters"].as_bool().unwrap_or(true),
                )
                .await?;
            if update.manga.url.is_empty() {
                update.manga.url = input.url;
            }
            if update.manga.title.is_none() {
                update.manga.title = input.title;
            }
            if !update.chapters.is_empty() {
                update.chapters = source
                    .prepare_chapters(&update.manga, update.chapters)
                    .await?;
            }
            output(json!(update))
        }
        "mangaUrl" => json!(source.urls(Some(&manga(p["manga"].clone())?), &[]).await?.0),
        "chapterUrl" => json!(
            source
                .urls(None, &[chapter(p["chapter"].clone())?])
                .await?
                .1
                .first()
        ),
        "pages" => json!(source.page_list(&chapter(p["chapter"].clone())?).await?),
        "download" => {
            let image = if p["page"].is_object() {
                let mut page: Page = serde_json::from_value(p["page"].clone()).map_err(error)?;
                if page.image_url.is_none() {
                    page.image_url = Some(source.image_url(&page).await?);
                }
                source.fetch_image(&page, None).await?
            } else {
                source
                    .fetch_thumbnail(p["url"].as_str().ok_or(SourceError::NotFound)?)
                    .await?
            };
            let file = tempfile::Builder::new()
                .prefix("img")
                .tempfile_in(dir)
                .map_err(error)?;
            tokio::fs::write(file.path(), image.body)
                .await
                .map_err(error)?;
            json!(file.keep().map_err(error)?.1)
        }
        "settings" => json!(
            source
                .preferences()
                .await?
                .iter()
                .map(setting)
                .filter(|v| v["visible"] == true && v["key"].is_string())
                .collect::<Vec<_>>()
        ),
        "setSetting" => {
            apply(
                source,
                p["key"].as_str().ok_or(SourceError::NotFound)?,
                p["value"].clone(),
            )
            .await?;
            json!(true)
        }
        _ => return Err(SourceError::Unsupported),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_filters_keep_positions() {
        let mut values = json!([{"type":"Header"},{"type":"Group","filters":[{"type":"TriState","default":"EXCLUDE"}]}]);
        filters(&mut values);
        let result = changes(&values);
        assert_eq!(result[0].position, 1);
        assert_eq!(
            result[0].group_change.as_ref().unwrap().tri_state,
            Some(TriState::Exclude)
        );
    }
    #[test]
    fn chapter_round_trip() {
        let item = json!({"url":"a","chapterNumber":2.5,"dateUpload":123,"memo":{"id":42}});
        let out = output(json!({"chapters":[chapter(item).unwrap()]}));
        assert_eq!(out["chapters"][0]["chapterNumber"], 2.5);
        assert_eq!(out["chapters"][0]["memo"]["id"], 42);
    }
}
