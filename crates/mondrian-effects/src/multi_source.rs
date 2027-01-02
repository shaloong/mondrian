//! Effects with an ordered list of optional, independently sampled images.
//!
//! The primary value always determines the output grid. A missing port has
//! kernel-defined semantics. A present port must resolve to an external leaf,
//! even when other ports reference the same leaf.

use crate::{
    AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectGpuSpatialPass,
    EffectGraphError, EffectGraphNodeId, EffectRenderOp,
};
use std::sync::Arc;

/// Only operations with a multi-source kernel can inhabit this graph node.
/// The underlying render operation owns its existing semantic identity and cost.
#[derive(Debug, Clone, PartialEq)]
pub enum MultiSourceEffect {
    /// Motion guide in the primary lane, with a separate warped picture or coverage.
    GuidedMotion(Arc<crate::motion_window::InterpolationGrade>),
    /// One optional image per cell, in row-major order.
    VideoCollage(crate::VideoCollageGrade),
    /// Bottom image, water height field and sky image.
    Caustics(Arc<crate::CausticsGrade>),
    /// Back image and two independent gradient fields.
    CardField(Arc<crate::CardFieldGrade>),
    /// Fracture labels, release gradient and three independent face materials.
    Shatter(Arc<crate::ShatterGrade>),
    /// Bubble texture, reflected environment and current flow field.
    Foam(Arc<crate::FoamGrade>),
    /// Required authored map followed by its complete stage result.
    TimeDisplacement(crate::time_displacement::TimeDisplacementGrade),
    /// A simulated field with one optional animated ground.
    WaveWorld(Arc<crate::wave_world::WaveWorldGrade>),
    /// Measured local warp with at most one same-shot input history raster.
    Stabilization(Arc<crate::stabilization::StabilizationReprojection>),
    /// Live particles using a retimed picture for ink or a traced wave contour.
    TexturedParticles(crate::particle_system::TexturedParticles),
    /// Native depth followed by an optional color gradient.
    Fog3D(crate::fog3d::Fog3DGrade),
}

/// Port provenance determines whether a missing binding is meaningful
/// and whether sampling is allowed to blend neighboring source values.
#[derive(Clone, Copy)]
pub(crate) enum MultiSourcePort {
    Visual(crate::AuxiliaryRole),
    Native(crate::data_plane::PlaneKind),
    RequiredVisual(crate::AuxiliaryRole, crate::AuxiliarySampling),
    TimeResult,
}

impl MultiSourcePort {
    pub(crate) fn role(self) -> crate::AuxiliaryRole {
        match self {
            Self::Visual(role) | Self::RequiredVisual(role, _) => role,
            Self::Native(_) => crate::AuxiliaryRole::Map,
            Self::TimeResult => crate::AuxiliaryRole::Layer,
        }
    }
    pub(crate) fn sampling(self) -> crate::AuxiliarySampling {
        match self {
            Self::Visual(_) => crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            Self::RequiredVisual(_, sampling) => sampling,
            Self::Native(_) | Self::TimeResult => {
                crate::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
            }
        }
    }
}

impl MultiSourceEffect {
    pub(crate) fn render_op(&self) -> EffectRenderOp {
        match self {
            Self::GuidedMotion(g) => EffectRenderOp::MotionInterpolate { grade: g.clone() },
            Self::VideoCollage(grade) => EffectRenderOp::VideoCollage { grade: *grade },
            Self::Caustics(grade) => EffectRenderOp::Caustics { grade: Arc::clone(grade) },
            Self::TimeDisplacement(grade) => EffectRenderOp::TimeDisplacement { grade: *grade },
            Self::TexturedParticles(p) => EffectRenderOp::ParticleSystem {
                particles: Arc::clone(&p.particles),
                paths: p.paths.clone(),
                blend: p.blend,
            },
            Self::WaveWorld(grade) => EffectRenderOp::WaveWorld { grade: Arc::clone(grade) },
            Self::Stabilization(grade) => {
                EffectRenderOp::StabilizationWarp { warp: grade.as_warp() }
            }
            Self::Fog3D(grade) => EffectRenderOp::Fog3D { grade: *grade },
            Self::CardField(grade) => EffectRenderOp::CardField { grade: Arc::clone(grade) },
            Self::Shatter(grade) => EffectRenderOp::Shatter { grade: Arc::clone(grade) },
            Self::Foam(grade) => EffectRenderOp::Foam { grade: Arc::clone(grade) },
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::GuidedMotion(_) => "guided_motion",
            Self::VideoCollage(_) => "video_collage",
            Self::Caustics(_) => "caustics",
            Self::CardField(_) => "card_field",
            Self::Shatter(_) => "shatter",
            Self::Foam(_) => "foam",
            Self::TimeDisplacement(_) => "time_displacement",
            Self::TexturedParticles(_) => "particle_system",
            Self::WaveWorld(_) => "wave_world",
            Self::Stabilization(_) => "stabilization_reprojection",
            Self::Fog3D(_) => "fog_3d",
        }
    }

