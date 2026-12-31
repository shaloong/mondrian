//! Admission and per-node materialization of original still-image data.
//! Only the exact source and channel selection may share a decode. Each
//! temporal occurrence still requires a separately proven media placement.

use super::*;
use mondrian_core::ImageSampling;
use mondrian_effects::{data_plane::PlaneKind, AuxiliaryRole, CompiledEffectGraph};
use mondrian_renderer::{
    native_plane::{NativePlaneCatalogs, NativePlanePlan, NativePlaneSource},
    PreparedVisualAuxiliaryAddress, PreparedVisualAuxiliaryKey, TimelineRenderPlan,
};
use mondrian_timeline::PictureSourceExtent;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Source {
    asset: AssetId,
    file: NativePlaneSource,
    kind: PlaneKind,
    sampling: ImageSampling,
}

impl Source {
    fn resolve(
        media: &TimelineMediaPlan,
        dependency: &crate::preset::ExportMediaDependency,
        kind: PlaneKind,
    ) -> Result<Self, String> {
        let asset = media.asset_id;
        let invalid = |what: &str| format!("asset={asset} native plane requires {what}");
        if !matches!(
            dependency.picture_source_extent,
            Some(PictureSourceExtent::Still)
        ) {
            return Err(invalid("the original single-frame picture"));
        }
        if !dependency.source_fingerprint.authorizes_reuse() {
            return Err(invalid("a complete frozen file revision"));
        }
        let resolution =
            dependency.source_resolution.ok_or_else(|| invalid("an encoded extent"))?;
        let picture = dependency.picture.ok_or_else(|| invalid("frozen picture metadata"))?;
        let video_stream = dependency
            .video_stream_index
            .ok_or_else(|| invalid("a selected video stream"))?;
        if let Some(stream) = &dependency.source_video_stream
            && (stream.index != video_stream
                || stream.width != resolution.width
                || stream.height != resolution.height
                || stream.picture != picture)
        {
            return Err(invalid("consistent stream, grid and picture evidence"));
        }
        let sampling = ResolvedPictureGeometry::resolve(
            resolution,
            picture,
            media.pixel_aspect_ratio_override,
            media.field_order_override,
        )
        .map_err(|error| invalid(&error.to_string()))?
        .image_sampling(resolution)
        .map_err(|error| invalid(&error.to_string()))?;
        Ok(Self {
            asset,
            file: NativePlaneSource {
                path: dependency.path.clone(),
                revision: dependency.source_fingerprint,
                encoded: [resolution.width, resolution.height],
                video_stream,
            },
            kind,
            sampling,
        })
    }

    fn update_identity(&self, digest: &mut Sha256) -> Result<(), String> {
        let path = self.file.path.as_os_str().as_encoded_bytes();
        digest.update(self.asset.0.as_bytes());
        digest.update((path.len() as u64).to_le_bytes());
        digest.update(path);
        digest.update(self.file.video_stream.to_le_bytes());
        for byte in self.kind.identity_bytes() {
            digest.update([byte]);
        }
        digest.update(
            serde_json::to_vec(&(self.file.revision, self.file.encoded, self.sampling))
                .map_err(|error| error.to_string())?,
        );
        Ok(())
    }
}

pub(super) fn uses_native(graph: &CompiledEffectGraph) -> bool {
    graph
        .auxiliary_inputs()
        .iter()
        .any(|input| graph.data_plane_binding(input.slot()).is_some())
}

/// Each directory is owned by its first consumer for accounting purposes,
/// but remains resident until all consumers in the closure have retired.
pub(super) fn catalog_bytes(closure: &PreparedExportVisualClosure) -> Result<u64, String> {
    closure.nodes().iter().try_fold(0u64, |total, node| {
        total
            .checked_add(node.evaluation().payload().planes.new_catalog_bytes)
            .ok_or_else(|| "native plane catalog budget overflow".to_owned())
    })
}

pub(super) fn active_bytes(closure: &PreparedExportVisualClosure) -> Result<u64, String> {
    let catalogs = catalog_bytes(closure)?;
    let peak = closure
        .nodes()
        .iter()
        .map(|node| node.evaluation().payload().planes.peak_bytes)
        .max()
        .unwrap_or(0);
    closure
        .conservative_cpu_materialization_active_bytes()
        .map_err(|error| error.to_string())?
        .checked_add(catalogs)
        .and_then(|total| total.checked_add(peak))
        .ok_or_else(|| "native plane working set overflow".into())
}

#[derive(Debug, Clone, Default)]
pub(super) struct Plan {
    planes: Vec<(NativePlanePlan, ImageSampling)>,
    bindings: HashMap<PreparedVisualAuxiliaryKey, usize>,
    /// Each decoder releases its private buffers before the next begins.
    pub(super) peak_bytes: u64,
    pub(super) retained_bytes: u64,
    new_catalog_bytes: u64,
    temporal_source: [u8; 32],
}

