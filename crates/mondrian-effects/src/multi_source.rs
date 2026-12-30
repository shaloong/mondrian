//! Spatial effects with an ordered list of optional, independently sampled images.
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
    /// One optional image per cell, in row-major order.
    VideoCollage(crate::VideoCollageGrade),
    /// Bottom image, water height field and sky image.
    Caustics(Arc<crate::CausticsGrade>),
}

impl MultiSourceEffect {
    pub(crate) fn render_op(&self) -> EffectRenderOp {
        match self {
            Self::VideoCollage(grade) => EffectRenderOp::VideoCollage { grade: *grade },
            Self::Caustics(grade) => EffectRenderOp::Caustics { grade: Arc::clone(grade) },
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video_collage",
            Self::Caustics(_) => "caustics",
        }
    }

    pub(crate) fn primary_raster_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video_collage_requires_primary_raster",
            Self::Caustics(_) => "caustics_requires_primary_raster",
        }
    }

    pub(crate) fn full_grid_requirement(&self) -> &'static str {
        match self {
            Self::VideoCollage(_) => "video collage requires the full input grid",
            Self::Caustics(_) => "caustics requires the full input grid",
        }
    }

    pub(crate) fn source_count(&self) -> usize {
        match self {
            Self::VideoCollage(grade) => grade.tile_count(),
            Self::Caustics(_) => crate::caustics::CausticsSource::ALL.len(),
        }
    }

    /// Called after the graph has checked the complete port count.
    pub(crate) fn role(&self, index: usize) -> crate::AuxiliaryRole {
        use crate::caustics::CausticsSource;
        match self {
            Self::VideoCollage(_) => crate::AuxiliaryRole::Layer,
            Self::Caustics(_) => match CausticsSource::ALL[index] {
                CausticsSource::WaterSurface => crate::AuxiliaryRole::Map,
                CausticsSource::Bottom | CausticsSource::Sky => crate::AuxiliaryRole::Layer,
            },
        }
    }

    /// Additional CPU workspace while the primary and output rasters are live.
    /// The frame owners separately charge the actual bound source grids.
    pub(crate) fn scratch_bytes<E: From<crate::CausticsError>>(
        &self,
        extent: crate::EffectFrameExtent,
        sources: &[Option<EffectGraphNodeId>],
    ) -> Result<usize, E> {
        match self {
            Self::VideoCollage(_) => Ok(0),
            Self::Caustics(grade) => {
                // Validate the raster ceiling even for the flat-water path.
                let bytes = grade.scratch_bytes(extent).ok_or(crate::CausticsError::Budget)?;
                let water =
                    sources[crate::caustics::CausticsSource::WaterSurface as usize].is_some();
                Ok(if grade.has_surface(water) { bytes } else { 0 })
            }
        }
    }

    pub(crate) fn invalid_sources(&self, node: EffectGraphNodeId) -> EffectGraphError {
        match self {
            Self::VideoCollage(_) => EffectGraphError::InvalidVideoCollageSources { node },
            Self::Caustics(_) => EffectGraphError::InvalidMultiSourceInputs { node },
        }
    }

    pub(crate) fn apply_controlled<E>(
        &self,
        primary: EffectFloatFrameView<'_>,
        sources: &[Option<AuxiliaryFloatFrame<'_>>],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E>
    where
        E: From<crate::VideoCollageError>
            + From<crate::CausticsError>
            + From<EffectFloatFrameError>,
    {
        match self {
            Self::VideoCollage(grade) => crate::video_collage::apply_video_collage_controlled(
                primary, sources, *grade, checkpoint,
            ),
            Self::Caustics(grade) => {
                crate::caustics::apply_caustics_controlled(primary, sources, grade, checkpoint)
            }
        }
    }

    /// Static and temporal plans use the same pass, differing only in how a
    /// graph leaf resolves to its host slot and when image sampling is bound.
    pub(crate) fn gpu_pass<E>(
        &self,
        sources: &[Option<EffectGraphNodeId>],
        resolve: impl FnMut(EffectGraphNodeId) -> Result<u32, E>,
    ) -> Result<EffectGpuSpatialPass, E> {
        let slots = Arc::from(resolve_sources(sources, resolve)?);
        Ok(match self {
            Self::VideoCollage(grade) => {
                EffectGpuSpatialPass::VideoCollage { grade: *grade, slots, sampling: None }
            }
            Self::Caustics(grade) => {
                EffectGpuSpatialPass::Caustics { grade: Arc::clone(grade), slots, sampling: None }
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
        let kind = crate::EffectType::Caustics;
        let mut effect = crate::instantiate_effect_node(kind.clone()).unwrap();
        let offsets = [-1, -3, 2];
        for (port, ticks) in crate::caustics::CausticsSource::ALL.into_iter().zip(offsets) {
            let source = VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(ticks, 24).unwrap(),
                    mode: VisualSourceBoundary::Transparent,
                },
            };
            effect
                .set_static_value_by_parameter(
                    &kind.parameter_id(port.key()).unwrap(),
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
            [
                AuxiliaryRole::Layer,
                AuxiliaryRole::Map,
                AuxiliaryRole::Layer
            ]
        );
        for (port, ticks) in ports.iter().zip(offsets) {
            assert_eq!(port.time_offset(), TimelineTime::new(ticks, 24).unwrap());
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
