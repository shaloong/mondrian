//! Project document history. Only canonical clip content is interpreted.
//! The archive envelope and the embedded library have independent versions.

use super::{JsonMigrationRegistry, JsonMigrationStep, PROJECT_DOCUMENT_SCHEMA_VERSION};
use anyhow::Context;
use mondrian_core::BasicTitle;
use serde_json::{json, Value};

pub(super) const DOCUMENT_MIGRATIONS: JsonMigrationRegistry = JsonMigrationRegistry::new(
    "project document",
    "schema_version",
    PROJECT_DOCUMENT_SCHEMA_VERSION,
    &[
        JsonMigrationStep {
            from: 31,
            to: 32,
            migrate: migrate_document_v31_to_v32,
        },
        JsonMigrationStep {
            from: 32,
            to: 33,
            migrate: migrate_document_v32_to_v33,
        },
        JsonMigrationStep {
            from: 33,
            to: 34,
            migrate: migrate_document_v33_to_v34,
        },
        JsonMigrationStep {
            from: 34,
            to: 35,
            migrate: migrate_document_v34_to_v35,
        },
        picture_schema(35),
        picture_schema(36),
        picture_schema(37),
        picture_schema(38),
        picture_schema(39),
        picture_schema(40),
        picture_schema(41),
        picture_schema(42),
    ],
);

// Schema 32 prevents an older archive reader from silently discarding scores.
// A real v31 document has no authored Notes. Preserve every other JSON value;
// do not reinterpret a nonempty/new malformed score mislabeled as legacy.
fn migrate_document_v31_to_v32(mut value: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    let sequences = value
        .get("sequences")
        .and_then(|collection| collection.get("sequences"))
        .and_then(serde_json::Value::as_array)
        .context("schema-31 document has no Sequence collection")?;
    for sequence in sequences {
        let program = sequence
            .get("audio_program")
            .and_then(serde_json::Value::as_object)
            .context("schema-31 Sequence has no AudioProgram")?;
        if program
            .get("note_lanes")
            .is_some_and(|notes| !notes.as_array().is_some_and(Vec::is_empty))
        {
            anyhow::bail!("schema-31 document cannot contain authored audio notes");
        }
    }
    value["schema_version"] = serde_json::json!(32);
    Ok(value)
}
// New endpoints are a closed author-schema extension, not an archive/container change.
fn migrate_document_v32_to_v33(mut value: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    let sequences = value
        .get("sequences")
        .and_then(|collection| collection.get("sequences"))
        .and_then(serde_json::Value::as_array)
        .context("schema-32 document has no Sequence collection")?;
    for sequence in sequences {
        let program = sequence
            .get("audio_program")
            .and_then(serde_json::Value::as_object)
            .context("schema-32 Sequence has no AudioProgram")?;
        for name in ["routes", "sidechain_routes"] {
            if let Some(routes) = program.get(name) {
                for route in routes.as_array().context("schema-32 routes must be an array")? {
                    if route
                        .get("source")
                        .and_then(serde_json::Value::as_object)
                        .is_some_and(|source| source.contains_key("ProcessorOutput"))
                    {
                        anyhow::bail!(
                            "schema-32 document cannot contain processor output endpoints"
                        );
                    }
                }
            }
        }
    }
    value["schema_version"] = serde_json::json!(33);
    Ok(value)
}

// The reference is a new authored value, not an archive or library format.
// Legacy absence/null means None. Never reinterpret a reference mislabeled v33.
fn migrate_document_v33_to_v34(mut value: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    let sequences = value
        .get("sequences")
        .and_then(|collection| collection.get("sequences"))
        .and_then(serde_json::Value::as_array)
        .context("schema-33 document has no Sequence collection")?;
    for sequence in sequences {
        let program = sequence
            .get("audio_program")
            .and_then(serde_json::Value::as_object)
            .context("schema-33 Sequence has no AudioProgram")?;
        if program
            .get("musical_time_reference")
            .is_some_and(|reference| !reference.is_null())
        {
            anyhow::bail!("schema-33 document cannot contain an authored musical time reference");
        }
    }
    value["schema_version"] = serde_json::json!(34);
    Ok(value)
}

// Old documents have no authored meter. Preserve absence, never infer 4/4,
// and do not admit a new authored meter mislabeled as schema 34.
fn migrate_document_v34_to_v35(mut value: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    let sequences = value
        .get("sequences")
        .and_then(|collection| collection.get("sequences"))
        .and_then(serde_json::Value::as_array)
        .context("schema-34 document has no Sequence collection")?;
    for sequence in sequences {
        if sequence
            .get("audio_program")
            .and_then(|program| program.get("musical_time_reference"))
            .and_then(|reference| reference.get("time_signature"))
            .is_some_and(|signature| !signature.is_null())
        {
            anyhow::bail!("schema-34 document cannot contain an authored time signature");
        }
    }
    value["schema_version"] = serde_json::json!(35);
    Ok(value)
}

// Develop introduced named input edges at 36. The title branch independently
// used 36 through 42. Early integrated builds wrote both extensions as 36.
// Advancing a 36 document through 37 would incorrectly reinterpret it as
// a title-only document with a legacy boolean timecode flag.
const fn picture_schema(from: u32) -> JsonMigrationStep {
    JsonMigrationStep { from, to: 43, migrate: migrate_picture_schema }
}

