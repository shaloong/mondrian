//! Host-owned interchange. Only the declared settings cross the boundary.
//! A file import may feed a module, a clipboard paste can only open a review.
use super::super::{manifest::Permission, plan::Output, save::SaveRequest, Request as HostRequest};
use super::{AppState, Invocation, Request, Setting, Visual};
use crate::app_ui::{extensions::Preview, localization::AppUiLocale};
use anyhow::{ensure, Context, Result};
use mondrian_platform::PlatformService;
use serde::{Deserialize, Serialize};

pub(in crate::app_ui::extensions) const SHOT_DATA_MAX: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShotData {
    api: u32,
    rows: Vec<Vec<Setting>>,
}

pub(in crate::app_ui::extensions) fn export_settings(
    call: &Invocation,
    state: &AppState,
    dialog: Option<uuid::Uuid>,
) -> Result<HostRequest> {
    let snapshot = call.check(state, dialog)?;
    let (owner, _) = call.key.split_once('#').context("invalid contribution")?;
    let item = snapshot.active_package(owner).context("inactive extension")?;
    let output = snapshot
        .plans
        .get(&call.key)
        .and_then(|plan| plan.output.as_ref())
        .context("missing shot output")?;
    ensure!(
        item.has(Permission::Selection)
            && match output {
                Output::Clipboard(_) => item.has(Permission::Copy),
                Output::File(_) => item.has(Permission::Save),
            },
        "shot output denied"
    );
    let fields = output.fields();
    let target = call.target.as_ref().context("missing selection")?;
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
    let text = serde_json::to_string(&ShotData { api: 1, rows })?;
    ensure!(
        text.len() as u64 <= SHOT_DATA_MAX,
        "shot data exceeds size budget"
    );
    Ok(match output {
        Output::Clipboard(_) => HostRequest::CopySettings(text),
        Output::File(_) => {
            HostRequest::SaveSettings(Box::new(SaveRequest::new(call.clone(), text)))
        }
    })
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

impl Request {
    pub(in crate::app_ui) fn paste(
        mut self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        locale: AppUiLocale,
        platform: &dyn PlatformService,
    ) -> Result<Preview> {
        self.revalidate(state, dialog)?;
        ensure!(
            !self.writes.is_empty()
                && self.writes.iter().all(|w| matches!(w, super::Write::Paste(_))),
            "unexpected clipboard request"
        );
        let text = platform
            .clipboard_paste()
            .map_err(|_| anyhow::anyhow!("clipboard read failed"))?
            .context("clipboard has no text")?;
        self.revalidate(state, dialog)?;
        self.supply_rows(decode_shot_data(text.as_bytes())?)?;
        let proposals = self.evaluate()?;
        Preview::prepare(self, proposals, Vec::new(), state, dialog, locale)
    }
}