impl Plan {
    pub(super) fn prepare(
        plan: &TimelineRenderPlan,
        batches: &[TimelineTemporalDemandBatch],
        dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
        catalogs: &mut NativePlaneCatalogs<()>,
        scratch: &TimelineCompositeScratch,
    ) -> Result<Self, String> {
        let prior = catalogs.reserved_bytes();
        let mut result = Self::default();
        let mut index = HashMap::new();
        let mut digest = None;
        let mut bind = |key: PreparedVisualAuxiliaryKey, graph: &CompiledEffectGraph, grid| {
            let PreparedVisualAuxiliaryAddress::DataPlane(kind) = key.address else {
                return Ok(());
            };
            let owner = key
                .placement
                .and_then(|placement| plan.media_for_placement(placement))
                .ok_or_else(|| {
                    format!("native plane slot {} has no original media Clip", key.slot)
                })?;
            let dependency = dependencies
                .get(&owner.asset_id)
                .ok_or_else(|| format!("native plane slot {} lost its frozen Asset", key.slot))?;
            if !graph
                .auxiliary_inputs()
                .iter()
                .any(|input| input.slot() == key.slot && input.role() == AuxiliaryRole::Map)
                || graph.image_scale_requirement()
                    != mondrian_effects::EffectImageScaleRequirement::Unit
            {
                return Err(format!(
                    "native plane slot {} requires a unit-scale map",
                    key.slot
                ));
            }
            let source = Source::resolve(owner, dependency, kind)?;
            let [width, height] = source.file.encoded;
            if let Some(actual) = grid
                && actual != (EffectFrameExtent::new(width, height), source.sampling)
            {
                return Err(format!(
                    "native plane slot {} differs from its temporal source grid",
                    key.slot
                ));
            }
            let decoder = match index.entry(source) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let source = entry.key();
                    let directory = catalogs.acquire(
                        &source.file,
                        |_, total| {
                            scratch
                                .admit_cpu_active_working_set(
                                    total as u64,
                                    TimelineCpuCompositePrecision::Float32,
                                )
                                .map_err(|error| format!("export native plane catalog: {error}"))
                        },
                        |error| format!("asset={} native plane catalog: {error}", source.asset),
                    )?;
                    let decoder = directory
                        .plan(
                            source.kind,
                            graph.multi_id_selection(key.slot).map(AsRef::as_ref),
                        )
                        .map_err(|error| {
                            format!(
                                "asset={} native {:?} plane: {error}",
                                source.asset, source.kind
                            )
                        })?;
                    let working =
                        u64::try_from(decoder.working_set_bytes()).map_err(|e| e.to_string())?;
                    result.peak_bytes = result.peak_bytes.max(
                        result
                            .retained_bytes
                            .checked_add(working)
                            .ok_or("native plane decode budget overflow")?,
                    );
                    let output = u64::from(width)
                        .checked_mul(u64::from(height))
                        .and_then(|px| px.checked_mul(16))
                        .ok_or("native plane size overflow")?;
                    result.retained_bytes = result
                        .retained_bytes
                        .checked_add(output)
                        .ok_or("native plane frame budget overflow")?;
                    source.update_identity(digest.get_or_insert_with(|| {
                        let mut digest = Sha256::new();
                        digest.update(b"mondrian.export-native-plane.v1");
                        digest
                    }))?;
                    let position = result.planes.len();
                    result.planes.push((decoder, source.sampling));
                    entry.insert(position);
                    position
                }
            };
            if let Some(previous) = result.bindings.insert(key, decoder)
                && previous != decoder
            {
                return Err(format!(
                    "native plane slot {} has conflicting source identities",
                    key.slot
                ));
            }
            Ok::<_, String>(())
        };
        for element in &plan.elements {
            element.visit_effect_graphs(|placement, graph| {
                for input in graph.auxiliary_inputs() {
                    if let Some(key) =
                        PreparedVisualAuxiliaryKey::for_slot(graph, placement, input.slot())
                    {
                        bind(key, graph, None)?;
                    }
                }
                Ok::<_, String>(())
            })?;
        }
        for batch in batches {
            let request = batch.execution_request();
            let grid = (request.frame_extent(), request.sampling());
            batch.visit_auxiliary_demands(
                |key, graph, _| bind(key, graph, Some(grid)),
                |demand| {
                    format!(
                        "unbound temporal slot {} at {:?}",
                        demand.slot(),
                        demand.context_time()
                    )
                },
            )?;
        }
        result.new_catalog_bytes = (catalogs.reserved_bytes() - prior) as u64;
        if let Some(digest) = digest {
            result.temporal_source = digest.finalize().into();
        }
        Ok(result)
    }

    pub(super) fn temporal_identity(&self) -> EffectTemporalSourceIdentity {
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(self.temporal_source)
    }

    pub(super) fn materialize(
        &self,
        frames: &mut auxiliary::FrozenFrames,
        space: WorkingColorSpace,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        let mut decoded = Vec::with_capacity(self.planes.len());
        for (plan, sampling) in &self.planes {
            if cancellation.is_canceled() {
                return Err("native plane decode canceled".into());
            }
            let frame = plan
                .decode_frame(*sampling, space, || cancellation.is_canceled())
                .map_err(|error| format!("export native {:?} plane: {error}", plan.kind()))?;
            decoded.push(Arc::new(frame));
        }
        for (&key, &index) in &self.bindings {
            if frames.insert(key, Arc::clone(&decoded[index])).is_some() {
                return Err(format!("duplicate frozen export slot {key:?}"));
            }
        }
        Ok(())
    }
}