fn migrate_picture_schema(mut document: Value) -> anyhow::Result<Value> {
    let schema = DOCUMENT_MIGRATIONS.source_version(&document)?;
    let mut decoration_layout = None;
    let mut decoration_paths = None;
    visit_clips(&mut document, schema, |clip| {
        anyhow::ensure!(
            schema == 36 || clip.get("effect_image_inputs").is_none(),
            "schema-{schema} document cannot contain authored image input connections"
        );
        let Some(title) = basic_title(clip, schema)? else {
            return Ok(());
        };
        if schema <= 36 {
            anyhow::ensure!(
                title.get("timecode").is_none(),
                "schema-{schema} Basic Title cannot contain Timecode Title settings"
            );
            let paths = decoration_paths.get_or_insert_with(|| {
                BasicTitle::decoration_defaults()
                    .iter()
                    .map(|(path, _)| path.to_owned())
                    .collect::<Vec<_>>()
            });
            let has_kind = title.get("content_kind").is_some();
            let fields = title
                .pointer_mut("/properties/properties")
                .and_then(Value::as_object_mut)
                .with_context(|| format!("schema-{schema} Basic Title has no property map"))?;
            let mut present = 0;
            for path in paths.iter() {
                if fields.contains_key(path) {
                    anyhow::ensure!(
                        schema != 35,
                        "schema-35 Basic Title cannot contain decoration property `{path}`"
                    );
                    present += 1;
                }
            }
            let decorated = present == paths.len();
            anyhow::ensure!(
                present == 0 || decorated,
                "schema-{schema} Basic Title has partial decoration properties"
            );
            anyhow::ensure!(!has_kind || decorated, "schema-{schema} undecorated Basic Title cannot contain a native title content kind");
            anyhow::ensure!(
                *decoration_layout.get_or_insert(decorated) == decorated,
                "schema-{schema} document mixes incompatible Basic Title layouts"
            );
            if !decorated {
                // Each owner needs new track identities. No existing property
                // or descriptor can be overwritten, including explicit nulls.
                let mut defaults = serde_json::to_value(BasicTitle::decoration_defaults())?;
                let additions = defaults
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                    .context("Basic Title decoration defaults have no property map")?;
                fields.append(additions);
            }
        } else {
            migrate_title_kind(title, schema)?;
        }
        Ok(())
    })?;
    document["schema_version"] = json!(43);
    Ok(document)
}

fn migrate_title_kind(title: &mut Value, schema: u32) -> anyhow::Result<()> {
    let fields = title
        .as_object_mut()
        .with_context(|| format!("schema-{schema} Basic Title is not an object"))?;
    if schema == 37 {
        anyhow::ensure!(
            !fields.contains_key("content_kind"),
            "schema-37 Basic Title cannot contain a native title content kind"
        );
        match fields.remove("timecode") {
            Some(Value::Bool(true)) => {
                fields.insert("content_kind".into(), json!("timecode"));
            }
            Some(Value::Bool(false)) | None => {}
            Some(_) => anyhow::bail!("schema-37 Basic Title timecode flag must be boolean"),
        }
    } else {
        anyhow::ensure!(
            !fields.contains_key("timecode"),
            "schema-{schema} Basic Title cannot contain the legacy timecode flag"
        );
    }
    match fields.get("content_kind").and_then(Value::as_str) {
        Some("clip_info") if schema < 39 => {
            anyhow::bail!("schema-{schema} Basic Title cannot contain Clip Info settings")
        }
        Some("metadata_burn_in") if schema < 40 => {
            anyhow::bail!("schema-{schema} Basic Title cannot contain Metadata Burn-in settings")
        }
        // The shared BasicTitle reader owns the legacy v40/v41 option lists,
        // including those decoded outside Project archives.
        _ => Ok(()),
    }
}

fn basic_title(clip: &mut Value, schema: u32) -> anyhow::Result<Option<&mut Value>> {
    let Some(content) = clip.get_mut("content") else {
        return Ok(None);
    };
    if content.get("type").and_then(Value::as_str) != Some("basic_title") {
        return Ok(None);
    }
    content
        .get_mut("title")
        .map(Some)
        .with_context(|| format!("schema-{schema} Basic Title is missing its author state"))
}

#[cfg(test)]
pub(super) fn visit_document_titles(
    value: &mut Value,
    schema: u32,
    mut visit: impl FnMut(&mut Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    visit_clips(value, schema, |clip| {
        if let Some(title) = basic_title(clip, schema)? {
            visit(title)?;
        }
        Ok(())
    })
}

fn visit_clips(
    value: &mut Value,
    schema: u32,
    mut visit: impl FnMut(&mut Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let sequences = value
        .get_mut("sequences")
        .and_then(|collection| collection.get_mut("sequences"))
        .and_then(Value::as_array_mut)
        .with_context(|| format!("schema-{schema} document has no Sequence collection"))?;
    for sequence in sequences {
        for track_list in ["video_tracks", "audio_tracks"] {
            let tracks = sequence
                .get_mut(track_list)
                .and_then(Value::as_array_mut)
                .with_context(|| format!("schema-{schema} Sequence has no {track_list} array"))?;
            for track in tracks {
                let clips = track
                    .get_mut("clips")
                    .and_then(Value::as_array_mut)
                    .with_context(|| format!("schema-{schema} Track has no Clip array"))?;
                for clip in clips {
                    visit(clip)?;
                }
            }
        }
    }
    Ok(())
}
