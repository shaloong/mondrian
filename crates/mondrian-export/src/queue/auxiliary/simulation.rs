//! Replay on the same source, graph, color and cancellation authorities as
//! ordinary auxiliary inputs. No per-tick table or temporal decode cache.
use super::*;
use mondrian_effects::simulation_history::SimulationRevision;
use mondrian_renderer::{asset_simulation_revision, AssetSimulationHost};

pub(in crate::queue) fn bind_simulations(
    closure: &PreparedExportVisualClosure,
    context: &mut ExportFrameRenderContext<'_>,
) -> Result<Option<(PreparedExportVisualClosure, u64)>, String> {
    let grant = context.visual_session.composite_scratch.cpu_working_set_diagnostics().grant;
    closure.bind_asset_simulations(
        grant.max_active_bytes,
        &mut Pictures { context, last: None },
    )
}

struct Pictures<'a, 'resources> {
    context: &'a mut ExportFrameRenderContext<'resources>,
    last: Option<Picture>,
}

struct Picture {
    reference: VisualSourceReference,
    key: Option<ExportDecodeCacheKey>,
    frame: CpuColorFrame,
}

impl AssetSimulationHost<PreparedExportNode> for Pictures<'_, '_> {
    type Error = String;
    fn invalid(message: String) -> String {
        message
    }

    fn check(&mut self) -> Result<(), String> {
        if self.context.cancellation.is_canceled() {
            return Err("export simulation canceled".into());
        }
        Ok(())
    }

    fn revision(
        &mut self,
        owner: &PreparedVisualFrameNode<PreparedExportNode>,
        reference: VisualSourceReference,
        _admission_time: TimelineTime,
    ) -> Result<Option<SimulationRevision>, String> {
        let VisualSourceReference::Asset { asset_id, .. } = reference else {
            return Err("historical Asset has no file binding".into());
        };
        let media = self.context.media;
        let asset = media
            .get(&asset_id)
            .ok_or_else(|| format!("missing simulation Asset {asset_id}"))?;
        validate_snapshot_media_revision(asset_id, asset)?;
        let extent = asset
            .picture_source_extent
            .ok_or_else(|| format!("missing picture extent for simulation Asset {asset_id}"))?;
        let first = match extent {
            PictureSourceExtent::Still => TimelineTime::ZERO,
            PictureSourceExtent::TimelineRange(range) => range.start,
        };
        // The first physical sample supplies a canonical key, independent of
        // display time and transparent boundaries. The authored retime lives
        // in the graph's SimulationSource.
        let (Source::Asset(request), _) =
            plan_asset(owner, media, asset_id, VisualSourceRetime::default(), first)?
        else {
            return Err("simulation Asset has no physical source proof".into());
        };
        Ok(Some(asset_simulation_revision((
            "export", &request.0, extent,
        ))))
    }

    fn load(
        &mut self,
        owner: &PreparedVisualFrameNode<PreparedExportNode>,
        reference: VisualSourceReference,
        _admission_time: TimelineTime,
        sequence_time: TimelineTime,
        available_bytes: usize,
    ) -> Result<&CpuColorFrame, String> {
        let VisualSourceReference::Asset { asset_id, retime } = reference else {
            return Err("simulation lost its Asset binding".into());
        };
        let (source, domain) =
            plan_asset(owner, self.context.media, asset_id, retime, sequence_time)?;
        let key = match &source {
            Source::Asset(request) => Some(request.0.clone()),
            Source::Visual(None) => None,
            _ => return Err("simulation Asset selected a non-Asset picture".into()),
        };
        if !self
            .last
            .as_ref()
            .is_some_and(|prior| prior.reference == reference && prior.key == key)
        {
            self.last = None;
            let frame =
                scheduling_picture(owner, source, domain, available_bytes as u64, self.context)?;
            self.last = Some(Picture { reference, key, frame });
        }
        Ok(&self.last.as_ref().expect("validated simulation Asset").frame)
    }

    fn release(&mut self) {
        self.last = None;
    }
}
