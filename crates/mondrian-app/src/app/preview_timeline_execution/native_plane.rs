//! Original data samples use the media placement, not an auxiliary child.
//! Only the visual worker may open an EXR. Its source transport admits each
//! decode against the shared Viewer grant before retaining any pixel buffers.

use super::*;
use crate::app::preview_access_mode::MediaPreviewKey;
use mondrian_core::ImageSampling;
use mondrian_effects::data_plane::PlaneKind;
use mondrian_renderer::native_plane::{NativePlaneCatalogs, NativePlaneSource};

#[cfg(test)]
mod tests;

type Node = PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>;
type Key = PreparedVisualAuxiliaryKey;

fn refused(detail: impl std::fmt::Display) -> PreviewUnavailability {
    PreviewUnavailability::blocked(PreviewOutputStage::InputAdaptation, detail.to_string())
}

struct Slot {
    key: Key,
    selection: Option<std::sync::Arc<mondrian_effects::data_plane::multi_id::MultiIdList>>,
}

fn slots(node: &Node) -> Result<Vec<Slot>, PreviewUnavailability> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |key: Key, graph: &mondrian_effects::CompiledEffectGraph| {
        if matches!(key.address, PreparedVisualAuxiliaryAddress::DataPlane(_)) && seen.insert(key) {
            keys.push(Slot {
                key,
                selection: graph.multi_id_selection(key.slot).cloned(),
            });
        }
    };
    for element in &node.evaluation().plan().elements {
        element.visit_effect_graphs(|placement, graph| {
            for spec in graph.auxiliary_inputs() {
                let key = Key::for_slot(graph, placement, spec.slot())
                    .ok_or_else(|| refused("native plane lost its frozen source binding"))?;
                add(key, graph);
            }
            Ok::<_, PreviewUnavailability>(())
        })?;
    }
    node.evaluation().visit_temporal_auxiliary_demands(
        |key, graph, _| {
            add(key, graph);
            Ok(())
        },
        |_| refused("temporal plane lost its frozen binding"),
    )?;
    Ok(keys)
}

pub(super) fn needs_worker(node: &Node) -> bool {
    !matches!(slots(node), Ok(keys) if keys.is_empty())
}

fn request(node: &Node, key: Key) -> Result<PreviewTimelineMediaRequest, PreviewUnavailability> {
    let media = key
        .placement
        .and_then(|placement| node.evaluation().plan().media_for_placement(placement))
        .ok_or_else(|| refused("native plane requires an original Media placement"))?;
    let mut request = PreviewTimelineMediaRequest::from_plan(
        media,
        node.execution_resolution(),
        node.color_context().media_input(media.auto_tone_map),
        true,
    );
    request.image_scale_requirement = mondrian_effects::EffectImageScaleRequirement::Unit;
    Ok(request)
}

pub(super) fn collect_demands(
    node: &Node,
    demands: &mut Vec<PreparedPreviewSourceDemand>,
) -> Result<(), PreviewUnavailability> {
    let mut seen = HashSet::new();
    for Slot { key, .. } in slots(node)? {
        let request = request(node, key)?;
        if seen.insert(request.clone()) {
            demands.push(PreparedPreviewSourceDemand::Media {
                request,
                role: PreviewMediaSourceRole::Auxiliary,
                root_composite_input: false,
            });
        }
    }
    Ok(())
}

struct Original<'a> {
    key: &'a MediaPreviewKey,
    source: NativePlaneSource,
    sampling: ImageSampling,
}

fn original<'a>(
    sources: &'a PreviewSourcePreparation,
    node: &Node,
    key: Key,
) -> Result<Original<'a>, PreviewUnavailability> {
    let request = request(node, key)?;
    let Some(PreviewTimelineMediaFrame::Ready(frame)) = sources.media.get(&request) else {
        return Err(refused("native plane requires its original Ready picture"));
    };
    let key = frame.source_key().ok_or_else(|| refused("native plane lost its source key"))?;
    let source = key.decode.source();
    let picture = key
        .original_picture
        .ok_or_else(|| refused("native plane requires original file evidence"))?;
    let resolution = key.source_resolution;
    let sampling = key.picture_geometry.image_sampling(resolution).map_err(refused)?;
    if frame.presentation_quality() != FramePresentationQuality::Ready
        || key.asset_id != request.asset_id
        || key.source_sample() != source.physical_sample(request.source_sample)
        || !source.is_still_image()
        || picture.extent != Some(mondrian_timeline::PictureSourceExtent::Still)
        || !picture.fingerprint.authorizes_reuse()
        || source.fingerprint() != picture.fingerprint
        || source.video_stream_index() != picture.video_stream_index
        || source.source_extent() != resolution
        || key.residency_resolution() != resolution
        || frame.cpu_image_domain()
            != Some((
                EffectFrameExtent::new(resolution.width, resolution.height),
                sampling,
            ))
    {
        return Err(refused(
            "native plane requires the original still, stream, revision and encoded grid",
        ));
    }
    Ok(Original {
        key,
        sampling,
        source: NativePlaneSource {
            path: source.path().to_owned(),
            revision: picture.fingerprint,
            video_stream: picture.video_stream_index,
            encoded: [resolution.width, resolution.height],
        },
    })
}