    pub(crate) fn primary_raster_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video_collage_requires_primary_raster",
            Self::Caustics(_)
            | Self::CardField(_)
            | Self::Shatter(_)
            | Self::Foam(_)
            | Self::TexturedParticles(_)
            | Self::WaveWorld(_)
            | Self::Stabilization(_)
            | Self::TimeDisplacement(_)
            | Self::GuidedMotion(_)
            | Self::Fog3D(_) => "multi_source_requires_primary_raster",
        }
    }

    pub(crate) fn full_grid_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video collage requires the full input grid",
            Self::Caustics(_)
            | Self::CardField(_)
            | Self::Shatter(_)
            | Self::Foam(_)
            | Self::TexturedParticles(_)
            | Self::WaveWorld(_)
            | Self::Stabilization(_)
            | Self::TimeDisplacement(_)
            | Self::GuidedMotion(_)
            | Self::Fog3D(_) => "multi-source kernels require the full input grid",
        }
    }

    /// The iterator length is the arity, including ports currently left unbound.
    /// Keep indices inside the descriptor so a graph cannot query a missing role.
    pub(crate) fn ports(&self) -> impl ExactSizeIterator<Item = MultiSourcePort> + '_ {
        use crate::{card_field::CardFieldSource, caustics::CausticsSource, AuxiliaryRole};
        use MultiSourcePort::{Native, Visual};
        let count = match self {
            Self::WaveWorld(_) | Self::TexturedParticles(_) | Self::Stabilization(_) => 1,
            Self::GuidedMotion(_) | Self::TimeDisplacement(_) | Self::Fog3D(_) => 2,
            Self::VideoCollage(grade) => grade.tile_count(),
            Self::Caustics(_) => CausticsSource::ALL.len(),
            Self::Foam(_) => 3,
            Self::CardField(_) => CardFieldSource::ALL.len(),
            Self::Shatter(_) => crate::ShatterSource::ALL.len(),
        };
        (0..count).map(move |index| match self {
            Self::GuidedMotion(g) => {
                let (active, role) = if index == 0 {
                    (g.layers.warp, AuxiliaryRole::RegisteredLayer)
                } else {
                    (g.layers.mask.is_some(), AuxiliaryRole::Matte)
                };
                if active {
                    MultiSourcePort::RequiredVisual(
                        role,
                        crate::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP,
                    )
                } else {
                    Visual(role)
                }
            }
            Self::TimeDisplacement(grade) => [
                MultiSourcePort::RequiredVisual(AuxiliaryRole::Map, grade.sampling()),
                MultiSourcePort::TimeResult,
            ][index],
            Self::TexturedParticles(p) => MultiSourcePort::RequiredVisual(
                if p.paths.is_some() {
                    AuxiliaryRole::Map
                } else {
                    AuxiliaryRole::Layer
                },
                crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            ),
            Self::WaveWorld(_) => Visual(AuxiliaryRole::Map),
            Self::Stabilization(grade) if grade.history_offset().is_some() => {
                MultiSourcePort::RequiredVisual(
                    AuxiliaryRole::Layer,
                    crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
                )
            }
            Self::Stabilization(_) => Visual(AuxiliaryRole::Layer),
            Self::Fog3D(_) => [
                Native(crate::data_plane::PlaneKind::FogDepth),
                Visual(AuxiliaryRole::Layer),
            ][index],
            Self::VideoCollage(_) => Visual(AuxiliaryRole::Layer),
            Self::Shatter(grade) => match crate::ShatterSource::ALL[index] {
                crate::ShatterSource::Custom if grade.custom() => MultiSourcePort::RequiredVisual(
                    AuxiliaryRole::Map,
                    crate::AuxiliarySampling {
                        filter: crate::AuxiliaryFilter::Nearest,
                        ..crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP
                    },
                ),
                crate::ShatterSource::Custom | crate::ShatterSource::Gradient => {
                    Visual(AuxiliaryRole::Map)
                }
                _ if grade.settings().surfaces[index - 2].uses_layer() => {
                    MultiSourcePort::RequiredVisual(
                        AuxiliaryRole::Layer,
                        crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
                    )
                }
                _ => Visual(AuxiliaryRole::Layer),
            },
            Self::Foam(_) => Visual(if index == 2 {
                AuxiliaryRole::Map
            } else {
                AuxiliaryRole::Layer
            }),
            Self::CardField(_) => match CardFieldSource::ALL[index] {
                CardFieldSource::Back => Visual(AuxiliaryRole::Layer),
                CardFieldSource::Gradient1 | CardFieldSource::Gradient2 => {
                    Visual(AuxiliaryRole::Map)
                }
            },
            Self::Caustics(_) => match CausticsSource::ALL[index] {
                CausticsSource::WaterSurface => Visual(AuxiliaryRole::Map),
                CausticsSource::Bottom | CausticsSource::Sky => Visual(AuxiliaryRole::Layer),
            },
        })
    }

    /// Additional CPU workspace while the primary and output rasters are live.
    /// The frame owners separately charge the actual bound source grids.
    pub(crate) fn scratch_bytes<
        E: From<crate::CausticsError>
            + From<crate::CardFieldError>
            + From<crate::ShatterError>
            + From<crate::FoamError>,
    >(
        &self,
        extent: crate::EffectFrameExtent,
        sources: &[Option<EffectGraphNodeId>],
    ) -> Result<usize, E> {
        match self {
            Self::VideoCollage(_)
            | Self::TimeDisplacement(_)
            | Self::WaveWorld(_)
            | Self::Stabilization(_)
            | Self::GuidedMotion(_)
            | Self::Fog3D(_) => Ok(0),
            Self::Caustics(grade) => {
                // Validate the raster ceiling even for the flat-water path.
                let bytes = grade.scratch_bytes(extent).ok_or(crate::CausticsError::Budget)?;
                let water =
                    sources[crate::caustics::CausticsSource::WaterSurface as usize].is_some();
                Ok(if grade.has_surface(water) { bytes } else { 0 })
            }
            Self::TexturedParticles(p) => Ok(p.scratch_bytes(extent)),
            Self::Foam(grade) => Ok(grade.scratch_bytes(extent)?),
            Self::CardField(grade) => {
                grade.scratch_bytes(extent).ok_or_else(|| crate::CardFieldError::Budget.into())
            }
            Self::Shatter(grade) => {
                grade.scratch_bytes(extent).ok_or_else(|| crate::ShatterError::Budget.into())
            }
        }
    }

    pub(crate) fn invalid_sources(&self, node: EffectGraphNodeId) -> EffectGraphError {
        match self {
            Self::VideoCollage(_) => EffectGraphError::InvalidVideoCollageSources { node },
            Self::Caustics(_)
            | Self::CardField(_)
            | Self::Shatter(_)
            | Self::Foam(_)
            | Self::TexturedParticles(_)
            | Self::WaveWorld(_)
            | Self::Stabilization(_)
            | Self::TimeDisplacement(_)
            | Self::GuidedMotion(_)
            | Self::Fog3D(_) => EffectGraphError::InvalidMultiSourceInputs { node },
        }
    }

    pub(crate) fn apply_controlled<E>(
        &self,
        primary: EffectFloatFrameView<'_>,
        bounds: crate::EffectRasterBounds,
        sources: &[Option<AuxiliaryFloatFrame<'_>>],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E>
    where
        E: From<crate::VideoCollageError>
            + From<crate::CausticsError>
            + From<crate::CardFieldError>
            + From<crate::ShatterError>
            + From<crate::FoamError>
            + From<crate::time_displacement::DisplacementError>
            + From<crate::particle_system::ParticleError>
            + From<crate::wave_world::WaveWorldError>
            + From<crate::fog3d::Fog3DError>
            + From<EffectFloatFrameError>,
    {
        match self {
            Self::GuidedMotion(_) => Err(EffectFloatFrameError::TemporalWindowRequired.into()),
            Self::TexturedParticles(p) => p.apply(primary, sources, checkpoint),
            Self::TimeDisplacement(grade) => {
                crate::time_displacement::publish(primary, sources, *grade, checkpoint)
            }
            Self::WaveWorld(grade) => {
                crate::wave_world::apply_controlled(primary, sources, grade, checkpoint)
            }
            Self::Stabilization(grade) => grade.apply(primary, sources[0], checkpoint),
            Self::Fog3D(grade) => {
                crate::fog3d::apply_controlled(primary, sources, *grade, checkpoint)
            }
            Self::VideoCollage(grade) => crate::video_collage::apply_video_collage_controlled(
                primary, sources, *grade, checkpoint,
            ),
            Self::Caustics(grade) => {
                let rebased;
                let grade = if grade.requires_projection() && bounds.origin_half_pixels() != [0, 0]
                {
                    rebased = grade.with_stage(bounds);
                    &rebased
                } else {
                    grade.as_ref()
                };
                crate::caustics::apply_caustics_controlled(primary, sources, grade, checkpoint)
            }
            Self::Foam(grade) => crate::foam::apply_controlled(primary, sources, grade, checkpoint),
            Self::CardField(grade) => {
                crate::card_field::apply_card_field_controlled(primary, sources, grade, checkpoint)
            }
            Self::Shatter(grade) => {
                crate::shatter::apply_controlled(primary, sources, grade, checkpoint)
            }
        }
    }

    /// Static and temporal plans use the same pass, differing only in how a
    /// graph leaf resolves to its host slot and when image sampling is bound.
    pub(crate) fn gpu_pass<E>(
        &self,
        sources: &[Option<EffectGraphNodeId>],
        resolve: impl FnMut(EffectGraphNodeId) -> Result<u32, E>,
        temporal_only: impl FnOnce() -> E,
    ) -> Result<EffectGpuSpatialPass, E> {
        let slots: Arc<[Option<u32>]> = Arc::from(resolve_sources(sources, resolve)?);
        Ok(match self {
            Self::GuidedMotion(_) => return Err(temporal_only()),
            Self::TimeDisplacement(_) => {
                EffectGpuSpatialPass::TimeDisplacement { slots, sampling: None }
            }
            Self::TexturedParticles(p) => EffectGpuSpatialPass::ParticleSystem {
                particles: Arc::clone(&p.particles),
                paths: p.paths.clone(),
                blend: p.blend,
                sampling: None,
                texture: slots[0],
            },
            Self::WaveWorld(grade) => {
                EffectGpuSpatialPass::WaveWorld { grade: Arc::clone(grade), slots }
            }
            Self::Stabilization(grade) => {
                EffectGpuSpatialPass::StabilizationReprojection { grade: Arc::clone(grade), slots }
            }
            Self::Fog3D(grade) => EffectGpuSpatialPass::Fog3D { grade: *grade, slots },
            Self::VideoCollage(grade) => {
                EffectGpuSpatialPass::VideoCollage { grade: *grade, slots, sampling: None }
            }
            Self::Caustics(grade) => {
                EffectGpuSpatialPass::Caustics { grade: Arc::clone(grade), slots, sampling: None }
            }
            Self::CardField(grade) => {
                EffectGpuSpatialPass::CardField { grade: Arc::clone(grade), slots, sampling: None }
            }
            Self::Shatter(grade) => {
                EffectGpuSpatialPass::Shatter { grade: Arc::clone(grade), slots, sampling: None }
            }
            Self::Foam(grade) => {
                EffectGpuSpatialPass::Foam { grade: Arc::clone(grade), slots, sampling: None }
            }
        })
    }
}

/// Resolve a port list in order, preserving holes and repeated references.
/// Callers deduplicate storage or leases, never the kernel's logical ports.
pub(crate) fn resolve_sources<T, E>(
    sources: &[Option<EffectGraphNodeId>],
    mut resolve: impl FnMut(EffectGraphNodeId) -> Result<T, E>,
) -> Result<Vec<Option<T>>, E> {
    sources.iter().map(|id| id.map(&mut resolve).transpose()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AuxiliaryRole, EffectColorDomain, EffectColorDomainContract, EffectFrameExtent,
        EffectGraphBuilderState, EffectTemporalInputExtent, EffectTemporalSpan, EffectValueFormat,
        EffectWorkingPrecision,
    };
    use mondrian_core::{
        AssetId, ColorFrameAlpha, ColorFrameAlphaFormats, PropertyValue, TimelineTime,
        VisualSourceBoundary, VisualSourceReference, VisualSourceRetime, WorkingColorSpace,
    };

    fn caustics() -> MultiSourceEffect {
        MultiSourceEffect::Caustics(Arc::new(
            crate::CausticsGrade::new(crate::caustics::CausticsParameters::default()).unwrap(),
        ))
    }

    #[test]
    fn multi_source_caustics_rejects_associated_ports_and_widened_alpha_sets() {
        for (alpha, formats) in [
            (
                ColorFrameAlpha::PremultipliedCoverage,
                ColorFrameAlphaFormats::only(ColorFrameAlpha::PremultipliedCoverage),
            ),
            (
                ColorFrameAlpha::PremultipliedFloat,
                ColorFrameAlphaFormats::only(ColorFrameAlpha::PremultipliedFloat),
            ),
            (
                ColorFrameAlpha::StraightCoverage,
                ColorFrameAlphaFormats::ALL,
            ),
        ] {
            let mut builder = EffectGraphBuilderState::new();
            let map = builder.append_external_input_with(
                2,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    alpha,
                ),
                formats,
                EffectColorDomainContract::SCENE_LINEAR,
                TimelineTime::ZERO,
            );
            let node = builder.append_multi_source(caustics(), [None, Some(map), None]);
            let graph = builder.finish();
            assert_eq!(
                crate::validate_auxiliary_graph(&graph),
                Err(EffectGraphError::InvalidMultiSourceInputs { node })
            );
            assert!(crate::compile_reference_render_graph(graph).is_none());
        }
    }

    #[test]
    fn multi_source_caustics_merges_independent_retimes_and_keeps_source_roles() {
        assert_port_contract(
            crate::EffectType::Caustics,
            crate::caustics::CausticsSource::ALL.map(|port| port.key()),
            [
                AuxiliaryRole::Layer,
                AuxiliaryRole::Map,
                AuxiliaryRole::Layer,
            ],
        );
    }

    #[test]
    fn multi_source_card_field_merges_independent_retimes_and_keeps_source_roles() {
        assert_port_contract(
            crate::EffectType::CardField,
            crate::card_field::CardFieldSource::ALL.map(|port| port.key()),
            [AuxiliaryRole::Layer, AuxiliaryRole::Map, AuxiliaryRole::Map],
        );
    }

    fn assert_port_contract(kind: crate::EffectType, keys: [&str; 3], roles: [AuxiliaryRole; 3]) {
        let mut effect = crate::instantiate_effect_node(kind.clone()).unwrap();
        let offsets = [-1, -3, 2];
        for (key, ticks) in keys.into_iter().zip(offsets) {
            let source = VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(ticks, 24).unwrap(),
                    mode: VisualSourceBoundary::Transparent,
                },
            };
            effect
                .set_static_value_by_parameter(
                    &kind.parameter_id(key).unwrap(),
                    PropertyValue::VisualSource(source),
                )
                .unwrap();
        }
        let program =
            crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .unwrap();
        let extent = EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(TimelineTime::new(3, 24).unwrap()),
            future: EffectTemporalSpan::Finite(TimelineTime::new(2, 24).unwrap()),
        };
        assert_eq!(
            program.execution_envelope().aggregate().temporal_input,
            extent
        );
        let graph = program.evaluate(TimelineTime::ONE).unwrap();
        assert_eq!(
            graph.execution_envelope().aggregate().temporal_input,
            extent
        );
        assert!(!graph.requires_primary_temporal_execution());
        let ports = graph.auxiliary_inputs();
        assert_eq!(
            ports.iter().map(|port| port.role()).collect::<Vec<_>>(),
            roles
        );
        for (port, ticks) in ports.iter().zip(offsets) {
            assert_eq!(port.time_offset(), TimelineTime::new(ticks, 24).unwrap());
        }
    }

    fn card_field() -> MultiSourceEffect {
        let params = crate::card_field::CardFieldParameters {
            rows: 3,
            columns: 5,
            square_cards: false,
            ..Default::default()
        };
        MultiSourceEffect::CardField(Arc::new(crate::CardFieldGrade::new(params).unwrap()))
    }

    #[test]
    fn multi_source_card_field_shares_one_map_but_rejects_a_conflicting_layer_role() {
        let mut builder = EffectGraphBuilderState::new();
        let map = builder.append_external_input(
            17,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            EffectColorDomainContract::SCENE_LINEAR,
        );
        let ports = [None, Some(map), Some(map)];
        builder.append_multi_source(card_field(), ports);
        let mut raw = builder.finish();
        let graph = crate::compile_reference_render_graph(raw.clone()).unwrap();
        assert_eq!(graph.auxiliary_inputs().len(), 1);
        assert_eq!(graph.auxiliary_inputs()[0].role(), AuxiliaryRole::Map);
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one card projection");
        };
        assert_eq!(
            pass.multi_source_slots().unwrap(),
            [None, Some(17), Some(17)]
        );
        let estimate = crate::estimate_compiled_float_raster_working_bytes(
            &graph,
            EffectFrameExtent::new(32, 16),
            &[(17, EffectFrameExtent::new(83, 73))],
        )
        .unwrap();
        // The 8-pixel index traverses 4×2, 2×1 and 1×1 cells. The map is borrowed.
        assert_eq!(estimate, 32 * 16 * 2 * 16 + 3 * 5 * 96 + (8 + 2 + 1) * 4);
        let crate::EffectGraphNodeKind::MultiSource { sources, .. } =
            &mut raw.nodes.last_mut().unwrap().kind
        else {
            unreachable!()
        };
        Arc::make_mut(sources)[0] = Some(map);
        assert_eq!(
            crate::validate_auxiliary_graph(&raw),
            Err(EffectGraphError::ConflictingAuxiliaryInput { slot: 17 })
        );
    }

    #[test]
    fn multi_source_requires_ports_even_when_every_input_is_unbound() {
        for effect in [card_field(), caustics()] {
            let mut builder = EffectGraphBuilderState::new();
            builder.append_unary(effect.render_op());
            let graph = builder.finish();
            assert!(matches!(
                crate::validate_auxiliary_graph(&graph),
                Err(EffectGraphError::InvalidMultiSourceInputs { .. })
            ));
        }
    }

    #[test]
    fn multi_source_caustics_charges_workspace_only_for_bound_water() {
        use crate::caustics::CausticsSource;
        for bound in [
            None,
            Some(CausticsSource::Sky),
            Some(CausticsSource::WaterSurface),
        ] {
            let mut builder = EffectGraphBuilderState::new();
            let mut sources = [None; 3];
            let mut extents = Vec::new();
            if let Some(role) = bound {
                let source = builder.append_external_input(
                    7,
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                );
                sources[role as usize] = Some(source);
                extents.push((7, EffectFrameExtent::new(17, 7)));
            }
            builder.append_multi_source(caustics(), sources);
            let graph = crate::compile_reference_render_graph(builder.finish()).unwrap();
            let extent = EffectFrameExtent::new(83, 41);
            let scratch = if bound == Some(CausticsSource::WaterSurface) {
                8
            } else {
                0
            };
            assert_eq!(
                crate::estimate_compiled_float_raster_working_bytes(&graph, extent, &extents)
                    .unwrap(),
                83 * 41 * (16 + 16 + scratch)
            );
            assert!(matches!(
                crate::estimate_compiled_float_raster_working_bytes(
                    &graph,
                    EffectFrameExtent::new(8192, 4097),
                    &extents
                ),
                Err(crate::EffectFloatExecutionError::Caustics(
                    crate::CausticsError::Budget
                ))
            ));
        }
    }
}
