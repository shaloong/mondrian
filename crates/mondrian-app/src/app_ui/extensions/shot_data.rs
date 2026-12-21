//! Host-owned interchange. Only the declared fields cross the boundary.
//! A file import may feed a module, a clipboard paste can only open a review.
use super::super::{
    manifest::Permission,
    plan::Output,
    query,
    save::{CopyRequest, Document, SaveRequest},
    Request as HostRequest,
};
use super::{AppState, Invocation, Setting, Visual};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub(in crate::app_ui::extensions) const SHOT_DATA_MAX: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShotData {
    api: u32,
    rows: Vec<Vec<Setting>>,
}

pub(in crate::app_ui::extensions) fn export_selection(
    call: &Invocation,
    state: &AppState,
    dialog: Option<uuid::Uuid>,
) -> Result<HostRequest> {
    let snapshot = call.check(state, dialog)?;
    let (owner, _) = call.key.split_once('#').context("invalid contribution")?;
    let item = snapshot.active_package(owner).context("inactive extension")?;
    let output = snapshot
        .plans
        .resolve(&call.key)?
        .and_then(|plan| plan.output.as_ref())
        .context("missing shot output")?;
    ensure!(
        item.has(Permission::Selection)
            && match output {
                Output::Clipboard(_) => item.has(Permission::Copy),
                Output::File(_) | Output::ShotList(_) => item.has(Permission::Save),
            },
        "shot output denied"
    );
    let target = call.target.as_ref().context("missing selection")?;
    let save = |doc| HostRequest::SaveJson(Box::new(SaveRequest::new(call.clone(), doc)));
    let fields = match output {
        Output::Clipboard(fields) | Output::File(fields) => fields,
        Output::ShotList(columns) => {
            let list = shot_list(state, columns)?;
            return Ok(save(Document::ShotList(list)));
        }
    };
    let sequence = state.active_sequence().context("missing sequence")?;
    let mut rows = Vec::with_capacity(target.clips.len());
    for &id in &target.clips {
        let clip = sequence.find_clip(id).context("missing selection clip")?;
        let visual = Visual::at(clip, target.time).context("invalid clip time")?;
        rows.push(
            fields
                .iter()
                .map(|&f| visual.sample(f))
                .collect::<Option<Vec<_>>>()
                .context("invalid setting")?,
        );
    }
    let text = encode(&ShotData { api: 1, rows })?;
    Ok(if matches!(output, Output::Clipboard(_)) {
        HostRequest::CopySettings(Box::new(CopyRequest::new(call.clone(), text)))
    } else {
        save(Document::Settings(text))
    })
}

// A read-only report has its own schema. The settings importer must never
// interpret time values, track state or inapplicable audio fields as edits.
fn shot_list(state: &AppState, columns: &[query::Readout]) -> Result<String> {
    #[derive(Serialize)]
    struct ShotList<'a> {
        api: u32,
        kind: &'static str,
        columns: &'a [query::Readout],
        rows: Vec<Vec<query::Cell>>,
    }

    let selection = query::rows(state, query::MAX_ROWS).context("invalid shot selection")?;
    let mut rows = Vec::with_capacity(selection.len());
    for row in &selection {
        rows.push(
            columns
                .iter()
                .map(|column| column.cell(row))
                .collect::<Option<_>>()
                .context("invalid shot value")?,
        );
    }
    encode(&ShotList { api: 1, kind: "shot_list", columns, rows })
}

fn encode(data: &impl Serialize) -> Result<String> {
    let text = serde_json::to_string(data)?;
    ensure!(
        text.len() as u64 <= SHOT_DATA_MAX,
        "shot data exceeds size budget"
    );
    Ok(text)
}

pub(in crate::app_ui::extensions) fn decode_shot_data(bytes: &[u8]) -> Result<Vec<Vec<Setting>>> {
    ensure!(
        bytes.len() as u64 <= SHOT_DATA_MAX,
        "shot data exceeds size budget"
    );
    // A decoder error can include unknown keys copied from another application.
    let document: ShotData =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid shot data"))?;
    ensure!(document.api == 1, "unsupported metadata API");
    Ok(document.rows)
}