pub(super) fn domain(
    sources: &PreviewSourcePreparation,
    node: &Node,
    key: Key,
) -> Result<(EffectFrameExtent, ImageSampling), PreviewUnavailability> {
    let original = original(sources, node, key)?;
    let [w, h] = original.source.encoded;
    Ok((EffectFrameExtent::new(w, h), original.sampling))
}

pub(super) fn materialize<M, T>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, M, T>,
    inputs: &PreviewNodeInputs<'_>,
    resolved: &mut ResolvedNodeAuxiliaries,
) -> Result<(), PreviewTimelineAbort> {
    let node = inputs.node();
    let keys = slots(node)?;
    if keys.is_empty() {
        return Ok(());
    }
    let retained = inputs
        .retained_outputs()
        .filter_map(|output| match output {
            PreparedPreviewVisualOutput::Nested(frame) => Some(frame),
            PreparedPreviewVisualOutput::Root { .. } => None,
        })
        .chain(resolved.values())
        .try_fold(0u64, |bytes, frame| {
            bytes.checked_add(frame.reserved_cpu_bytes() as u64)
        })
        .ok_or_else(|| refused("native plane retained input size overflowed"))?;
    PlaneReader {
        sources: execution.sources,
        scratch: execution.scratch,
        control: execution.control,
        client: execution
            .processor_client
            .as_deref_mut()
            .ok_or_else(|| refused("native plane requires a visual worker residency transport"))?,
    }
    .read_into(node, keys, retained, resolved)
}

struct PlaneReader<'a, 'control, 'client> {
    sources: &'a PreviewSourcePreparation,
    scratch: &'a RefCell<TimelineCompositeScratch>,
    control: &'a mut mondrian_effects::EffectProcessorControl<'control>,
    client: &'a mut crate::app::preview_processor_sources::PreviewProcessorSourceClient<'client>,
}

impl PlaneReader<'_, '_, '_> {
    fn read_into(
        &mut self,
        node: &Node,
        keys: Vec<Slot>,
        mut retained: u64,
        resolved: &mut ResolvedNodeAuxiliaries,
    ) -> Result<(), PreviewTimelineAbort> {
        let Self { sources, scratch, control, client } = self;
        let mut ready = HashMap::new();
        let mut catalogs = NativePlaneCatalogs::default();
        let deadline = node.evaluation().execution_request().cancellation().deadline();
        for Slot { key, selection } in keys {
            let PreparedVisualAuxiliaryAddress::DataPlane(kind) = key.address else {
                return Err(refused("native plane slot changed its binding").into());
            };
            let original = original(sources, node, key)?;
            let cache_key = (
                original.key.asset_id,
                original.source.clone(),
                kind,
                original.sampling,
            );
            let frame = match ready.entry(cache_key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    control.checkpoint().map_err(|reason| {
                        PreviewUnavailability::stopped(
                            PreviewOutputStage::InputAdaptation,
                            format!("native plane decode stopped: {reason:?}"),
                        )
                    })?;
                    let mut reserve = |bytes: usize, total: usize| {
                        let active = retained
                            .checked_add(total as u64)
                            .ok_or_else(|| refused("native plane working set overflowed"))?;
                        scratch
                            .borrow()
                            .admit_cpu_active_working_set(
                                active,
                                TimelineCpuCompositePrecision::Float32,
                            )
                            .map_err(refused)?;
                        client
                            .reserve_auxiliary(bytes, None, deadline, control)
                            .map_err(refused)?
                            .ok_or_else(|| {
                                refused("native plane has no original Viewer reservation")
                            })
                    };
                    let plan = catalogs
                        .acquire(&original.source, &mut reserve, refused)?
                        .plan(kind, selection.as_deref())
                        .map_err(refused)?;
                    let required = plan.working_set_bytes();
                    let total = catalogs
                        .reserved_bytes()
                        .checked_add(required)
                        .ok_or_else(|| refused("native plane working set overflowed"))?;
                    let reservation = reserve(required, total)?;
                    let space = node.color_context().working_color_space();
                    let working = plan
                        .decode_frame(original.sampling, space, || control.checkpoint().is_err())
                        .map_err(refused)?;
                    let capacity = working
                        .rgba_f32()
                        .data
                        .capacity()
                        .checked_mul(size_of::<[f32; 4]>())
                        .ok_or_else(|| refused("native plane capacity overflowed"))?;
                    let lease = reservation.finish(capacity)?;
                    retained = retained
                        .checked_add(capacity as u64)
                        .ok_or_else(|| refused("native plane retained input size overflowed"))?;
                    entry.insert(retain(original, kind, working, lease))
                }
            };
            resolved.insert(key, frame.clone());
        }
        Ok(())
    }
}

fn retain(
    original: Original<'_>,
    kind: PlaneKind,
    working: CpuColorFrame,
    lease: mondrian_playback::ViewerFrameResourceLease,
) -> MediaPreviewFrame {
    let mut identity = PreviewSemanticIdentityBuilder::new(b"mondrian.preview.native-plane.v1");
    original.source.hash(&mut identity);
    original.sampling.hash(&mut identity);
    working.rgba_f32().color_space.hash(&mut identity);
    kind.hash(&mut identity);
    let identity = identity.finish_identity();
    MediaPreviewFrame::from_working(
        working,
        original.key.source_resolution,
        identity,
        FramePresentationQuality::Ready,
        PreviewDecodeExecutionSummary::default(),
    )
    .with_source_key(original.key.clone())
    .with_native_plane_lease(lease)
}
