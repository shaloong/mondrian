//! Bind a described, installed OpenFX Filter to the shared visual effect graph.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mondrian_core::automation::{
    ParameterInvalidValuePolicy, ParameterNumericContract, ParameterNumericRange,
    ParameterResourceContract, ParameterResourceReference, ParameterUnit, PropertyBag,
    PropertyDescriptor, PropertyValue, ResourcePathKind, ResourcePathSelection,
};
use mondrian_core::{MondrianError, ParameterId};
use mondrian_effects::{
    register_effect_definition, EffectCachePolicy, EffectColorDomainContract, EffectDefinition,
    EffectDefinitionError, EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
    EffectExtensionContract, EffectFloatProcessorFactory, EffectFloatProcessorInstance,
    EffectFloatProcessorPreparation, EffectGraphBuildError, EffectGraphTopology,
    EffectProcessorControl, EffectProcessorStopReason, EffectResourceLifetime,
    EffectRoiPropagation, EffectSequentialFrameRange, EffectStateModel, EffectTemporalInputExtent,
    EffectType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod general;
#[cfg(test)]
mod general_native_tests;
mod input_owner;
#[cfg(test)]
mod input_owner_native_tests;
#[cfg(test)]
mod named_inputs_native_tests;
mod parameters;
#[cfg(test)]
mod regional_performance_tests;
#[cfg(test)]
mod residency_native_tests;
mod retimer;
#[cfg(test)]
mod retimer_native_tests;
mod transition;

use crate::openfx_adapter::{OpenFxBinaryInspection, OpenFxPluginDescriptor};
use crate::openfx_host::{
    observe_openfx_with_checkpoint, observe_selected_openfx_with_checkpoint, OpenFxBytesSupport,
    OpenFxContext, OpenFxDescribeNotices, OpenFxDescriptionObservation, OpenFxDoubleType,
    OpenFxFilterDescription, OpenFxFilterSession, OpenFxFrameOrder, OpenFxFrameTransport,
    OpenFxHostError, OpenFxParameterBinding, OpenFxParameterQueryMode, OpenFxParameterValue,
    OpenFxRenderBackend, OpenFxRenderMode, OpenFxRenderTiming, OpenFxSequentialRange,
    OpenFxStartup, OpenFxStringMode, OPENFX_MAX_STRING_BYTES,
};

/// A selected context cannot be represented by the admitted visual effect contract.
#[derive(Debug, thiserror::Error)]
pub enum OpenFxEffectRegistrationError {
    /// The supervised description child failed or rejected the selected context.
    #[error(transparent)]
    Host(#[from] OpenFxHostError),
    /// The effect describes a schema that cannot be authored exactly.
    #[error("OpenFX effect schema is unsupported: {0}")]
    Schema(String),
    /// The definition registry rejected the admitted schema.
    #[error(transparent)]
    Registry(#[from] EffectDefinitionError),
}

#[derive(Clone, Serialize)]
struct BoundParameter {
    name: String,
    parameter_id: Option<ParameterId>,
    default_value: OpenFxParameterValue,
    native_project_default: bool,
}

/// One compiled invocation snapshot. These values do not own authored state;
/// their clock, parameter bindings and input ranges come from the host compiler.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxGraphParameters {
    /// Lossless author clock; timing.frame_rate is its native double projection.
    pub author_frame_rate: mondrian_core::Rational,
    /// Exact time of this compiled invocation. Older prepared payloads can
    /// still use the native coordinate when no exact author time is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_time: Option<mondrian_core::TimelineTime>,
    /// Output evaluation in the same owning author clock.
    pub timing: OpenFxRenderTiming,
    /// Canonical compiled parameter transaction snapshot.
    pub values: BTreeMap<String, OpenFxParameterBinding>,
    /// Bytes stay in the graph's typed attachments. This binds native names
    /// to the corresponding authored values without serializing the payload.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binary_parameters: BTreeMap<String, ParameterId>,
    /// Nominal per-port ranges in frozen layout order. Named zero requires Some([]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_ranges: Option<Box<[crate::openfx_host::OpenFxInputRange]>>,
}

impl OpenFxGraphParameters {
    fn exact_render_time(&self) -> Option<(f64, mondrian_core::TimelineTime)> {
        self.author_time.map(|time| (self.timing.frame, time))
    }

    fn validate_input_contract(
        &self,
        layout: &crate::openfx_host::OpenFxInputLayout,
    ) -> Result<(), mondrian_effects::EffectProcessorInvocationError> {
        let ranges_match = match (layout.ports(), self.input_ranges.as_deref()) {
            (Some(names), Some(ranges)) => names.len() == ranges.len(),
            (None, None) => true,
            _ => false,
        };
        if self.author_frame_rate.num <= 0
            || self.author_frame_rate.den <= 0
            || self.author_frame_rate.to_f64() != self.timing.frame_rate
            || self.author_time.is_some_and(|time| {
                time.to_frame_coordinate(self.author_frame_rate).ok() != Some(self.timing.frame)
            })
            || !ranges_match
        {
            return Err(
                mondrian_effects::EffectProcessorInvocationError::InputFailed(Box::new(
                    mondrian_effects::EffectExecutionError::InputUnavailable {
                        reason:
                            "compiled OpenFX clock or input ranges differ from the frozen layout"
                                .into(),
                    },
                )),
            );
        }
        Ok(())
    }
}

/// A definition retains only an immutable selection, never a native instance.
#[derive(Debug)]
struct OpenFxProcessorFactory {
    helper: PathBuf,
    inspection: OpenFxBinaryInspection,
    plugin: OpenFxPluginDescriptor,
    context: OpenFxContext,
    input_layout: crate::openfx_host::OpenFxInputLayout,
    frame_order: OpenFxFrameOrder,
    instance_policy: crate::openfx_host::OpenFxInstancePolicy,
    backend: OpenFxRenderBackend,
    parameter_bytes_support: OpenFxBytesSupport,
    current_source_only: bool,
}

#[derive(Debug)]
struct OpenFxProcessorInstance {
    last_input_work: Option<std::time::Duration>,
    context: OpenFxContext,
    input_layout: crate::openfx_host::OpenFxInputLayout,
    startup: Option<OpenFxStartup>,
    gui_presence: Option<std::sync::Weak<dyn mondrian_effects::EffectProcessorGuiPresence>>,
    image_scratch: crate::openfx_host::OpenFxImageScratch,
}

/// Execute a read-only Overlay Draw on the retained processor that produced
/// this viewed frame. Call on the original Preview visual worker.
pub(crate) fn draw_retained_openfx_overlay<T>(
    scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    presented: crate::app::preview_viewer_overlay::PresentedOpenFxFrame,
    prepare: impl FnOnce(
        crate::openfx_host::OpenFxOverlayFrame,
    ) -> Option<(
        crate::openfx_host::OverlayGeometry,
        Option<[f64; 6]>,
        std::time::Instant,
        T,
    )>,
) -> mondrian_core::Result<Option<(crate::openfx_host::OpenFxOverlayCompletion, T)>> {
    invoke_retained_openfx_overlay(
        scratch,
        occurrence,
        presented,
        crate::openfx_host::OpenFxOverlayCompletion::temporary_command_bytes(),
        |session, frame, remaining| {
            let Some((geometry, clip_projection, deadline, projection)) = prepare(frame) else {
                return Ok(None);
            };
            if let Some(pending) =
                session.prepare_legacy_overlay_before(frame, deadline, remaining)?
            {
                return Ok(Some((pending, projection)));
            }
            session
                .draw_overlay_before(frame, geometry, clip_projection, deadline, Some(remaining))
                .map(|completion| Some((completion, projection)))
        },
    )
}

/// Resolve the exact presented frame on the worker that produced it.
pub(crate) fn invoke_retained_openfx_overlay<T>(
    scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    presented: crate::app::preview_viewer_overlay::PresentedOpenFxFrame,
    temporary_bytes: usize,
    invoke: impl FnOnce(
        &mut OpenFxFilterSession,
        crate::openfx_host::OpenFxOverlayFrame,
        usize,
    ) -> Result<Option<T>, crate::openfx_host::OpenFxHostError>,
) -> mondrian_core::Result<Option<T>> {
    let origin = presented.origin();
    invoke_retained_openfx_overlay_owner(
        scratch,
        occurrence,
        origin,
        temporary_bytes,
        |session, remaining| {
            let Some(frame) = session.overlay_for_presentation(origin) else {
                return Ok(None);
            };
            invoke(session, frame, remaining)
        },
    )
}

/// Resolve a retained instance even if it has processed a newer frame.
/// Use this boundary for retiring instance-owned state, never for hit testing.
pub(crate) fn invoke_retained_openfx_overlay_owner<T>(
    scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    origin: crate::openfx_host::OpenFxNativeFrameIdentity,
    temporary_bytes: usize,
    invoke: impl FnOnce(
        &mut OpenFxFilterSession,
        usize,
    ) -> Result<Option<T>, crate::openfx_host::OpenFxHostError>,
) -> mondrian_core::Result<Option<T>> {
    invoke_retained_openfx_native_owner(
        scratch,
        occurrence,
        origin,
        temporary_bytes,
        |session, remaining| {
            if !session.owns_overlay_origin(origin) {
                return Ok(None);
            }
            invoke(session, remaining)
        },
    )
}

pub(crate) fn invoke_retained_openfx_native_owner<T>(
    scratch: &mut mondrian_renderer::TimelineCompositeScratch,
    occurrence: mondrian_effects::EffectProcessorOccurrenceId,
    origin: crate::openfx_host::OpenFxNativeFrameIdentity,
    temporary_bytes: usize,
    invoke: impl FnOnce(
        &mut OpenFxFilterSession,
        usize,
    ) -> Result<Option<T>, crate::openfx_host::OpenFxHostError>,
) -> mondrian_core::Result<Option<T>> {
    scratch.invoke_retained_native_idle(
        occurrence,
        origin.processor_owner(),
        temporary_bytes,
        |instance: &mut OpenFxProcessorInstance, remaining| {
            let Some(OpenFxStartup::Ready(session)) = instance.startup.as_mut() else {
                return Ok(None);
            };
            if !session.owns_native_origin(origin) {
                return Ok(None);
            }
            invoke(session, remaining).map_err(|error| MondrianError::WorkflowStepFailed {
                step_id: "openfx_native_control".into(),
                reason: error.to_string(),
            })
        },
    )
}

/// Prepare a General factory for a host compiler's explicit connected sources.
/// Description must come from the same exact inspected class/version. A nonempty
/// layout requires a real Effect occurrence and the original named-input service;
/// this function neither invents an author owner nor registers a Clip definition.
pub fn general_processor_factory(
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    description: &OpenFxFilterDescription,
    connected: Vec<String>,
) -> Result<Arc<dyn EffectFloatProcessorFactory>, OpenFxHostError> {
    inspection.require_plugin(plugin)?;
    if description.identifier != plugin.identifier {
        return Err(OpenFxHostError::Invalid(
            "General description differs from the exact selected class".into(),
        ));
    }
    let input_layout = crate::openfx_host::OpenFxInputLayout::named(description, connected)?;
    Ok(Arc::new(OpenFxProcessorFactory {
        helper: helper.to_owned(),
        inspection: inspection.clone(),
        plugin: plugin.clone(),
        context: OpenFxContext::General,
        input_layout,
        frame_order: description.frame_order,
        instance_policy: description.instance_policy,
        backend: OpenFxRenderBackend::Cpu,
        parameter_bytes_support: parameter_bytes_support(description),
        current_source_only: false,
    }))
}

fn processor_checkpoint(control: &mut EffectProcessorControl<'_>) -> Result<(), OpenFxHostError> {
    control.check().map_err(|_| match control.stop_reason() {
        Some(EffectProcessorStopReason::DeadlineExpired) => OpenFxHostError::DeadlineExceeded,
        _ => OpenFxHostError::Canceled,
    })
}

fn processor_host_error(
    error: OpenFxHostError,
    control: &EffectProcessorControl<'_>,
) -> MondrianError {
    if control.stop_reason().is_some() {
        MondrianError::Cancelled
    } else {
        // An adapter transport timeout is a worker fault. Only an observed
        // scheduler stop may report cancellation without runtime quarantine.
        MondrianError::WorkflowStepFailed {
            step_id: "openfx_filter_execution".to_owned(),
            reason: error.to_string(),
        }
    }
}

impl EffectFloatProcessorFactory for OpenFxProcessorFactory {
    fn permits_independent_cpu_owners(&self) -> bool {
        self.backend == OpenFxRenderBackend::Cpu
            && self.frame_order != OpenFxFrameOrder::Required
            && self.instance_policy.permits_concurrent_instances()
    }

    fn supports_gpu_frontier(&self) -> bool {
        ((cfg!(target_os = "macos") && self.backend == OpenFxRenderBackend::MetalBuffers)
            || (cfg!(any(target_os = "linux", target_os = "windows"))
                && self.backend == OpenFxRenderBackend::OpenClBuffers))
            && self.context == OpenFxContext::Filter
            && self.current_source_only
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn gpu_frontier_preparation_device(
        &self,
        device: mondrian_effects::EffectGpuFrameDevice,
    ) -> Option<mondrian_effects::EffectGpuFrameDevice> {
        (self.supports_gpu_frontier()
            && self.backend == OpenFxRenderBackend::OpenClBuffers
            && crate::openfx_host::OpenFxOpenClDevice::from_frontier(device).is_some())
        .then_some(device)
    }

    fn supports_image_output(&self) -> bool {
        true
    }
    fn supports_image_layout(&self) -> bool {
        true
    }

    fn supports_interactive_preview(&self) -> bool {
        self.frame_order == OpenFxFrameOrder::Required
    }
    fn occurrence_kind(&self) -> mondrian_effects::EffectProcessorOccurrenceKind {
        if self.context == OpenFxContext::Transition {
            mondrian_effects::EffectProcessorOccurrenceKind::VideoTransition
        } else {
            mondrian_effects::EffectProcessorOccurrenceKind::Effect
        }
    }
    fn requires_input_service(&self) -> bool {
        self.input_layout.input_count() != 0
    }
    fn input_role(&self) -> mondrian_effects::EffectFloatProcessorInputRole {
        match &self.input_layout {
            crate::openfx_host::OpenFxInputLayout::Source => {
                mondrian_effects::EffectFloatProcessorInputRole::SingleImage
            }
            crate::openfx_host::OpenFxInputLayout::OutputOnly => {
                mondrian_effects::EffectFloatProcessorInputRole::NoImage
            }
            crate::openfx_host::OpenFxInputLayout::Named(names) if names.is_empty() => {
                mondrian_effects::EffectFloatProcessorInputRole::NoImage
            }
            crate::openfx_host::OpenFxInputLayout::Named(names) => {
                mondrian_effects::EffectFloatProcessorInputRole::NamedImages(
                    std::num::NonZeroU16::new(names.len() as u16)
                        .expect("factory layout was validated before publication"),
                )
            }
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        mondrian_effects::EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
    }
    fn alpha_contract(&self) -> mondrian_effects::EffectAlphaContract {
        if self.input_layout.input_count() == 0 {
            mondrian_effects::EffectAlphaContract::SOURCE_FLOAT
        } else {
            mondrian_effects::EffectAlphaContract::NATIVE_FLOAT
        }
    }
    fn storage(
        &self,
        request: mondrian_effects::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
        self.storage_for_transport(request, OpenFxFrameTransport::Viewport)
    }

    fn image_storage(
        &self,
        request: mondrian_effects::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<Option<mondrian_effects::EffectFloatProcessorStorage>> {
        self.storage_for_transport(request, OpenFxFrameTransport::CompleteImage)
            .map(Some)
    }

    fn sequential_storage(
        &self,
        request: mondrian_effects::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
        self.storage_for_transport(request, OpenFxFrameTransport::CompleteImage)
    }

    fn prepare(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.prepare_with_mode(
            request,
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::Viewport,
            None,
            control,
        )
    }

    fn prepare_image(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.prepare_with_mode(
            request,
            OpenFxRenderMode::Independent,
            OpenFxFrameTransport::CompleteImage,
            None,
            control,
        )
    }

    fn prepare_gpu_frontier(
        &self,
        request: EffectFloatProcessorPreparation,
        device: mondrian_effects::EffectGpuFrameDevice,
        complete_image_owner: bool,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        let transport = if complete_image_owner {
            OpenFxFrameTransport::CompleteImage
        } else {
            OpenFxFrameTransport::Viewport
        };
        self.prepare_with_mode(
            request,
            OpenFxRenderMode::Independent,
            transport,
            Some(device),
            control,
        )
    }

    fn prepare_sequential(
        &self,
        request: EffectFloatProcessorPreparation,
        range: EffectSequentialFrameRange,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.prepare_with_mode(
            request,
            OpenFxRenderMode::Ordered(OpenFxSequentialRange {
                first_frame: range.first(),
                last_frame: range.last(),
            }),
            OpenFxFrameTransport::CompleteImage,
            None,
            control,
        )
    }

    fn prepare_interactive_preview(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.prepare_with_mode(
            request,
            OpenFxRenderMode::Interactive,
            OpenFxFrameTransport::Viewport,
            None,
            control,
        )
    }
}

pub(crate) const OPENFX_CALLBACK_LIMIT: std::num::NonZeroUsize =
    std::num::NonZeroUsize::new(4).unwrap();

pub(crate) fn openfx_callback_workers(parallelism: std::num::NonZeroUsize) -> u32 {
    // Native ThreadSuite::maxWorkers. The C ABI validates the requested cap
    // when accounting for the worker stacks and when starting a new owner.
    parallelism.min(OPENFX_CALLBACK_LIMIT).get() as u32
}

fn parameter_bytes_support(description: &OpenFxFilterDescription) -> OpenFxBytesSupport {
    let mut support = OpenFxBytesSupport::Disabled;
    for parameter in &description.parameters {
        if matches!(parameter.default_value, OpenFxParameterValue::Bytes(_)) {
            if parameter.can_animate {
                return OpenFxBytesSupport::Animated;
            }
            support = OpenFxBytesSupport::Static;
        }
        if parameter.can_animate
            && matches!(parameter.default_value, OpenFxParameterValue::Custom(_))
        {
            return OpenFxBytesSupport::Animated;
        }
    }
    support
}

impl OpenFxProcessorFactory {
    fn storage_for_transport(
        &self,
        request: mondrian_effects::EffectFloatProcessorSizing,
        transport: OpenFxFrameTransport,
    ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
        let storage = OpenFxFilterSession::storage_for_transport(
            request.width,
            request.height,
            &self.input_layout,
            transport,
            openfx_callback_workers(request.parallelism),
        )
        .map_err(|error| MondrianError::WorkflowStepFailed {
            step_id: "openfx_filter_frame_contract".to_owned(),
            reason: error.to_string(),
        })?;
        // A waiting startup uses the same slot as a ready session. The selection
        // can retain two paths, a plugin identifier and two handshake nonces
        // during that phase. The bundle path is an ancestor of the binary.
        let startup_inline_bytes = std::mem::size_of::<Option<OpenFxStartup>>()
            .saturating_sub(std::mem::size_of::<OpenFxFilterSession>());
        let startup_bytes = self
            .inspection
            .binary_path
            .as_os_str()
            .as_encoded_bytes()
            .len()
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(self.plugin.identifier.len()))
            .and_then(|bytes| bytes.checked_add(2 * uuid::fmt::Hyphenated::LENGTH))
            .and_then(|bytes| bytes.checked_add(std::mem::size_of::<mio::event::Event>()))
            .and_then(|bytes| bytes.checked_add(startup_inline_bytes));
        // GUI presence is weak. The instance also owns an immutable layout
        // copy for its borrowed source owner. Allocator administration remains
        // an explicit frontier.
        let instance_bytes = std::mem::size_of::<
            Option<std::sync::Weak<dyn mondrian_effects::EffectProcessorGuiPresence>>,
        >()
        .checked_add(std::mem::size_of::<crate::openfx_host::OpenFxInputLayout>())
        .and_then(|bytes| bytes.checked_add(self.input_layout.retained_bytes()))
        .and_then(|bytes| bytes.checked_add(startup_bytes?))
        .and_then(|bytes| bytes.checked_add(crate::openfx_host::OpenFxImageScratch::fixed_bytes()))
        .ok_or_else(|| MondrianError::WorkflowStepFailed {
            step_id: "openfx_input_layout_storage".into(),
            reason: "instance startup or layout storage overflows".into(),
        })?;
        let active = storage.active_peak_bytes().checked_add(instance_bytes).and_then(|bytes| {
            bytes.checked_add(OpenFxFilterSession::parameter_bytes_peak(
                self.parameter_bytes_support,
            ))
        });
        let retained = storage.retained_bytes().checked_add(instance_bytes);
        match (active, retained) {
            (Some(active), Some(retained)) => {
                mondrian_effects::EffectFloatProcessorStorage::new(active, retained)
            }
            _ => Err(MondrianError::WorkflowStepFailed {
                step_id: "openfx_filter_frame_contract".to_owned(),
                reason: "GUI pointer storage overflow".to_owned(),
            }),
        }
    }

    fn prepare_with_mode(
        &self,
        request: EffectFloatProcessorPreparation,
        mode: OpenFxRenderMode,
        transport: OpenFxFrameTransport,
        preparation_device: Option<mondrian_effects::EffectGpuFrameDevice>,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        let project_geometry =
            request.project_geometry.ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "openfx_project_geometry".to_owned(),
                reason: "compiled OpenFX occurrence has no owner project geometry".to_owned(),
            })?;
        let overlay = if control.owns_native_viewer_actions()
            && !matches!(mode, OpenFxRenderMode::Ordered(_))
        {
            crate::openfx_host::OpenFxOverlayMode::DrawV2
        } else {
            crate::openfx_host::OpenFxOverlayMode::EFFECT_SCHEMA
        };
        let result = (|| {
            let deadline = control.deadline();
            let callback_workers = openfx_callback_workers(control.processor_parallelism());
            let viewer_owned = control.owns_native_viewer_actions();
            let opencl_device =
                preparation_device.and_then(crate::openfx_host::OpenFxOpenClDevice::from_frontier);
            let mut checkpoint = || processor_checkpoint(control);
            let startup = OpenFxFilterSession::launch_selected_for_render(
                crate::openfx_host::OpenFxSessionRequest {
                    helper: &self.helper,
                    inspection: &self.inspection,
                    plugin: &self.plugin,
                    width: request.width,
                    height: request.height,
                    input_format: request.format,
                    project_geometry,
                    context: self.context,
                    input_layout: self.input_layout.clone(),
                },
                crate::openfx_host::OpenFxExecutionProfile {
                    render_mode: mode,
                    transport,
                    backend: self.backend,
                    viewer_overlay: overlay,
                    callback_workers,
                    parameter_bytes_support: self.parameter_bytes_support,
                    opencl_device,
                },
                deadline,
                &mut checkpoint,
            )?;
            // The CPU Describe worker advertises one callback worker. Other
            // runtime profiles may report their own policy at native admission.
            let startup = if self.backend == OpenFxRenderBackend::Cpu && callback_workers == 1 {
                startup.with_described_instance_policy(self.instance_policy)
            } else {
                startup
            };
            if mode == OpenFxRenderMode::Independent
                && self.backend == OpenFxRenderBackend::Cpu
                && (deadline.is_some() || viewer_owned)
            {
                Ok(OpenFxStartup::Waiting(startup))
            } else {
                match startup.advance(deadline, &mut checkpoint)? {
                    OpenFxStartup::Waiting(_) => Err(OpenFxHostError::DeadlineExceeded),
                    ready => Ok(ready),
                }
            }
        })();
        // A blocking wait can reach the deadline after its last checkpoint.
        // Let the scheduler classify the stop before mapping a host timeout.
        if matches!(result, Err(OpenFxHostError::DeadlineExceeded)) {
            control.check()?;
        }
        let startup = result.map_err(|error| processor_host_error(error, control))?;
        Ok(Box::new(OpenFxProcessorInstance {
            last_input_work: None,
            context: self.context,
            input_layout: self.input_layout.clone(),
            startup: Some(startup),
            gui_presence: None,
            image_scratch: Default::default(),
        }))
    }
}

impl OpenFxProcessorInstance {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn gpu_frontier_frame(
        image: crate::openfx_host::OpenFxImageLayout,
        target: mondrian_effects::EffectGpuFrontierRequest,
        project_height: u32,
        retained_bytes: usize,
        source: impl std::any::Any + Send,
    ) -> mondrian_core::Result<mondrian_effects::EffectGpuFrontierFrame> {
        let image_error = |reason: String| MondrianError::WorkflowStepFailed {
            step_id: "openfx_gpu_output".into(),
            reason,
        };
        let layout = mondrian_effects::EffectFloatImageLayout::new(
            image.raster(),
            image.format(),
            image.domain().sampling(),
        )
        .map_err(|error| image_error(error.to_string()))?
        .with_support(Self::output_support(image.domain(), project_height)?)
        .map_err(|error| image_error(error.to_string()))?;
        Ok(mondrian_effects::EffectGpuFrontierFrame::new(
            target,
            layout,
            retained_bytes,
            source,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn produce_image_delivery(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<mondrian_effects::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        coverage: mondrian_effects::EffectProcessorInputRegion,
        frontier: Option<mondrian_effects::EffectGpuFrontierRequest>,
        params: &serde_json::Value,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectGpuFrontierOutput,
            Option<mondrian_effects::EffectProcessorFeedback>,
        ),
        mondrian_effects::EffectProcessorInvocationError,
    > {
        use mondrian_effects::{
            EffectFloatImageLayout, EffectFloatImageOutput, EffectFloatImageRegion,
            EffectProcessorInputRegion,
        };
        let image_error = |reason: String| MondrianError::WorkflowStepFailed {
            step_id: "openfx_image_output".into(),
            reason,
        };
        let output_region = match coverage {
            EffectProcessorInputRegion::FullFrame => None,
            EffectProcessorInputRegion::PixelBounds { min, max } => {
                coverage.validate().map_err(|error| image_error(error.to_string()))?;
                // Intersect in the native plane. Saturating outside its signed
                // range cannot change an intersection with a representable RoD.
                let flip_y = |y| {
                    (i64::from(request.height) - i64::from(y))
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                };
                Some([min[0], flip_y(max[1]), max[0], flip_y(min[1])])
            }
        };
        control.check()?;
        let parameters = self.read_parameters(params, resources)?;
        self.begin_action(control, resources)?;
        let mut memory_refusal = None;
        let result = {
            let deadline = control.deadline();
            let gui = self.gui_admission(control);
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            let opencl_output = frontier
                .filter(|_| output_region.is_none() && !gui.is_open())
                .and_then(|target| {
                    use crate::openfx_host::OpenClRendererOutput;
                    use mondrian_effects::EffectGpuFrameDevice;
                    let storage = match target.device() {
                        EffectGpuFrameDevice::Vulkan { .. } => OpenClRendererOutput::Vulkan(
                            resources.gpu_frontier_storage::<mondrian_renderer::context::VulkanStorageReleaseQueue>()?
                        ),
                        #[cfg(target_os = "windows")]
                        EffectGpuFrameDevice::Dx12 { .. } => OpenClRendererOutput::Dx12(
                            resources.gpu_frontier_storage::<mondrian_renderer::dx12_shared_output::Dx12OutputAllocator>()?
                        ),
                        _ => return None,
                    };
                    Some(crate::openfx_host::OpenClOutputOffer {
                        storage,
                        max_retained_bytes: target.max_retained_bytes(),
                        extent: target.extent(),
                        source_format: target.transfer().source_format(),
                    })
                });
            let scratch = self.image_scratch.start_action(resources.reusable_backing_limit());
            let reclaim = scratch.clone();
            resources.set_reusable_backing_reclaimer(move || reclaim.release_idle_active());
            let session = Self::ready_session(&mut self.startup);
            let active_device_backing = session.retained_device_bytes();
            let active_suite_backing = session.retained_suite_memory_bytes();
            let mut owner = input_owner::ProcessorRenderOwner {
                first_input_at: None,
                control,
                resources,
                memory_refusal: &mut memory_refusal,
                input_layout: &self.input_layout,
                frame_extent: mondrian_effects::EffectFrameExtent::new(
                    request.width,
                    request.height,
                ),
                format: request.format,
                sampling,
                author_frame_rate: parameters.author_frame_rate,
                exact_render_time: parameters.exact_render_time(),
                image_scratch: scratch,
                settled_curve_grant: 0,
                active_device_backing,
                active_suite_backing,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                opencl_output,
            };
            let result = Self::ready_session(&mut self.startup).produce_image_delivery_with_owner(
                &parameters.timing,
                &parameters.values,
                input,
                sampling,
                parameters.input_ranges.as_deref(),
                deadline,
                gui,
                output_region,
                frontier,
                &mut owner,
            );
            self.last_input_work =
                owner.first_input_at.filter(|_| result.is_ok()).map(|start| start.elapsed());
            result
        };
        let (image, feedback) = self.complete_host_call(result, memory_refusal, control)?;
        let image = match image {
            crate::openfx_host::OpenFxImageDelivery::Raster(image) => image,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            crate::openfx_host::OpenFxImageDelivery::Vulkan(image) => {
                let target = frontier.ok_or_else(|| {
                    image_error("OpenFX Vulkan output lost its GPU target".into())
                })?;
                let layout = image.layout;
                let source = image.into_renderer_source();
                let bytes = source.allocation_bytes() as usize;
                let frame =
                    Self::gpu_frontier_frame(layout, target, request.height, bytes, source)?;
                return Ok((
                    mondrian_effects::EffectGpuFrontierOutput::Device(frame),
                    feedback,
                ));
            }
            #[cfg(target_os = "windows")]
            crate::openfx_host::OpenFxImageDelivery::Dx12 { layout, bytes, source } => {
                let target = frontier
                    .ok_or_else(|| image_error("OpenFX DX12 output lost its GPU target".into()))?;
                let frame =
                    Self::gpu_frontier_frame(layout, target, request.height, bytes, source)?;
                return Ok((
                    mondrian_effects::EffectGpuFrontierOutput::Device(frame),
                    feedback,
                ));
            }
            #[cfg(target_os = "macos")]
            crate::openfx_host::OpenFxImageDelivery::Metal(image) => {
                let frame = Self::gpu_frontier_frame(
                    image.layout,
                    image.request(),
                    request.height,
                    image.retained_bytes(),
                    image.into_renderer_source(),
                )?;
                return Ok((
                    mondrian_effects::EffectGpuFrontierOutput::Device(frame),
                    feedback,
                ));
            }
        };
        let support = Self::output_support(image.domain(), request.height)?;
        let sampling = image.domain().sampling();
        let format = image.format();
        let output = if output_region.is_some() {
            let complete = image
                .complete_layout(request.height)
                .map_err(|error| processor_host_error(error, control))?;
            let layout = EffectFloatImageLayout::new(complete.raster(), format, sampling)
                .map_err(|error| image_error(error.to_string()))?
                .with_support(support)
                .map_err(|error| image_error(error.to_string()))?;
            let region = EffectFloatImageRegion::new(layout, coverage, image.into_image())
                .map_err(|error| image_error(error.to_string()))?;
            EffectFloatImageOutput::Region(region)
        } else {
            let image = match image.into_image() {
                Some((frame, origin)) => {
                    mondrian_effects::EffectFloatImage::from_frame(frame, origin)
                }
                None => mondrian_effects::EffectFloatImage::empty(format, sampling),
            }
            .map_err(|error| image_error(error.to_string()))?
            .with_support(support)
            .map_err(|error| image_error(error.to_string()))?;
            EffectFloatImageOutput::Complete(image)
        };
        Ok((
            mondrian_effects::EffectGpuFrontierOutput::Cpu(output),
            feedback,
        ))
    }

    fn begin_action(
        &mut self,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> mondrian_core::Result<()> {
        self.ensure_ready(control)?;
        Self::ready_session(&mut self.startup).offer_binary_reference(resources);
        Ok(())
    }

    fn ensure_ready(
        &mut self,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<()> {
        if matches!(self.startup, Some(OpenFxStartup::Ready(_))) {
            return Ok(());
        }
        let Some(OpenFxStartup::Waiting(startup)) = self.startup.take() else {
            return Err(processor_host_error(
                OpenFxHostError::Unavailable("OpenFX startup has retired".into()),
                control,
            ));
        };
        let deadline = control.deadline();
        let result = startup.advance(deadline, &mut || {
            processor_checkpoint(control).map_err(|error| {
                if control.stop_reason() == Some(EffectProcessorStopReason::FrameReplaced) {
                    OpenFxHostError::PreparationReplaced
                } else {
                    error
                }
            })
        });
        let error = match result {
            Ok(ready @ OpenFxStartup::Ready(_)) => {
                self.startup = Some(ready);
                return Ok(());
            }
            Ok(waiting @ OpenFxStartup::Waiting(_)) => {
                self.startup = Some(waiting);
                OpenFxHostError::DeadlineExceeded
            }
            Err(error) => error,
        };
        if matches!(error, OpenFxHostError::DeadlineExceeded) {
            control.check()?;
        }
        Err(processor_host_error(error, control))
    }

    fn ready_session(startup: &mut Option<OpenFxStartup>) -> &mut OpenFxFilterSession {
        let Some(OpenFxStartup::Ready(session)) = startup else {
            unreachable!("native calls require a ready OpenFX session");
        };
        session
    }

    fn output_support(
        domain: crate::openfx_host::OpenFxOutputDomain,
        reference_height: u32,
    ) -> Result<mondrian_effects::EffectImageSupport, MondrianError> {
        // Host has already validated the exact canonical-to-pixel enclosure.
        // Preserve its Cartesian values. ImageSpec::origin uses this same
        // entering raster reference, not the returned allocation's height.
        mondrian_effects::EffectImageSupport::new(
            domain.canonical_region(),
            domain.pixel_region().map(i64::from),
            [0, i64::from(reference_height)],
        )
        .map_err(|error| MondrianError::WorkflowStepFailed {
            step_id: "openfx_image_support".into(),
            reason: error.to_string(),
        })
    }
    fn read_parameters(
        &self,
        params: &serde_json::Value,
        resources: &mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<OpenFxGraphParameters, mondrian_effects::EffectProcessorInvocationError> {
        let mut parameters: OpenFxGraphParameters = serde_json::from_value(params.clone())
            .map_err(|error| MondrianError::WorkflowStepFailed {
                step_id: "openfx_graph_parameters".to_owned(),
                reason: error.to_string(),
            })?;
        parameters.validate_input_contract(&self.input_layout)?;
        if parameters
            .values
            .values()
            .any(|binding| matches!(binding.value, OpenFxParameterValue::Bytes(_)))
        {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "openfx_graph_parameters".into(),
                reason: "compiled OpenFX Bytes must resolve through the typed attachment".into(),
            }
            .into());
        }
        for (name, id) in std::mem::take(&mut parameters.binary_parameters) {
            let value = resources.binary_parameter(&id).ok_or_else(|| {
                MondrianError::WorkflowStepFailed {
                    step_id: "openfx_graph_parameters".into(),
                    reason: format!("OpenFX Bytes parameter '{name}' has no compiled attachment"),
                }
            })?;
            let mut binding =
                OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(value.clone()));
            if let Some(curve) = resources.binary_parameter_curve(&id) {
                let rate = parameters.author_frame_rate;
                let time_scale =
                    mondrian_core::TimeScale::new(rate.num, rate.den).map_err(|error| {
                        MondrianError::WorkflowStepFailed {
                            step_id: "openfx_graph_parameters".into(),
                            reason: error.to_string(),
                        }
                    })?;
                binding.query_mode =
                    OpenFxParameterQueryMode::HeldBytes { curve: curve.clone(), time_scale };
            }
            if parameters.values.insert(name, binding).is_some() {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "openfx_graph_parameters".into(),
                    reason: "compiled OpenFX bindings duplicate a Bytes parameter".into(),
                }
                .into());
            }
        }
        Ok(parameters)
    }

    fn gui_admission(
        &mut self,
        control: &EffectProcessorControl<'_>,
    ) -> mondrian_effects::EffectProcessorGuiAdmission {
        // Capture the weak real-view lifetime before its current admission.
        // If the view closes between samples, no untracked open-interface
        // claim can survive a completed frame without an idle End owner.
        let owner = Self::ready_session(&mut self.startup).processor_owner();
        let presence = control.native_gui_presence(owner);
        let gui = if presence
            .as_ref()
            .is_some_and(|presence| presence.upgrade().is_some_and(|presence| presence.is_open()))
        {
            control.native_gui_admission()
        } else {
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED
        };
        self.gui_presence = if gui.is_open() { presence } else { None };
        gui
    }

    fn complete_host_call<T>(
        &mut self,
        result: Result<T, OpenFxHostError>,
        memory_refusal: Option<mondrian_effects::EffectProcessorTransientMemoryRefusal>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<
        (T, Option<mondrian_effects::EffectProcessorFeedback>),
        mondrian_effects::EffectProcessorInvocationError,
    > {
        let output = match result {
            Ok(output) => output,
            Err(OpenFxHostError::InteractiveFrameUnavailable) => {
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::InteractiveFrameUnavailable,
                );
            }
            Err(OpenFxHostError::PreflightInputFailed(error)) => {
                control.check()?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::PreflightInputFailed(error),
                );
            }
            Err(OpenFxHostError::InputFailed(error)) => {
                control.check()?;
                return Err(mondrian_effects::EffectProcessorInvocationError::InputFailed(error));
            }
            Err(error @ OpenFxHostError::RenderDependencyCycle(_)) => {
                control.check()?;
                // The host refused this invocation's render admission while
                // resolving downstream Source work. Retire the interrupted
                // owner and report a dependency failure to the graph.
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::InputFailed(Box::new(
                        mondrian_effects::EffectExecutionError::InputUnavailable {
                            reason: error.to_string(),
                        },
                    )),
                );
            }
            Err(OpenFxHostError::SingleInstanceBusy { class_origin, .. }) => {
                control.check()?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::ExclusiveInstanceInUse {
                        class_origin,
                    },
                );
            }
            Err(OpenFxHostError::UserBlocked(feedback)) => {
                control.check()?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::UserBlocked(feedback),
                );
            }
            Err(OpenFxHostError::HostResourceRefused(refusal)) => {
                // Parent storage was refused before native processing. Do not
                // convert it to a plugin fault or make another retention choice.
                control.check()?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::HostResourceRefused(refusal),
                );
            }
            Err(OpenFxHostError::PreflightResourceRefused { refusal, feedback }) => {
                control.check()?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::PreflightResourceRefused {
                        refusal,
                        feedback: Some(feedback),
                    },
                );
            }
            Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) => {
                control.check()?;
                let refusal = memory_refusal
                    .filter(|refusal| refusal.required_bytes == required_bytes)
                    .ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: "openfx_preflight_memory".to_owned(),
                        reason: "native preflight refusal did not match the original bank decision"
                            .to_owned(),
                    })?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: Some(feedback),
                    },
                );
            }
            Err(OpenFxHostError::OutputGrowthRefused { required_bytes }) => {
                control.check()?;
                let refusal = memory_refusal
                    .filter(|refusal| refusal.required_bytes == required_bytes)
                    .ok_or_else(|| MondrianError::WorkflowStepFailed {
                        step_id: "openfx_output_growth_memory".to_owned(),
                        reason: "Output growth refusal did not match the original bank decision"
                            .to_owned(),
                    })?;
                return Err(
                    mondrian_effects::EffectProcessorInvocationError::RenderBudgetRefused(refusal),
                );
            }
            Err(error) => return Err(processor_host_error(error, control).into()),
        };
        control.check()?;
        Ok((
            output,
            Self::ready_session(&mut self.startup).take_feedback(),
        ))
    }
}

impl EffectFloatProcessorInstance for OpenFxProcessorInstance {
    fn take_non_resumable_work_duration(&mut self) -> Option<std::time::Duration> {
        self.last_input_work.take()
    }

    fn retained_idle(&mut self, owner_wake: Option<&std::task::Waker>) {
        if self.gui_presence.is_none()
            && let Some(OpenFxStartup::Ready(session)) = &self.startup
        {
            session.publish_optional_idle_instance(owner_wake);
        }
    }

    fn try_resume_retained(&mut self) -> bool {
        match &self.startup {
            // An interrupted preparation can time out while idle. Let the
            // bank prepare afresh before charging that timeout to a new frame.
            Some(OpenFxStartup::Waiting(startup)) => startup.can_resume(),
            Some(OpenFxStartup::Ready(session)) => session.try_resume_optional_instance(),
            None => false,
        }
    }

    fn reusable_backing_bytes(&self) -> usize {
        let scratch = self.image_scratch.retained_bytes();
        let Some(OpenFxStartup::Ready(session)) = &self.startup else {
            return scratch;
        };
        scratch
            .saturating_add(session.retained_curve_bytes())
            .saturating_add(session.retained_device_bytes())
            .saturating_add(session.retained_suite_memory_bytes())
    }

    fn active_peak_resident_bytes(&self) -> usize {
        match &self.startup {
            Some(OpenFxStartup::Ready(session)) => session.retained_native_parameter_bytes(),
            _ => 0,
        }
    }

    fn release_idle_reusable_backing(&mut self) -> bool {
        self.image_scratch.release_idle();
        match &mut self.startup {
            Some(OpenFxStartup::Ready(session)) => session.release_idle_device_backing(),
            _ => true,
        }
    }

    fn native_owner_id(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self.startup.as_ref()? {
            OpenFxStartup::Waiting(_) => None,
            OpenFxStartup::Ready(session) => Some(session.processor_owner()),
        }
    }

    fn idle_reuse_sequence(&self) -> Option<u64> {
        match self.startup.as_ref()? {
            OpenFxStartup::Waiting(startup) => startup.can_resume().then_some(0),
            OpenFxStartup::Ready(session) => session.idle_reuse_sequence(),
        }
    }

    fn has_pending_preparation(&self) -> bool {
        match self.startup.as_ref() {
            Some(OpenFxStartup::Waiting(_)) => true,
            // Ready authenticates the worker. Native creation belongs to the
            // first frame request, so a quiescent serial zero is still preparation.
            Some(OpenFxStartup::Ready(session)) => session.idle_reuse_sequence() == Some(0),
            None => false,
        }
    }

    fn settled_frame_stop_reuse_sequence(&self) -> Option<u64> {
        let OpenFxStartup::Ready(session) = self.startup.as_ref()? else {
            return None;
        };
        session.settled_frame_stop_reuse_sequence()
    }

    fn supports_deferred_retirement(&self) -> bool {
        // The native instance runs on the child main thread. The parent owns
        // only the serialized transport, shared mappings and process handle.
        true
    }

    fn allows_resize_retirement(&self) -> bool {
        self.gui_presence.is_none() && matches!(self.idle_reuse_sequence(), Some(1..))
    }

    fn stopped_retirement_backing(&self, reason: EffectProcessorStopReason) -> Option<usize> {
        let OpenFxStartup::Ready(session) = self.startup.as_ref()? else {
            return None;
        };
        session.stopped_retirement_backing(reason)
    }

    fn settle_stopped_invocation(&mut self) {
        if let Some(OpenFxStartup::Ready(session)) = self.startup.as_mut() {
            session.settle_stopped_invocation();
        }
    }

    fn query_image_layout(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<mondrian_effects::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        params: &serde_json::Value,
        _frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectFloatImageLayout,
            Option<mondrian_effects::EffectProcessorFeedback>,
        ),
        mondrian_effects::EffectProcessorInvocationError,
    > {
        control.check()?;
        let parameters = self.read_parameters(params, resources)?;
        self.begin_action(control, resources)?;
        let mut memory_refusal = None;
        let result = {
            let deadline = control.deadline();
            let gui = self.gui_admission(control);
            let scratch = self.image_scratch.start_action(resources.reusable_backing_limit());
            let reclaim = scratch.clone();
            resources.set_reusable_backing_reclaimer(move || reclaim.release_idle_active());
            let session = Self::ready_session(&mut self.startup);
            let active_device_backing = session.retained_device_bytes();
            let active_suite_backing = session.retained_suite_memory_bytes();
            let mut owner = input_owner::ProcessorRenderOwner {
                first_input_at: None,
                control,
                resources,
                memory_refusal: &mut memory_refusal,
                input_layout: &self.input_layout,
                frame_extent: mondrian_effects::EffectFrameExtent::new(
                    request.width,
                    request.height,
                ),
                format: request.format,
                sampling,
                author_frame_rate: parameters.author_frame_rate,
                exact_render_time: parameters.exact_render_time(),
                image_scratch: scratch,
                settled_curve_grant: 0,
                active_device_backing,
                active_suite_backing,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                opencl_output: None,
            };
            Self::ready_session(&mut self.startup).query_image_layout_with_owner(
                &parameters.timing,
                &parameters.values,
                input,
                sampling,
                parameters.input_ranges.as_deref(),
                deadline,
                gui,
                &mut owner,
            )
        };
        let (layout, feedback) = self.complete_host_call(result, memory_refusal, control)?;
        let support = Self::output_support(layout.domain(), request.height)?;
        let layout = mondrian_effects::EffectFloatImageLayout::new(
            layout.raster(),
            layout.format(),
            layout.domain().sampling(),
        )
        .map_err(|error| MondrianError::WorkflowStepFailed {
            step_id: "openfx_image_layout".into(),
            reason: error.to_string(),
        })?;
        let layout =
            layout
                .with_support(support)
                .map_err(|error| MondrianError::WorkflowStepFailed {
                    step_id: "openfx_image_support".into(),
                    reason: error.to_string(),
                })?;
        Ok((layout, feedback))
    }

    fn produce_image(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<mondrian_effects::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        coverage: mondrian_effects::EffectProcessorInputRegion,
        params: &serde_json::Value,
        _frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectFloatImageOutput,
            Option<mondrian_effects::EffectProcessorFeedback>,
        ),
        mondrian_effects::EffectProcessorInvocationError,
    > {
        match self.produce_image_delivery(
            request, input, sampling, coverage, None, params, control, resources,
        )? {
            (mondrian_effects::EffectGpuFrontierOutput::Cpu(image), feedback) => {
                Ok((image, feedback))
            }
            (mondrian_effects::EffectGpuFrontierOutput::Device(_), _) => {
                Err(MondrianError::WorkflowStepFailed {
                    step_id: "openfx_image_output".into(),
                    reason: "ordinary image invocation returned a device resource".into(),
                }
                .into())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn produce_gpu_frontier(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<mondrian_effects::EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        target: mondrian_effects::EffectGpuFrontierRequest,
        params: &serde_json::Value,
        _frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectGpuFrontierOutput,
            Option<mondrian_effects::EffectProcessorFeedback>,
        ),
        mondrian_effects::EffectProcessorInvocationError,
    > {
        self.produce_image_delivery(
            request,
            input,
            sampling,
            mondrian_effects::EffectProcessorInputRegion::FullFrame,
            Some(target),
            params,
            control,
            resources,
        )
    }

    fn gui_action_storage_bytes(&self) -> usize {
        if self
            .gui_presence
            .as_ref()
            .is_none_or(|presence| presence.upgrade().is_some_and(|presence| presence.is_open()))
        {
            return 0;
        }
        // One decoded snapshot plus its returned/bank-bound inline carriers.
        // Weak view lifetime does not own a second native instance or raster.
        mondrian_effects::EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
            .saturating_add(std::mem::size_of::<
                mondrian_effects::EffectProcessorGuiActionFeedback,
            >())
            .saturating_add(std::mem::size_of::<
                mondrian_effects::EffectProcessorGuiActionReceipt,
            >())
    }

    fn reconcile_gui(
        &mut self,
        remaining_working_bytes: usize,
    ) -> mondrian_core::Result<Option<mondrian_effects::EffectProcessorGuiActionFeedback>> {
        if self
            .gui_presence
            .as_ref()
            .is_some_and(|presence| presence.upgrade().is_none_or(|presence| !presence.is_open()))
        {
            let presence = self.gui_presence.take();
            let feedback = Self::ready_session(&mut self.startup)
                .close_gui(Some(remaining_working_bytes))
                .map_err(|error| MondrianError::WorkflowStepFailed {
                    step_id: "openfx_gui_lifecycle".to_owned(),
                    reason: error.to_string(),
                })?;
            if let (Some(presence), Some((action_serial, feedback))) = (presence, feedback) {
                return Ok(Some(mondrian_effects::EffectProcessorGuiActionFeedback {
                    action_serial,
                    feedback,
                    presence,
                }));
            }
        }
        Ok(None)
    }

    fn process(
        &mut self,
        frame: &mut mondrian_effects::EffectFloatFrame,
        params: &serde_json::Value,
        _frame_seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        Option<mondrian_effects::EffectProcessorFeedback>,
        mondrian_effects::EffectProcessorInvocationError,
    > {
        control.check()?;
        let parameters = self.read_parameters(params, resources)?;
        self.begin_action(control, resources)?;
        // The executor already owns an atomic typed staging frame. Native IPC
        // borrows it directly, with no extra input raster or alpha sidecar.
        let mut memory_refusal = None;
        let result = {
            let deadline = control.deadline();
            let gui = self.gui_admission(control);
            let scratch = self.image_scratch.start_action(resources.reusable_backing_limit());
            let reclaim = scratch.clone();
            resources.set_reusable_backing_reclaimer(move || reclaim.release_idle_active());
            let session = Self::ready_session(&mut self.startup);
            let active_device_backing = session.retained_device_bytes();
            let active_suite_backing = session.retained_suite_memory_bytes();
            let mut owner = input_owner::ProcessorRenderOwner {
                first_input_at: None,
                control,
                resources,
                memory_refusal: &mut memory_refusal,
                input_layout: &self.input_layout,
                frame_extent: frame.extent(),
                format: frame.format(),
                sampling: frame.sampling(),
                author_frame_rate: parameters.author_frame_rate,
                exact_render_time: parameters.exact_render_time(),
                image_scratch: scratch,
                settled_curve_grant: 0,
                active_device_backing,
                active_suite_backing,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                opencl_output: None,
            };
            let session = Self::ready_session(&mut self.startup);
            let result = match self.context {
                OpenFxContext::Filter | OpenFxContext::Retimer => session.render_with_owner(
                    &parameters.timing,
                    &parameters.values,
                    frame,
                    &[],
                    deadline,
                    gui,
                    &mut owner,
                ),
                OpenFxContext::Generator => session.generate_with_owner(
                    &parameters.timing,
                    frame.sampling(),
                    &parameters.values,
                    deadline,
                    gui,
                    &mut owner,
                ),
                OpenFxContext::Transition | OpenFxContext::General => session
                    .render_named_with_owner(
                        &parameters.timing,
                        frame.sampling(),
                        &parameters.values,
                        parameters.input_ranges.as_deref().ok_or_else(|| {
                            mondrian_effects::EffectProcessorInvocationError::InputFailed(Box::new(
                                mondrian_effects::EffectExecutionError::InputUnavailable {
                                    reason:
                                        "compiled named processor has no original per-input ranges"
                                            .into(),
                                },
                            ))
                        })?,
                        deadline,
                        gui,
                        &mut owner,
                    ),
            };
            self.last_input_work =
                owner.first_input_at.filter(|_| result.is_ok()).map(|start| start.elapsed());
            result
        };
        let (output, feedback) = self.complete_host_call(result, memory_refusal, control)?;
        *frame = output;
        Ok(feedback)
    }
}

/// Describe and register one installed OpenFX Filter for Clip insertion.
///
/// The selected binary remains external to the project and is verified by its
/// full SHA-256 on each supervised render. A changed binary must be explicitly
/// selected and described again before it can replace this definition.
pub fn register_selected_openfx_filter(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    let definition = prepare_selected_openfx_filter(
        helper_executable,
        inspection,
        plugin_identifier,
        &mut || Ok(()),
    )
    .definition?;
    let effect_type = effect_type_for_filter(inspection, plugin_identifier)?;
    register_effect_definition(definition)?;
    Ok(effect_type)
}

/// Register an explicitly selected CPU Generator for the existing Effects graph.
pub fn register_selected_openfx_generator(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    let definition = prepare_selected_openfx_effect(
        helper_executable,
        inspection,
        plugin_identifier,
        OpenFxContext::Generator,
        &mut || Ok(()),
    )
    .definition?;
    let effect_type = effect_type_for_generator(inspection, plugin_identifier)?;
    register_effect_definition(definition)?;
    Ok(effect_type)
}

/// Register an explicitly selected exported version in the existing registry.
pub fn register_selected_openfx_version(
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    context: OpenFxContext,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    let observed = observe_selected_openfx_with_checkpoint(
        helper,
        inspection,
        plugin,
        context,
        &mut || Ok(()),
    );
    let definition =
        prepare_observed_openfx_effect(helper, inspection, &plugin.identifier, context, observed)
            .definition?;
    // General input intent is supplied separately during program preparation.
    // An Output-only description retains its existing fixed NoImage path.
    let kind = if context == OpenFxContext::General {
        EffectType::External(definition.key().to_owned())
    } else {
        effect_type_for_plugin(inspection, plugin, context)?
    };
    register_effect_definition(definition)?;
    Ok(kind)
}

/// Register an exact native Transition in the original definition registry.
/// This returns its real definition key; Timeline/Catalog insertion still
/// requires the Sequence-owned endpoint compiler rather than a Clip EffectType.
pub fn register_selected_openfx_transition(
    helper: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
) -> Result<String, OpenFxEffectRegistrationError> {
    let key = definition_key_for_plugin(inspection, plugin, OpenFxContext::Transition)?;
    let observed = observe_selected_openfx_with_checkpoint(
        helper,
        inspection,
        plugin,
        OpenFxContext::Transition,
        &mut || Ok(()),
    )?;
    let definition = build_definition_for_key(
        helper,
        inspection,
        plugin,
        observed.outcome?,
        &key,
        OpenFxContext::Transition,
    )?;
    register_effect_definition(definition)?;
    Ok(key)
}

/// Cold preparation facts; notices never enter a definition or its cache.
pub(crate) struct PreparedOpenFxEffect {
    pub definition: Result<EffectDefinition, OpenFxEffectRegistrationError>,
    pub notices: Option<OpenFxDescribeNotices>,
}

/// Prepare an immutable definition. Only the live catalog owner's poll commits it.
pub(crate) fn prepare_selected_openfx_filter(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> PreparedOpenFxEffect {
    prepare_selected_openfx_effect(
        helper_executable,
        inspection,
        plugin_identifier,
        OpenFxContext::Filter,
        checkpoint,
    )
}

/// Prepare exactly the selected context. A failure never switches contexts.
pub(crate) fn prepare_selected_openfx_effect(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
    context: OpenFxContext,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> PreparedOpenFxEffect {
    let observed = observe_openfx_with_checkpoint(
        helper_executable,
        inspection,
        plugin_identifier,
        context,
        checkpoint,
    );
    let mut prepared = prepare_observed_openfx_effect(
        helper_executable,
        inspection,
        plugin_identifier,
        context,
        observed,
    );
    if prepared.definition.is_ok()
        && let Err(error) = checkpoint()
    {
        prepared.definition = Err(error.into());
    }
    prepared
}

/// Lower already observed metadata through the same schema/definition builder.
/// This never loads native code or publishes an Effect definition.
pub(crate) fn prepare_observed_openfx_effect(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
    context: OpenFxContext,
    observed: Result<OpenFxDescriptionObservation, OpenFxHostError>,
) -> PreparedOpenFxEffect {
    let observed = match observed {
        Ok(observed) => observed,
        Err(error) => return PreparedOpenFxEffect { definition: Err(error.into()), notices: None },
    };
    let definition = (|| {
        let plugin = &observed.notices.requested_plugin;
        if plugin.identifier != plugin_identifier {
            return Err(OpenFxEffectRegistrationError::Schema(
                "observed plugin identity differs from selection".into(),
            ));
        }
        let description = observed.outcome?;
        // Catalogs publish Definitions, including Sequence-owned Transitions.
        // Only Clip authoring may lower a selection to a Clip EffectType.
        let key = definition_key_for_plugin(inspection, plugin, context)?;
        build_definition_for_key(
            helper_executable,
            inspection,
            plugin,
            description,
            &key,
            context,
        )
    })();
    PreparedOpenFxEffect { definition, notices: Some(observed.notices) }
}

#[cfg(test)]
fn build_definition(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    description: OpenFxFilterDescription,
    effect_type: &EffectType,
) -> Result<EffectDefinition, OpenFxEffectRegistrationError> {
    let plugin = inspection
        .unique_plugin(&description.identifier)
        .map_err(OpenFxHostError::from)?;
    build_definition_in_context(
        helper_executable,
        inspection,
        plugin,
        description,
        effect_type,
        OpenFxContext::Filter,
    )
}

#[cfg(test)]
fn build_definition_in_context(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    description: OpenFxFilterDescription,
    effect_type: &EffectType,
    context: OpenFxContext,
) -> Result<EffectDefinition, OpenFxEffectRegistrationError> {
    if context == OpenFxContext::Transition {
        return Err(OpenFxEffectRegistrationError::Schema(
            "Transition requires its Sequence-owned definition compiler, not a Clip EffectNode"
                .into(),
        ));
    }
    build_definition_for_key(
        helper_executable,
        inspection,
        plugin,
        description,
        &effect_type.key(),
        context,
    )
}

fn build_definition_for_key(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    description: OpenFxFilterDescription,
    definition_key: &str,
    context: OpenFxContext,
) -> Result<EffectDefinition, OpenFxEffectRegistrationError> {
    inspection.require_plugin(plugin).map_err(OpenFxHostError::from)?;
    if plugin.identifier != description.identifier {
        return Err(OpenFxEffectRegistrationError::Schema(
            "description identity differs from selection".into(),
        ));
    }
    if context == OpenFxContext::Transition {
        transition::validate_description(&description)?;
    }
    let input_layout = if context == OpenFxContext::General {
        if general::requires_input_selection(&description)? {
            None
        } else {
            Some(crate::openfx_host::OpenFxInputLayout::named(
                &description,
                Vec::new(),
            )?)
        }
    } else {
        Some(crate::openfx_host::OpenFxInputLayout::for_context(context)?)
    };
    let mut properties = PropertyBag::default();
    let retimer = (context == OpenFxContext::Retimer)
        .then(|| retimer::Controls::define(&description, &mut properties))
        .transpose()?;
    let mut bound = Vec::with_capacity(description.parameters.len());
    let mut templates = Vec::new();
    let mut has_project_defaults = false;
    for (index, parameter) in description.parameters.iter().enumerate() {
        if (retimer.is_some() && parameter.name == retimer::SOURCE_TIME)
            || (context == OpenFxContext::Transition
                && parameter.name == crate::openfx_host::OPENFX_TRANSITION_PROGRESS)
        {
            // This pseudo-parameter is supplied by the host controls below.
            // Never publish it as an editable plugin parameter or feedback target.
            continue;
        }
        if matches!(parameter.default_value, OpenFxParameterValue::String(_)) {
            match parameter.string_mode {
                // Labels belong to the native instance. Its descriptor seeds
                // the value and the plugin can update it in permitted actions.
                Some(OpenFxStringMode::Label) => continue,
                Some(
                    OpenFxStringMode::SingleLine
                    | OpenFxStringMode::MultiLine
                    | OpenFxStringMode::FilePath { .. }
                    | OpenFxStringMode::DirectoryPath { .. },
                ) => {}
                _ => {
                    return Err(OpenFxEffectRegistrationError::Schema(format!(
                        "parameter '{}' requires a supported String authoring contract",
                        parameter.name
                    )));
                }
            }
        }
        let project_default = parameter.spatial_defaults
            == Some(crate::openfx_host::OpenFxSpatialDefaults::Normalised);
        if project_default
            && !matches!(
                (
                    parameter.double_type.and_then(OpenFxDoubleType::spatial_axes),
                    &parameter.default_value
                ),
                (Some([_]), OpenFxParameterValue::Double(_))
                    | (Some([_, _]), OpenFxParameterValue::Double2(_))
            )
        {
            return Err(OpenFxEffectRegistrationError::Schema(
                "Normalised default requires a matching spatial Double".into(),
            ));
        }
        has_project_defaults |= project_default;
        // A hidden persistent value is still part of the saved OFX parameter set.
        let has_author_property = !parameter.secret || parameter.persistent;
        let parameter_id = if has_author_property {
            let mut identity = description.identifier.as_bytes().to_vec();
            identity.push(0);
            identity.extend_from_slice(parameter.name.as_bytes());
            let id = ParameterId::new(stable_key("openfx.param.", &identity))
                .map_err(|e| OpenFxEffectRegistrationError::Schema(e.to_string()))?;
            if project_default {
                templates.push((index, parameter.clone(), id.clone()));
            } else {
                properties.define(author_parameter_descriptor(
                    parameter,
                    index,
                    id.clone(),
                    parameter.default_value.clone(),
                )?);
            }
            Some(id)
        } else {
            None
        };
        bound.push(BoundParameter {
            name: parameter.name.clone(),
            parameter_id,
            default_value: parameter_storage_default(parameter, parameter.default_value.clone())?,
            native_project_default: project_default && !has_author_property,
        });
    }

    let inspector_layout = inspector_layout(&description, &bound);
    let timeline_marker_parameters = description
        .parameters
        .iter()
        .zip(&bound)
        .filter(|(parameter, bound)| {
            parameter.double_type == Some(OpenFxDoubleType::AbsoluteTime)
                && bound.parameter_id.is_some()
        })
        .map(|(parameter, _)| {
            (
                openfx_parameter_path(&parameter.name),
                parameter.show_time_marker,
            )
        })
        .collect();
    let params_key = definition_key.to_owned();
    let parameters = Arc::new(bound);
    let transition_parameters = parameters.clone();
    let params_builder =
        move |effect: &mondrian_effects::EffectNode,
              evaluation: mondrian_effects::EffectEvalContext| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: params_key.clone(),
                effect_id: effect.id,
                reason,
            };
            let frame_context = evaluation
                .frame_context
                .ok_or_else(|| invalid("OpenFX requires a sequence frame context".to_owned()))?;
            let (first, last) =
                frame_context.available_frames().map_err(|error| invalid(error.to_string()))?;
            let timing = OpenFxRenderTiming {
                frame: frame_context.frame_coordinate(evaluation.time),
                frame_rate: frame_context.frame_rate().to_f64(),
                first_frame: first as f64,
                last_frame: last as f64,
            };
            let mut values = BTreeMap::new();
            if let Some(retimer) = &retimer {
                values.insert(
                    retimer::SOURCE_TIME.to_owned(),
                    retimer
                        .binding(effect, evaluation.time, frame_context.frame_rate())
                        .map_err(invalid)?,
                );
            }
            let lowered = parameters::lower(
                &parameters,
                &effect.properties,
                evaluation.time,
                frame_context,
                invalid,
            )?;
            values.extend(lowered.values);
            Ok(OpenFxGraphParameters {
                author_frame_rate: frame_context.frame_rate(),
                author_time: Some(evaluation.time),
                timing,
                values,
                binary_parameters: lowered.binary,
                input_ranges: if context == OpenFxContext::General {
                    Some(Box::new([]))
                } else {
                    None
                },
            })
        };

    // Native sampling semantics changed; invalidate old execution identities
    // without changing authored Effect keys or any unrelated graph identity.
    let backend = description.backend;
    if !backend.supports_profile(
        context,
        description.frame_order == OpenFxFrameOrder::Required,
    ) {
        return Err(OpenFxEffectRegistrationError::Schema(
            "OpenFX device buffers require a supported Filter profile without required frame order"
                .into(),
        ));
    }
    let backend_suffix = match backend {
        OpenFxRenderBackend::Cpu => "",
        OpenFxRenderBackend::MetalBuffers => ":metal",
        OpenFxRenderBackend::OpenClBuffers => ":opencl",
    };
    let version = format!(
        "ofx-exact-version-v2:{}.{}:{}{}",
        plugin.version_major,
        plugin.version_minor,
        inspection.binary_sha256(),
        backend_suffix
    );
    let (state_model, resource_lifetime) = if description.frame_order == OpenFxFrameOrder::Required
    {
        (
            EffectStateModel::StatefulSequential,
            EffectResourceLifetime::ContinuitySession,
        )
    } else {
        (EffectStateModel::Stateless, EffectResourceLifetime::Frame)
    };
    let mut definition = EffectDefinition::new(
        definition_key,
        match context {
            OpenFxContext::Filter => description.label.clone(),
            OpenFxContext::Generator => format!("{} (Generator)", description.label),
            OpenFxContext::Retimer => format!("{} (Retimer)", description.label),
            OpenFxContext::Transition => format!("{} (Transition)", description.label),
            OpenFxContext::General => format!("{} (General)", description.label),
        },
        properties,
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_category(vec!["插件".to_owned(), "OpenFX".to_owned()])
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        state_model,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_extension_contract(EffectExtensionContract::new(version))
    .with_inspector_layout(inspector_layout)
    .with_timeline_marker_parameters(timeline_marker_parameters)
    .with_buttons(
        description
            .buttons
            .iter()
            .filter(|button| !button.secret)
            .map(|button| mondrian_effects::effect::EffectButtonDescription {
                name: button.name.clone(),
                label: button.label.clone(),
                enabled: button.enabled,
            })
            .collect(),
    );
    definition = if let Some(input_layout) = input_layout {
        // The GPU frontier exposes only the current image. CPU delivery
        // independently pins every current and historical Source loan.
        let current_source_only = input_layout.has_source()
            && description
                .clips
                .iter()
                .any(|clip| clip.name == "Source" && !clip.temporal_access);
        let processor = Arc::new(OpenFxProcessorFactory {
            helper: helper_executable.to_path_buf(),
            inspection: inspection.clone(),
            plugin: plugin.clone(),
            context,
            input_layout,
            frame_order: description.frame_order,
            instance_policy: description.instance_policy,
            backend,
            parameter_bytes_support: parameter_bytes_support(&description),
            current_source_only,
        });
        if context == OpenFxContext::Transition {
            // The prepared visual cache retains this immutable native selection and
            // parameter template. The native bank separately charges live instances.
            let retained_bytes = serde_json::to_vec(&(
                helper_executable,
                &inspection.binary_path,
                inspection.binary_sha256(),
                &inspection.plugins,
                plugin,
                transition_parameters.as_ref(),
            ))
            // An unrepresentable estimate disables cache residency; it must not
            // introduce a new schema/path restriction on an otherwise legal class.
            .map_or(usize::MAX, |bytes| bytes.len().saturating_mul(4))
            .saturating_add(std::mem::size_of::<OpenFxProcessorFactory>())
            .saturating_add(
                transition_parameters
                    .capacity()
                    .saturating_mul(std::mem::size_of::<BoundParameter>()),
            );
            definition.with_video_transition_processor_factory(
                Arc::new(move |author, frame| {
                    transition::parameters(author, frame, &transition_parameters)
                }),
                processor,
                retained_bytes,
            )
        } else {
            definition.with_custom_float_processor_factory(
                Arc::new(move |effect, evaluation| {
                    general::serialize_parameters(effect, params_builder(effect, evaluation)?)
                }),
                None,
                EffectCachePolicy::Uncacheable,
                processor,
            )
        }
    } else {
        general::with_input_selection(
            definition,
            helper_executable,
            inspection,
            plugin,
            description,
            transition_parameters,
            params_builder,
        )
    };
    if has_project_defaults {
        let retained_bytes = serde_json::to_vec(&templates)
            .map_err(|e| OpenFxEffectRegistrationError::Schema(e.to_string()))?
            .len()
            .max(templates.len().saturating_mul(512));
        let key = definition_key.to_owned();
        definition = definition.with_project_properties(
            Arc::new(move |geometry, properties| {
                for (index, parameter, id) in &templates {
                    let invalid = |error: OpenFxEffectRegistrationError| {
                        EffectDefinitionError::InvalidProjectProperties {
                            effect_key: key.clone(),
                            reason: error.to_string(),
                        }
                    };
                    let value = project_parameter_default(parameter, geometry).map_err(invalid)?;
                    let descriptor =
                        author_parameter_descriptor(parameter, *index, id.clone(), value)
                            .map_err(invalid)?;
                    if properties.property(&descriptor.path).is_some() {
                        return Err(EffectDefinitionError::InvalidProjectProperties {
                            effect_key: key.clone(),
                            reason: format!(
                                "contextual property `{}` collides with the literal base",
                                descriptor.path
                            ),
                        });
                    }
                    properties.define(descriptor);
                }
                Ok(())
            }),
            retained_bytes,
        );
    }
    Ok(definition)
}

fn inspector_layout(
    description: &OpenFxFilterDescription,
    parameters: &[BoundParameter],
) -> Vec<mondrian_effects::effect::EffectInspectorEntry> {
    use mondrian_effects::effect::{
        EffectInspectorEntry, EffectInspectorGroup, EffectInspectorItem,
    };

    if description.group_layout.is_empty() {
        return Vec::new();
    }
    let parameter_ids: BTreeMap<_, _> = parameters
        .iter()
        .filter_map(|parameter| Some((parameter.name.as_str(), parameter.parameter_id.as_ref()?)))
        .collect();
    let buttons: std::collections::BTreeSet<_> =
        description.buttons.iter().map(|button| button.name.as_str()).collect();
    crate::openfx_host::openfx_group_preorder(&description.group_layout)
        .into_iter()
        .filter_map(|(entry, depth)| {
            let item = if let Some(group) = &entry.group {
                EffectInspectorItem::Group(EffectInspectorGroup {
                    id: entry.name.clone(),
                    label: group.label.clone(),
                    initially_open: group.initially_open,
                    secret: group.secret,
                    enabled: group.enabled,
                })
            } else if let Some(id) = parameter_ids.get(entry.name.as_str()) {
                EffectInspectorItem::Parameter((*id).clone())
            } else if buttons.contains(entry.name.as_str()) {
                EffectInspectorItem::Button(entry.name.clone())
            } else {
                return None;
            };
            Some(EffectInspectorEntry { depth, item })
        })
        .collect()
}

fn author_property_value(
    value: OpenFxParameterValue,
    string_mode: Option<OpenFxStringMode>,
) -> PropertyValue {
    match value {
        OpenFxParameterValue::Double(value) => PropertyValue::Double(value),
        OpenFxParameterValue::Double2(value) => PropertyValue::DoubleVec2(value),
        OpenFxParameterValue::Double3(value) => PropertyValue::DoubleVec3(value),
        OpenFxParameterValue::Rgb(value) => PropertyValue::DoubleRgb(value),
        OpenFxParameterValue::Rgba(value) => PropertyValue::DoubleColor(value),
        OpenFxParameterValue::Integer2(value) => PropertyValue::IntVec2(value),
        OpenFxParameterValue::Integer3(value) => PropertyValue::IntVec3(value),

        OpenFxParameterValue::Boolean(value) => PropertyValue::Bool(value),
        OpenFxParameterValue::Integer(value) => PropertyValue::Int(i64::from(value)),
        OpenFxParameterValue::Choice(value) => PropertyValue::Enum(value.to_string()),
        OpenFxParameterValue::StrChoice(key) => PropertyValue::Enum(key),
        OpenFxParameterValue::Custom(text) => PropertyValue::Text(text),
        OpenFxParameterValue::Bytes(data) => PropertyValue::Bytes(data),
        OpenFxParameterValue::ParametricCurves(curves) => PropertyValue::ParametricCurves(curves),
        OpenFxParameterValue::String(text) => match string_mode {
            Some(OpenFxStringMode::FilePath { .. } | OpenFxStringMode::DirectoryPath { .. }) => {
                external_resource_parameter(text)
            }
            _ => PropertyValue::Text(text),
        },
    }
}

fn external_resource_parameter(text: String) -> PropertyValue {
    PropertyValue::Resource(if text.is_empty() {
        ParameterResourceReference::Unbound
    } else {
        ParameterResourceReference::ExternalFile { path: PathBuf::from(text).into() }
    })
}

// A legacy Custom key is an opaque encoded string. Its native ABI remains
// a string, while the project and compiler use the shared opaque key storage.
fn parameter_storage_default(
    parameter: &crate::openfx_host::OpenFxParameterDescription,
    value: OpenFxParameterValue,
) -> Result<OpenFxParameterValue, OpenFxEffectRegistrationError> {
    match value {
        OpenFxParameterValue::Custom(text) if parameter.can_animate => {
            mondrian_core::ParameterBytes::new(text.into_bytes())
                .map(OpenFxParameterValue::Bytes)
                .map_err(|error| OpenFxEffectRegistrationError::Schema(error.to_string()))
        }
        value => Ok(value),
    }
}

fn author_parameter_descriptor(
    parameter: &crate::openfx_host::OpenFxParameterDescription,
    index: usize,
    parameter_id: ParameterId,
    default_value: OpenFxParameterValue,
) -> Result<PropertyDescriptor, OpenFxEffectRegistrationError> {
    let path = openfx_parameter_path(&parameter.name);
    let default_value = author_property_value(
        parameter_storage_default(parameter, default_value)?,
        parameter.string_mode,
    );
    let mut descriptor = PropertyDescriptor::try_new(path, &parameter.label, default_value)
        .map_err(|error| OpenFxEffectRegistrationError::Schema(error.to_string()))?
        .with_parameter_id(parameter_id.clone())
        .with_animatable(parameter.can_animate);
    if let Some(mode) = parameter.string_mode {
        descriptor = match mode {
            OpenFxStringMode::SingleLine => {
                descriptor.with_text_mode(mondrian_core::ParameterTextMode::SingleLine)
            }
            OpenFxStringMode::MultiLine => {
                descriptor.with_text_mode(mondrian_core::ParameterTextMode::MultiLine)
            }
            OpenFxStringMode::FilePath { must_exist }
            | OpenFxStringMode::DirectoryPath { must_exist } => {
                let kind = if matches!(mode, OpenFxStringMode::FilePath { .. }) {
                    ResourcePathKind::File
                } else {
                    ResourcePathKind::Directory
                };
                let selection = if must_exist {
                    ResourcePathSelection::Existing
                } else {
                    ResourcePathSelection::ExistingOrNew
                };
                descriptor.with_resource_contract(ParameterResourceContract::external_utf8_path(
                    kind,
                    selection,
                    OPENFX_MAX_STRING_BYTES,
                ))
            }
            _ => {
                return Err(OpenFxEffectRegistrationError::Schema(
                    "unsupported String authoring contract".to_owned(),
                ))
            }
        };
    }
    if matches!(
        parameter.default_value,
        OpenFxParameterValue::Choice(_) | OpenFxParameterValue::StrChoice(_)
    ) {
        descriptor = descriptor.with_enum_options(
            parameter
                .choices
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let mut choice = mondrian_core::automation::ParameterEnumOption::new(
                        &option.key,
                        &option.label,
                        format!("{parameter_id}.choice.{index}"),
                    );
                    if let Some(rank) = option.display_rank {
                        choice = choice.with_display_rank(rank);
                    }
                    choice
                })
                .collect(),
        );
    }
    use mondrian_core::automation::ParameterEnumDomain;
    match parameter.default_value {
        OpenFxParameterValue::Choice(_) => {
            descriptor.schema.enum_domain = ParameterEnumDomain::InstanceOrdinal {
                max_options: crate::openfx_host::MAX_CHOICE_OPTIONS,
            };
        }
        OpenFxParameterValue::StrChoice(_) => {
            descriptor.schema.enum_domain = ParameterEnumDomain::Instance {
                max_key_bytes: crate::openfx_host::MAX_STR_CHOICE_KEY_BYTES as u16,
            };
        }
        _ => {}
    }
    if matches!(
        parameter.default_value,
        OpenFxParameterValue::Integer(_)
            | OpenFxParameterValue::Integer2(_)
            | OpenFxParameterValue::Integer3(_)
    ) {
        descriptor.schema.allowed_interpolations = vec![
            mondrian_core::automation::ParameterInterpolation::Hold,
            mondrian_core::automation::ParameterInterpolation::Linear,
            mondrian_core::automation::ParameterInterpolation::Bezier,
        ];
    }
    let preferred = parameter.preferred_interpolation;
    if !descriptor.schema.allowed_interpolations.contains(&preferred) {
        return Err(OpenFxEffectRegistrationError::Schema(format!(
            "parameter `{}` declares unsupported default interpolation",
            parameter.name
        )));
    }
    descriptor.schema.allowed_interpolations.retain(|mode| *mode != preferred);
    descriptor.schema.allowed_interpolations.insert(0, preferred);
    descriptor.ui_metadata.display_order = Some(index as u32);
    descriptor.ui_metadata.parametric_channel_labels =
        (!parameter.parametric_channel_labels.is_empty())
            .then(|| parameter.parametric_channel_labels.clone().into());
    descriptor.ui_metadata.parametric_background = (parameter.parametric_background
        && matches!(
            parameter.default_value,
            OpenFxParameterValue::ParametricCurves(_)
        ))
    .then(|| parameter.name.clone());
    descriptor.ui_metadata.group_name = Some("OpenFX".to_owned());
    descriptor.ui_metadata.initially_disabled = !parameter.enabled;
    descriptor.ui_metadata.hidden_in_inspector =
        parameter.secret || matches!(parameter.default_value, OpenFxParameterValue::Custom(_));
    if let Some((arity, integer)) = parameter.default_value.numeric_layout() {
        if parameter.numeric_channels.len() != arity {
            return Err(OpenFxEffectRegistrationError::Schema(format!(
                "parameter `{}` has incomplete numeric component bounds",
                parameter.name
            )));
        }
        let numeric = parameter
            .numeric_channels
            .iter()
            .map(|channel| {
                let hard_range = ParameterNumericRange::new(channel.minimum, channel.maximum)?;
                let soft_range = ParameterNumericRange::new(
                    channel.display_minimum.max(channel.minimum),
                    channel.display_maximum.min(channel.maximum),
                )?;
                ParameterNumericContract::new(
                    hard_range,
                    soft_range,
                    integer.then_some(1.0),
                    ParameterInvalidValuePolicy::Reject,
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| OpenFxEffectRegistrationError::Schema(error.to_string()))?;
        use OpenFxDoubleType::{AbsoluteTime, Angle, Time};
        use OpenFxParameterValue::{Double, Double2, Double3};
        let unit = match (parameter.double_type, &parameter.default_value) {
            (Some(Angle), Double(_) | Double2(_) | Double3(_)) => ParameterUnit::Degrees,
            (Some(Time | AbsoluteTime), Double(_)) => ParameterUnit::Frames,
            (Some(Angle | Time | AbsoluteTime), _) => {
                return Err(OpenFxEffectRegistrationError::Schema(format!(
                    "OpenFX parameter `{}` has an incompatible unit and value shape",
                    parameter.name
                )));
            }
            _ => ParameterUnit::Unitless,
        };
        descriptor = descriptor.with_channel_numeric_contracts(unit, numeric);
    }
    descriptor.validate().map_err(|error| {
        OpenFxEffectRegistrationError::Schema(format!("parameter `{}`: {error}", parameter.name))
    })?;
    Ok(descriptor)
}

fn project_parameter_default(
    parameter: &crate::openfx_host::OpenFxParameterDescription,
    geometry: mondrian_effects::EffectProjectGeometry,
) -> Result<OpenFxParameterValue, OpenFxEffectRegistrationError> {
    let size = geometry.canonical_size();
    let axes = parameter.double_type.and_then(OpenFxDoubleType::spatial_axes);
    let value = match (axes, &parameter.default_value) {
        (Some([axis]), OpenFxParameterValue::Double(seed)) => {
            OpenFxParameterValue::Double(seed * size[*axis])
        }
        (Some([x, y]), OpenFxParameterValue::Double2(seed)) => {
            OpenFxParameterValue::Double2([seed[0] * size[*x], seed[1] * size[*y]])
        }
        _ => {
            return Err(OpenFxEffectRegistrationError::Schema(
                "spatial default does not match its Double interpretation".into(),
            ));
        }
    };
    if !value.valid_parameter_edit() {
        return Err(OpenFxEffectRegistrationError::Schema(
            "resolved spatial default is non-finite".into(),
        ));
    }
    Ok(value)
}

/// The two real author stores use the same OpenFX names but distinct bag keys.
#[derive(Clone, Copy)]
pub(crate) enum OpenFxParameterOwner<'a> {
    ClipEffect(&'a mondrian_core::effect_data::EffectNode),
    Transition(&'a mondrian_timeline::VideoTransition),
}

impl<'a> From<&'a mondrian_core::effect_data::EffectNode> for OpenFxParameterOwner<'a> {
    fn from(effect: &'a mondrian_core::effect_data::EffectNode) -> Self {
        Self::ClipEffect(effect)
    }
}

impl<'a> OpenFxParameterOwner<'a> {
    pub(crate) fn properties(self) -> &'a PropertyBag {
        match self {
            Self::ClipEffect(effect) => &effect.properties,
            Self::Transition(transition) => &transition.properties,
        }
    }

    fn path(self, name: &str) -> String {
        self.property_path(&openfx_parameter_path(name)).into_owned()
    }

    pub(crate) fn property_path(self, path: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::ClipEffect(effect) => {
                mondrian_core::effect_data::namespaced_effect_path(effect.id, path).into()
            }
            Self::Transition(_) => path.into(),
        }
    }

    pub(crate) fn occurrence(self) -> mondrian_effects::EffectProcessorOccurrenceId {
        match self {
            Self::ClipEffect(effect) => effect.id.into(),
            Self::Transition(transition) => transition.id.into(),
        }
    }
}

/// Resolve native callback writes against the actual authored property bag.
pub(crate) fn lower_overlay_parameter_edits<'a>(
    owner: impl Into<OpenFxParameterOwner<'a>>,
    edits: Vec<crate::openfx_host::OverlayParameterEdit>,
) -> mondrian_core::Result<Vec<mondrian_core::automation::ParameterValueWrite>> {
    use mondrian_core::automation::ParameterValueWrite;
    let owner = owner.into();

    let mut binary_total = edits
        .iter()
        .any(|edit| matches!(edit.value(), Some(OpenFxParameterValue::Bytes(_))))
        .then(|| {
            owner.properties().iter().fold(0_usize, |total, (_, property)| {
                match property.static_value() {
                    PropertyValue::Bytes(value) => total.saturating_add(value.as_slice().len()),
                    _ => total,
                }
            })
        });
    let writes = edits
        .into_iter()
        .map(|edit| {
            let crate::openfx_host::OverlayParameterChange::Value { value, key_frame: None } =
                edit.change
            else {
                return Err(native_key_authoring_error(
                    "expected a static OpenFX parameter write",
                ));
            };
            if !value.valid_parameter_edit() {
                return Err(mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "openfx_viewer_parameter_edit".into(),
                    reason: format!("invalid Viewer parameter value for {}", edit.name),
                });
            }
            let path = owner.path(&edit.name);
            let property = owner
                .properties()
                .property(&path)
                .filter(|property| {
                    !property.is_enabled()
                        && !property.is_animated()
                        && (!matches!(value, OpenFxParameterValue::Custom(_))
                            || (property.descriptor.ui_metadata.hidden_in_inspector
                                && matches!(property.static_value(), PropertyValue::Text(_))))
                })
                .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "openfx_viewer_parameter_edit".into(),
                    reason: format!("no editable static OpenFX parameter {}", edit.name),
                })?;
            if let OpenFxParameterValue::Bytes(value) = &value
                && let Some(total) = &mut binary_total
            {
                let PropertyValue::Bytes(previous) = property.static_value() else {
                    return Err(MondrianError::WorkflowStepFailed {
                        step_id: "openfx_viewer_parameter_edit".into(),
                        reason: format!("{} is not a Bytes parameter", edit.name),
                    });
                };
                *total = total
                    .saturating_sub(previous.as_slice().len())
                    .saturating_add(value.as_slice().len());
            }
            let value = match value {
                OpenFxParameterValue::String(text)
                    if property.descriptor.schema.resource.is_some() =>
                {
                    external_resource_parameter(text)
                }
                value => author_property_value(value, None),
            };
            Ok(ParameterValueWrite::Value { parameter: property.address(), value })
        })
        .collect::<mondrian_core::Result<Vec<_>>>()?;
    if binary_total.is_some_and(|total| total > mondrian_core::MAX_PARAMETER_BYTES) {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "openfx_viewer_parameter_edit".into(),
            reason: "OpenFX private Bytes proposal would exceed the authored snapshot budget"
                .into(),
        });
    }
    Ok(writes)
}

/// Route native time-key proposals through the same author transaction as
/// static values and Bytes, using the action owner's clock at the commit site.
pub(crate) fn lower_native_parameter_edits<'a>(
    owner: impl Into<OpenFxParameterOwner<'a>>,
    edits: Vec<crate::openfx_host::OverlayParameterEdit>,
    binary_keys: &[crate::openfx_host::OpenFxKeyEdit],
) -> mondrian_core::Result<(
    Vec<mondrian_core::automation::ParameterValueWrite>,
    Vec<crate::openfx_host::OpenFxKeyEdit>,
)> {
    let mut values = Vec::new();
    let mut keys = binary_keys.to_vec();
    use crate::openfx_host::{OpenFxKeyEdit, OverlayParameterChange};
    for edit in edits {
        match edit.change {
            OverlayParameterChange::Value { key_frame: None, .. } => values.push(edit),
            OverlayParameterChange::Value {
                key_frame: Some(frame),
                value: OpenFxParameterValue::ParametricCurves(value),
            } => {
                keys.push(OpenFxKeyEdit::Parametric { name: edit.name, frame, value: Some(value) })
            }
            OverlayParameterChange::RemoveParametricKey { frame } => {
                keys.push(OpenFxKeyEdit::Parametric { name: edit.name, frame, value: None });
            }
            OverlayParameterChange::ReplaceParametric { base, keys: replacement } => {
                keys.push(OpenFxKeyEdit::ParametricReplace {
                    name: edit.name,
                    base,
                    keys: replacement,
                });
            }
            _ => {
                return Err(native_key_authoring_error(
                    "a timed overlay value must be Parametric",
                ))
            }
        };
    }
    Ok((lower_overlay_parameter_edits(owner, values)?, keys))
}

/// Lower explicit key writes using the same owner clock as native reads.
pub(crate) fn lower_native_key_edits<'a>(
    owner: impl Into<OpenFxParameterOwner<'a>>,
    rate: mondrian_core::Rational,
    author_time: mondrian_core::TimelineTime,
    edits: &[crate::openfx_host::OpenFxKeyEdit],
) -> mondrian_core::Result<Vec<mondrian_core::automation::PropertyMutation>> {
    use mondrian_core::automation::{
        AnimationChannelValue, InterpolationType, Keyframe, PropertyMutation,
    };
    let owner = owner.into();

    let current = author_time.to_frame_coordinate(rate)?;
    let mut mutations = Vec::with_capacity(edits.len());
    let mut targets = std::collections::BTreeSet::new();
    let mut removals = BTreeMap::<_, Vec<_>>::new();
    use crate::openfx_host::OpenFxKeyEdit;
    let to_time = |frame| {
        if frame == current {
            Ok(author_time)
        } else {
            input_owner::native_frame_time(frame, rate)
                .map_err(|error| native_key_authoring_error(error.to_string()))
        }
    };
    for edit in edits {
        let (name, parametric) = match edit {
            OpenFxKeyEdit::BytesKey { name, .. } | OpenFxKeyEdit::BytesReplace { name, .. } => {
                (name, false)
            }
            OpenFxKeyEdit::Parametric { name, .. }
            | OpenFxKeyEdit::ParametricReplace { name, .. } => (name, true),
        };
        let path = owner.path(name);
        let property = owner
            .properties()
            .property(&path)
            .filter(|property| {
                matches!(
                    (property.static_value(), parametric),
                    (PropertyValue::Bytes(_), false) | (PropertyValue::ParametricCurves(_), true)
                )
            })
            .ok_or_else(|| {
                native_key_authoring_error(format!("incompatible OpenFX key target {name}"))
            })?;
        let replacement = match edit {
            OpenFxKeyEdit::BytesReplace { base, keys, .. } => Some((
                PropertyValue::Bytes(base.clone()),
                keys.iter()
                    .map(|(frame, value)| (*frame, AnimationChannelValue::Bytes(value.clone())))
                    .collect::<Vec<_>>(),
            )),
            OpenFxKeyEdit::ParametricReplace { base, keys, .. } => Some((
                PropertyValue::ParametricCurves(base.clone()),
                keys.iter()
                    .map(|(frame, value)| {
                        (
                            *frame,
                            AnimationChannelValue::ParametricCurves(value.clone()),
                        )
                    })
                    .collect(),
            )),
            _ => None,
        };
        if let Some((base, keys)) = replacement {
            if !keys.is_empty() && !property.descriptor.schema.is_animatable {
                return Err(native_key_authoring_error(format!("{name} cannot animate")));
            }
            let old_keys = property
                .channels()
                .first()
                .map(|channel| channel.keyframes())
                .unwrap_or_default();
            let old_base = property.static_value();
            if (keys.is_empty() || property.is_enabled())
                && old_base == &base
                && old_keys.len() == keys.len()
                && old_keys.iter().zip(&keys).all(|(old, (frame, value))| {
                    old.time.to_frame_coordinate(rate).is_ok_and(|time| time == *frame)
                        && &old.value == value
                })
            {
                continue;
            }
            // A Parametric replacement can describe edits to every shape
            // without changing its timeline. Preserve identity and metadata
            // at each surviving exact native time.
            let old_frames = if parametric {
                old_keys
                    .iter()
                    .filter_map(|key| {
                        key.time.to_frame_coordinate(rate).ok().map(|frame| (frame, key))
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let mut retained = std::collections::HashSet::new();
            let mut batch = Vec::with_capacity(keys.len());
            for (frame, value) in keys {
                let existing = old_frames
                    .binary_search_by(|(previous, _)| {
                        if *previous == frame {
                            std::cmp::Ordering::Equal
                        } else {
                            previous.total_cmp(&frame)
                        }
                    })
                    .ok()
                    .map(|index| old_frames[index].1);
                let time = match existing {
                    Some(key) => key.time,
                    None => to_time(frame)?,
                };
                if time.to_frame_coordinate(rate)? != frame || !targets.insert((path.clone(), time))
                {
                    return Err(native_key_authoring_error(
                        "invalid or duplicate OpenFX replacement key time",
                    ));
                }
                let keyframe = if let Some(previous) = existing {
                    retained.insert(previous.id);
                    Keyframe { value, ..previous.clone() }
                } else {
                    Keyframe::from_preset(time, value, InterpolationType::Hold)
                };
                batch.push(vec![keyframe]);
            }
            let removed = old_keys
                .iter()
                .filter_map(|key| (!retained.contains(&key.id)).then_some(key.id))
                .collect::<Vec<_>>();
            if !removed.is_empty() {
                removals.insert(path.clone(), removed);
            }
            // Removing the final old key can replace the static value with a
            // sample. Install the captured base after that operation.
            if old_base != &base || (!old_keys.is_empty() && retained.is_empty()) {
                mutations
                    .push(PropertyMutation::SetStaticValue { path: path.clone(), value: base });
            }
            if !batch.is_empty() {
                mutations.push(PropertyMutation::PasteCompleteKeyframes { path, keyframes: batch });
            }
            continue;
        }

        let (frame, proposal) = match edit {
            OpenFxKeyEdit::BytesKey { frame, value, .. } => {
                (*frame, value.clone().map(PropertyValue::Bytes))
            }
            OpenFxKeyEdit::Parametric { frame, value, .. } => {
                (*frame, value.clone().map(PropertyValue::ParametricCurves))
            }
            OpenFxKeyEdit::BytesReplace { .. } | OpenFxKeyEdit::ParametricReplace { .. } => {
                unreachable!()
            }
        };
        if !property.descriptor.schema.is_animatable {
            return Err(native_key_authoring_error(format!("{name} cannot animate")));
        }
        let existing = property.channels()[0]
            .keyframes()
            .iter()
            .find(|key| key.time.to_frame_coordinate(rate).is_ok_and(|time| time == frame));
        let time = match existing {
            Some(key) => key.time,
            None => to_time(frame)?,
        };
        if time.to_frame_coordinate(rate)? != frame || !targets.insert((path.clone(), time)) {
            return Err(native_key_authoring_error(
                "invalid or duplicate OpenFX key time",
            ));
        }
        let Some(value) = proposal else {
            let key = existing
                .ok_or_else(|| native_key_authoring_error("OpenFX removal lost its exact key"))?;
            removals.entry(path).or_default().push(key.id);
            continue;
        };
        let keyframe = if let Some(key) = existing {
            if property.is_enabled()
                && property.keyframe_at(time).is_some_and(|current| current.value == value)
            {
                continue;
            }
            Keyframe {
                id: key.id,
                time,
                value,
                interp_in: key.interp_in,
                interp_out: key.interp_out,
                temporal_flags: key.temporal_flags,
            }
        } else {
            // Equal to the held value still creates a key at an explicit time.
            Keyframe::from_preset(time, value, InterpolationType::Hold)
        };
        mutations.push(PropertyMutation::SetKeyframe { path, keyframe });
    }
    // Bulk removal preserves the action frame's held value if the final
    // key disappears. Install explicit sets on top of that base in one edit.
    let mut result = Vec::with_capacity(removals.len() + mutations.len());
    result.extend(removals.into_iter().map(|(path, keyframe_ids)| {
        PropertyMutation::RemoveKeyframes { path, keyframe_ids, retain_time: author_time }
    }));
    result.extend(mutations);
    Ok(result)
}

fn native_key_authoring_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "openfx_native_parameter_key_edit".into(),
        reason: reason.into(),
    }
}

/// Admit the complete candidate before the project publishes any key in it.
pub(crate) fn validate_authored_bytes(
    properties: &PropertyBag,
    rate: mondrian_core::Rational,
) -> mondrian_core::Result<()> {
    let mut total = 0_usize;
    let mut key_count = 0_usize;
    for (_, property) in properties.iter() {
        let PropertyValue::Bytes(value) = property.static_value() else {
            continue;
        };
        if property.is_enabled() && property.is_animated() {
            let mut previous = f64::NEG_INFINITY;
            for key in property.channels()[0].keyframes() {
                let coordinate = key.time.to_frame_coordinate(rate)?;
                if coordinate <= previous {
                    return Err(bytes_authoring_error(
                        "OpenFX Bytes keys collapse on the native frame grid",
                    ));
                }
                previous = coordinate;
                let mondrian_core::automation::AnimationChannelValue::Bytes(payload) = &key.value
                else {
                    return Err(bytes_authoring_error(
                        "OpenFX Bytes curve contains a non-binary key",
                    ));
                };
                total = total.saturating_add(payload.as_slice().len());
                key_count = key_count.saturating_add(1);
            }
        } else {
            total = total.saturating_add(value.as_slice().len());
        }
    }
    if total > mondrian_core::MAX_PARAMETER_BYTES
        || key_count > crate::openfx_host::MAX_OPENFX_BYTES_KEYS
    {
        return Err(bytes_authoring_error(
            "OpenFX Bytes snapshot exceeds its aggregate budget",
        ));
    }
    Ok(())
}

fn bytes_authoring_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "openfx_bytes_key_edit".into(),
        reason: reason.into(),
    }
}

pub(crate) fn openfx_parameter_path(name: &str) -> String {
    stable_key("openfx.control.", name.as_bytes())
}

fn stable_key(prefix: &str, bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("{prefix}{digest:x}")
}

fn effect_type_for_filter(
    inspection: &OpenFxBinaryInspection,
    identifier: &str,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    let plugin = inspection.unique_plugin(identifier).map_err(OpenFxHostError::from)?;
    effect_type_for_plugin(inspection, plugin, OpenFxContext::Filter)
}

fn effect_type_for_generator(
    inspection: &OpenFxBinaryInspection,
    identifier: &str,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    let plugin = inspection.unique_plugin(identifier).map_err(OpenFxHostError::from)?;
    effect_type_for_plugin(inspection, plugin, OpenFxContext::Generator)
}

fn effect_type_for_plugin(
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    context: OpenFxContext,
) -> Result<EffectType, OpenFxEffectRegistrationError> {
    if context == OpenFxContext::Transition {
        return Err(OpenFxEffectRegistrationError::Schema(
            "a Sequence-owned Transition has no Clip effect type".into(),
        ));
    }
    if context == OpenFxContext::General {
        return Err(OpenFxEffectRegistrationError::Schema(
            "General Clip types require a description-validated source layout, not inferred inputs"
                .into(),
        ));
    }
    definition_key_for_plugin(inspection, plugin, context).map(EffectType::External)
}

/// Exact selected Definition identity for either a Clip Effect or a Sequence
/// Transition. This is metadata only; it neither publishes nor loads a plugin.
pub(crate) fn definition_key_for_plugin(
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    context: OpenFxContext,
) -> Result<String, OpenFxEffectRegistrationError> {
    inspection.require_plugin(plugin).map_err(OpenFxHostError::from)?;
    let (prefix, identity) = match context {
        OpenFxContext::General => (
            "openfx.general.",
            format!(
                "general\0{}\0{}.{}\0{}",
                plugin.identifier,
                plugin.version_major,
                plugin.version_minor,
                inspection.binary_sha256()
            ),
        ),
        OpenFxContext::Filter => (
            "openfx.",
            format!(
                "{}\0{}.{}\0{}",
                plugin.identifier,
                plugin.version_major,
                plugin.version_minor,
                inspection.binary_sha256()
            ),
        ),
        OpenFxContext::Generator => (
            "openfx.generator.",
            format!(
                "generator\0{}\0{}.{}\0{}",
                plugin.identifier,
                plugin.version_major,
                plugin.version_minor,
                inspection.binary_sha256()
            ),
        ),
        OpenFxContext::Retimer => (
            "openfx.retimer.",
            format!(
                "retimer\0{}\0{}.{}\0{}",
                plugin.identifier,
                plugin.version_major,
                plugin.version_minor,
                inspection.binary_sha256()
            ),
        ),
        OpenFxContext::Transition => (
            "openfx.transition.",
            format!(
                "transition\0{}\0{}.{}\0{}",
                plugin.identifier,
                plugin.version_major,
                plugin.version_minor,
                inspection.binary_sha256()
            ),
        ),
    };
    Ok(stable_key(prefix, identity.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openfx_adapter::OpenFxPluginDescriptor;
    use crate::openfx_host::OpenFxDoubleType;
    use mondrian_core::{
        Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange, WorkingColorSpace,
    };
    use mondrian_effects::{
        instantiate_effect_node, EffectFrameContext, LutPreparationCache, PreparedEffectProgram,
    };

    #[test]
    #[ignore = "requires normal Product and published Natron Invert"]
    fn published_invert_ready_owner_is_preparation_until_its_first_frame() {
        use mondrian_effects::{
            EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectValueFormat,
        };

        let material = |name| PathBuf::from(std::env::var_os(name).expect(name));
        let helper = material("MONDRIAN_OPENFX_TEST_HELPER");
        let misc = material("MONDRIAN_OPENFX_INVERT_BINARY");
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &misc).unwrap();
        let extent = EffectFrameExtent::new(2, 1);
        let format = EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let geometry = mondrian_effects::EffectProjectGeometry::new(
            extent.width(),
            extent.height(),
            SampleAspectRatio::SQUARE,
        )
        .unwrap();
        let layout =
            crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap();
        let processor = |startup| OpenFxProcessorInstance {
            last_input_work: None,
            context: OpenFxContext::Filter,
            input_layout: layout.clone(),
            startup: Some(startup),
            gui_presence: None,
            image_scratch: Default::default(),
        };
        let pending = OpenFxFilterSession::launch_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &helper,
                inspection: &inspection,
                plugin: inspection.unique_plugin("net.sf.openfx.Invert").unwrap(),
                width: extent.width(),
                height: extent.height(),
                input_format: format,
                project_geometry: geometry,
                context: OpenFxContext::Filter,
                input_layout: layout.clone(),
            },
            crate::openfx_host::OpenFxExecutionProfile {
                render_mode: OpenFxRenderMode::Independent,
                transport: OpenFxFrameTransport::Viewport,
                backend: OpenFxRenderBackend::Cpu,
                viewer_overlay: crate::openfx_host::OpenFxOverlayMode::EFFECT_SCHEMA,
                callback_workers: 1,
                parameter_bytes_support: OpenFxBytesSupport::Disabled,
                opencl_device: None,
            },
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let mut idle = processor(
            pending
                .advance(None, &mut || Err(OpenFxHostError::PreparationReplaced))
                .unwrap(),
        );
        assert!(idle.try_resume_retained());
        let Some(OpenFxStartup::Waiting(startup)) = idle.startup.as_mut() else {
            panic!("a replaced frame should leave the worker in preparation");
        };
        startup.expire_for_test();
        assert_eq!(idle.idle_reuse_sequence(), None);
        assert!(!idle.try_resume_retained());
        drop(idle);

        let session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "net.sf.openfx.Invert",
            extent.width(),
            extent.height(),
            format,
            geometry,
            &mut || Ok(()),
        )
        .unwrap();
        let mut processor = processor(OpenFxStartup::Ready(session));
        assert!(processor.try_resume_retained());
        assert_eq!(processor.idle_reuse_sequence(), Some(0));
        assert!(!processor.allows_resize_retirement());
        assert!(processor.has_pending_preparation());

        let pixels = [[0.25, 0.5, 0.75, 1.0], [0.75, 0.5, 0.25, 1.0]];
        let input = EffectFloatFrame::from_pixels(
            extent,
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.to_vec(),
        )
        .unwrap();
        let parameters = [
            ("NatronOfxParamProcessR", true),
            ("NatronOfxParamProcessG", true),
            ("NatronOfxParamProcessB", true),
            ("NatronOfxParamProcessA", false),
            ("premult", false),
        ]
        .into_iter()
        .map(|(name, value)| {
            (
                name.to_owned(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(value)),
            )
        })
        .collect();
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 1.0,
        };
        let rendered = OpenFxProcessorInstance::ready_session(&mut processor.startup)
            .render(&timing, &parameters, &input, &mut || Ok(()))
            .unwrap();
        assert_eq!(
            rendered.pixels(),
            pixels.map(|[r, g, b, a]| [1.0 - r, 1.0 - g, 1.0 - b, a])
        );
        assert!(processor.idle_reuse_sequence().is_some_and(|serial| serial > 0));
        assert!(processor.allows_resize_retirement());
        assert!(!processor.has_pending_preparation());
        OpenFxProcessorInstance::ready_session(&mut processor.startup)
            .shutdown()
            .unwrap();
    }

    #[test]
    fn every_exported_version_keeps_a_distinct_key_without_an_order_fallback() {
        let plugins: Vec<_> = [(2, 0), (3, 0), (1, 0), (1, 1)]
            .into_iter()
            .map(|(major, minor)| OpenFxPluginDescriptor {
                identifier: "test.versioned".into(),
                api_version: 1,
                version_major: major,
                version_minor: minor,
            })
            .collect();
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("must-not-load.ofx"),
            "a".repeat(64),
            plugins,
        );
        assert!(effect_type_for_filter(&inspection, "test.versioned").is_err());
        assert!(effect_type_for_generator(&inspection, "test.versioned").is_err());
        let mut keys = std::collections::BTreeSet::new();
        let contexts = [
            OpenFxContext::Filter,
            OpenFxContext::Generator,
            OpenFxContext::Retimer,
        ];
        for plugin in &inspection.plugins {
            for context in contexts {
                assert!(keys.insert(
                    effect_type_for_plugin(&inspection, plugin, context).unwrap().key().to_owned()
                ));
            }
        }
        assert_eq!(keys.len(), inspection.plugins.len() * contexts.len());
    }

    #[test]
    fn generator_context_identity_is_disjoint_and_filter_identity_is_unchanged() {
        let identifier = "test.mondrian.dual.context";
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("never-loaded.ofx"),
            "a".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.to_owned(),
                api_version: 1,
                version_major: 2,
                version_minor: 3,
            }],
        );
        let historical = format!(
            "{}\0{}.{}\0{}",
            identifier,
            2,
            3,
            inspection.binary_sha256()
        );
        let filter = effect_type_for_filter(&inspection, identifier).unwrap();
        assert_eq!(filter.key(), stable_key("openfx.", historical.as_bytes()));
        let generator = effect_type_for_generator(&inspection, identifier).unwrap();
        assert_ne!(generator, filter);
        let retimer =
            effect_type_for_plugin(&inspection, &inspection.plugins[0], OpenFxContext::Retimer)
                .unwrap();
        assert_ne!(retimer, filter);
        assert_ne!(retimer, generator);
        assert!(retimer.key().starts_with("openfx.retimer."));
        assert!(
            effect_type_for_plugin(
                &inspection,
                &inspection.plugins[0],
                OpenFxContext::Transition
            )
            .is_err(),
            "a native Transition must not acquire a Clip EffectType identity"
        );
        assert!(generator.key().starts_with("openfx.generator."));
        assert_eq!(
            generator,
            effect_type_for_generator(&inspection, identifier).unwrap()
        );
    }

    #[test]
    fn catalog_transition_preparation_retains_sequence_identity_and_host_progress() {
        use crate::openfx_host::{OpenFxNumericChannel, OpenFxParameterDescription};
        let plugin = OpenFxPluginDescriptor {
            identifier: format!(
                "test.openfx.catalog.transition.{}",
                mondrian_core::ProjectId::new()
            ),
            api_version: 1,
            version_major: 2,
            version_minor: 3,
        };
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("never-loaded-catalog-transition.ofx"),
            "d".repeat(64),
            vec![plugin.clone()],
        );
        let parameter = |name: &str, value| OpenFxParameterDescription {
            name: name.into(),
            label: name.into(),
            hint: String::new(),
            default_value: OpenFxParameterValue::Double(value),
            choices: Vec::new(),
            preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
            double_type: Some(OpenFxDoubleType::Plain),
            spatial_defaults: None,
            show_time_marker: false,
            string_mode: None,
            parametric_channel_labels: Vec::new(),
            parametric_background: false,
            numeric_channels: vec![OpenFxNumericChannel {
                minimum: -2.0,
                maximum: 2.0,
                display_minimum: -1.0,
                display_maximum: 1.0,
            }],
            can_animate: true,
            secret: false,
            persistent: true,
            enabled: true,
        };
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: plugin.identifier.clone(),
            label: "Catalog Transition".into(),
            parameters: vec![
                parameter(crate::openfx_host::OPENFX_TRANSITION_PROGRESS, 0.0),
                parameter("offset", 0.25),
            ],
        };
        let prepare = |description| {
            prepare_observed_openfx_effect(
                Path::new("never-launched-catalog-helper"),
                &inspection,
                &plugin.identifier,
                OpenFxContext::Transition,
                Ok(OpenFxDescriptionObservation {
                    outcome: Ok(description),
                    notices: OpenFxDescribeNotices {
                        binary_path: inspection.binary_path.clone(),
                        binary_sha256: inspection.binary_sha256().to_owned(),
                        requested_plugin: plugin.clone(),
                        complete: true,
                        fatal: false,
                        notices: Vec::new(),
                    },
                }),
            )
        };
        let key =
            definition_key_for_plugin(&inspection, &plugin, OpenFxContext::Transition).unwrap();
        assert!(mondrian_effects::effect_definition_by_key(&key).is_none());
        let prepared = prepare(description.clone());
        assert!(prepared.notices.as_ref().unwrap().complete);
        let definition = prepared.definition.expect("Catalog must prepare a Sequence Transition");
        assert_eq!(definition.key(), key);
        assert!(definition.supports_video_transition_evaluation());
        assert!(
            mondrian_effects::effect_definition_by_key(&key).is_none(),
            "cold preparation never publishes"
        );
        assert!(effect_type_for_plugin(&inspection, &plugin, OpenFxContext::Transition).is_err());
        for malformed in [
            OpenFxFilterDescription { parameters: vec![], ..description.clone() },
            OpenFxFilterDescription {
                parameters: vec![description.parameters[0].clone(); 2],
                ..description.clone()
            },
            OpenFxFilterDescription {
                parameters: vec![crate::openfx_host::OpenFxParameterDescription {
                    default_value: OpenFxParameterValue::Boolean(false),
                    ..description.parameters[0].clone()
                }],
                ..description.clone()
            },
        ] {
            assert!(prepare(malformed).definition.is_err());
            assert!(mondrian_effects::effect_definition_by_key(&key).is_none());
        }
        register_effect_definition(definition).unwrap();
        let geometry =
            mondrian_effects::EffectProjectGeometry::new(317, 179, SampleAspectRatio::SQUARE)
                .unwrap();
        let author =
            mondrian_effects::instantiate_video_transition_definition(&key, Some(geometry))
                .unwrap();
        assert_eq!(
            author.properties.iter().count(),
            1,
            "host progress is not an editable plugin parameter"
        );
        let mut authored = mondrian_timeline::VideoTransition::cross_dissolve(
            mondrian_core::ClipId::new(),
            mondrian_core::ClipId::new(),
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
        );
        authored.transition_type =
            mondrian_timeline::VideoTransitionType::External { definition_id: key.clone() };
        authored.properties = author.properties;
        authored.params = author.params;
        let restored: mondrian_timeline::VideoTransition =
            serde_json::from_slice(&serde_json::to_vec(&authored).unwrap()).unwrap();
        assert_eq!(authored, restored);
        assert!(instantiate_effect_node(EffectType::External(key.clone())).is_err());
        assert!(!mondrian_effects::effect_library_types().iter().any(|kind| kind.key() == key));
    }

    #[test]
    fn canceled_preparation_never_registers_a_filter_definition() {
        let identifier = format!("test.openfx.canceled.{}", mondrian_core::ProjectId::new());
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("unavailable.ofx"),
            "a".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.clone(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let effect_type = effect_type_for_filter(&inspection, &identifier).expect("identity");
        assert!(mondrian_effects::effect_definition(&effect_type).is_none());
        let result = prepare_selected_openfx_filter(
            Path::new("unavailable-helper"),
            &inspection,
            &identifier,
            &mut || Err(OpenFxHostError::Canceled),
        );
        assert!(matches!(
            result.definition,
            Err(OpenFxEffectRegistrationError::Host(
                OpenFxHostError::Canceled
            ))
        ));
        assert!(mondrian_effects::effect_definition(&effect_type).is_none());
    }

    #[test]
    fn scalar_angle_definition_keeps_degrees_ranges_and_unwrapped_author_values() {
        use crate::openfx_host::{OpenFxNumericChannel, OpenFxParameterDescription};
        let identifier = "test.mondrian.openfx.angle.bridge";
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("C:/selected/Angle.ofx"),
            "d".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.into(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: identifier.into(),
            label: "Angle".into(),
            parameters: vec![OpenFxParameterDescription {
                name: "angle".into(),
                label: "Angle".into(),
                hint: "Unwrapped degrees".into(),
                default_value: OpenFxParameterValue::Double(350.0),
                choices: Vec::new(),
                preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
                double_type: Some(OpenFxDoubleType::Angle),
                spatial_defaults: None,
                show_time_marker: false,
                string_mode: None,
                parametric_channel_labels: Vec::new(),
                parametric_background: false,
                numeric_channels: vec![OpenFxNumericChannel {
                    minimum: -1440.0,
                    maximum: 1440.0,
                    display_minimum: -720.0,
                    display_maximum: 720.0,
                }],
                can_animate: true,
                secret: false,
                persistent: true,
                enabled: true,
            }],
        };
        let kind = effect_type_for_filter(&inspection, identifier).unwrap();
        let definition = build_definition(
            Path::new("C:/selected/mondrian.exe"),
            &inspection,
            description.clone(),
            &kind,
        )
        .unwrap();
        register_effect_definition(definition).unwrap();
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let mut property = effect.properties.iter().next().unwrap().1.clone();
        let id = property.descriptor.parameter_id().clone();
        assert_eq!(property.descriptor.schema.unit, ParameterUnit::Degrees);
        assert_eq!(property.static_value(), &PropertyValue::Double(350.0));
        let numeric = &property.descriptor.schema.numeric.as_ref().unwrap()[0];
        assert_eq!(
            numeric.hard_range,
            ParameterNumericRange::new(-1440.0, 1440.0).unwrap()
        );
        assert_eq!(
            numeric.soft_range,
            ParameterNumericRange::new(-720.0, 720.0).unwrap()
        );
        for value in [-1080.0, 370.0, 1080.0] {
            effect.set_static_value_by_parameter(&id, PropertyValue::Double(value)).unwrap();
            assert_eq!(
                effect.evaluate_parameter(&id, TimelineTime::ZERO),
                Some(PropertyValue::Double(value))
            );
        }
        let before = effect.properties.clone();
        assert!(effect
            .set_static_value_by_parameter(&id, PropertyValue::Double(1441.0))
            .is_err());
        assert_eq!(
            effect.properties, before,
            "hard-range refusal cannot clamp or mutate"
        );
        for (time, value) in [(TimelineTime::ZERO, 350.0), (TimelineTime::ONE, 370.0)] {
            property
                .set_exact_keyframe(mondrian_core::Keyframe::from_preset(
                    time,
                    PropertyValue::Double(value),
                    mondrian_core::InterpolationType::Linear,
                ))
                .unwrap();
        }
        effect.properties.upsert(property);
        assert_eq!(
            effect.evaluate_parameter(&id, TimelineTime::new(1, 2).unwrap()),
            Some(PropertyValue::Double(360.0))
        );
        let restored: mondrian_effects::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
        assert_eq!(restored.properties, effect.properties);
        for (value, expected) in [
            (
                OpenFxParameterValue::Double2([350.0, 370.0]),
                PropertyValue::DoubleVec2([350.0, 370.0]),
            ),
            (
                OpenFxParameterValue::Double3([350.0, 360.0, 370.0]),
                PropertyValue::DoubleVec3([350.0, 360.0, 370.0]),
            ),
        ] {
            let mut compound = description.clone();
            let arity = value.numeric_layout().unwrap().0;
            compound.parameters[0].default_value = value;
            compound.parameters[0].numeric_channels =
                vec![description.parameters[0].numeric_channels[0].clone(); arity];
            let definition = build_definition(
                Path::new("C:/selected/mondrian.exe"),
                &inspection,
                compound.clone(),
                &kind,
            )
            .unwrap();
            let (properties, _) = definition.instantiate_author_state(None).unwrap();
            let property = properties.iter().next().unwrap().1;
            assert_eq!(property.descriptor.schema.unit, ParameterUnit::Degrees);
            assert_eq!(property.static_value(), &expected);
            assert_eq!(
                property.descriptor.schema.numeric.as_ref().unwrap().len(),
                arity
            );

            compound.parameters[0].double_type = Some(OpenFxDoubleType::Time);
            assert!(matches!(
                build_definition(
                    Path::new("C:/selected/mondrian.exe"),
                    &inspection,
                    compound,
                    &kind
                ),
                Err(OpenFxEffectRegistrationError::Schema(_))
            ));
        }
    }

    #[test]
    fn compound_definition_binds_precise_types_and_complete_component_contracts() {
        use crate::openfx_host::{OpenFxNumericChannel, OpenFxParameterDescription};
        let identifier = "test.mondrian.openfx.compound.bridge";
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("C:/selected/Compound.ofx"),
            "c".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.into(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let cases = [
            (
                OpenFxParameterValue::Double2([0.12500000000000003, 0.75]),
                PropertyValue::DoubleVec2([0.12500000000000003, 0.75]),
            ),
            (
                OpenFxParameterValue::Double3([-0.5000000000000001, 0.0, 0.75]),
                PropertyValue::DoubleVec3([-0.5000000000000001, 0.0, 0.75]),
            ),
            (
                OpenFxParameterValue::Rgb([0.10000000000000002, 0.2, 0.3]),
                PropertyValue::DoubleRgb([0.10000000000000002, 0.2, 0.3]),
            ),
            (
                OpenFxParameterValue::Rgba([0.12500000000000003, 0.25, 0.5, 0.75]),
                PropertyValue::DoubleColor([0.12500000000000003, 0.25, 0.5, 0.75]),
            ),
            (
                OpenFxParameterValue::Integer2([i32::MIN, i32::MAX]),
                PropertyValue::IntVec2([i32::MIN, i32::MAX]),
            ),
            (
                OpenFxParameterValue::Integer3([i32::MIN, 0, i32::MAX]),
                PropertyValue::IntVec3([i32::MIN, 0, i32::MAX]),
            ),
        ];
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: identifier.into(),
            label: "Compound".into(),
            parameters: cases
                .iter()
                .enumerate()
                .map(|(index, (value, _))| {
                    let (arity, integer) = value.numeric_layout().expect("numeric tuple");
                    OpenFxParameterDescription {
                        name: format!("tuple{index}"),
                        label: format!("Tuple {index}"),
                        hint: String::new(),
                        default_value: value.clone(),
                        choices: Vec::new(),
                        preferred_interpolation:
                            mondrian_core::automation::ParameterInterpolation::Linear,
                        double_type: (index < 2).then_some(OpenFxDoubleType::Plain),
                        spatial_defaults: None,
                        show_time_marker: false,
                        string_mode: None,
                        parametric_channel_labels: Vec::new(),
                        parametric_background: false,
                        numeric_channels: (0..arity)
                            .map(|channel| OpenFxNumericChannel {
                                minimum: if integer {
                                    f64::from(i32::MIN)
                                } else {
                                    -(channel as f64 + 1.0)
                                },
                                maximum: if integer {
                                    f64::from(i32::MAX)
                                } else {
                                    channel as f64 + 1.0
                                },
                                display_minimum: -1.0,
                                display_maximum: 1.0,
                            })
                            .collect(),
                        can_animate: true,
                        secret: false,
                        persistent: true,
                        enabled: true,
                    }
                })
                .collect(),
        };
        let effect_type = effect_type_for_filter(&inspection, identifier).expect("identity");
        let definition = build_definition(
            Path::new("C:/selected/mondrian.exe"),
            &inspection,
            description,
            &effect_type,
        )
        .expect("compound definition");
        register_effect_definition(definition).expect("register");
        let mut effect = instantiate_effect_node(effect_type).expect("instance");
        assert_eq!(effect.properties.iter().count(), 6);
        for (index, (_, expected)) in cases.iter().enumerate() {
            let property = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.display_name == format!("Tuple {index}"))
                .expect("bound property");
            let parameter_id = property.1.descriptor.parameter_id().clone();
            assert_eq!(
                effect.evaluate_parameter(&parameter_id, TimelineTime::ZERO),
                Some(expected.clone())
            );
            assert_eq!(
                property.1.descriptor.schema.numeric.as_ref().expect("numeric contracts").len(),
                expected.channel_count()
            );
            assert_eq!(
                property.1.descriptor.schema.allowed_interpolations[0],
                mondrian_core::automation::ParameterInterpolation::Linear
            );
            let mut channels = expected.to_channel_values();
            let last = channels.len() - 1;
            channels[last] = 0.0;
            let edited =
                PropertyValue::from_channel_values(expected.value_type(), &channels, expected);
            effect
                .set_static_value_by_parameter(&parameter_id, edited.clone())
                .expect("author last component");
            assert_eq!(
                effect.evaluate_parameter(&parameter_id, TimelineTime::ZERO),
                Some(edited)
            );
        }
        let restored: mondrian_effects::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&effect).expect("serialize author node"))
                .expect("restore author node");
        assert_eq!(restored.properties, effect.properties);
    }

    #[test]
    fn native_transport_sizes_controlled_frames_before_loading_a_binary() {
        let request = mondrian_effects::EffectFloatProcessorSizing {
            alpha_formats: mondrian_core::ColorFrameAlphaFormats::ALL,
            parallelism: std::num::NonZeroUsize::MIN,
            occurrence_id: mondrian_core::EffectId::new().into(),
            width: 2,
            height: 3,
        };
        let storage = OpenFxFilterSession::storage_for_context(
            request.width,
            request.height,
            OpenFxContext::Filter,
        )
        .expect("complete processor storage");
        let fixed = crate::openfx_host::native_thread_resident_bytes(1)
            .expect("native owner charge")
            + crate::openfx_host::native_session_resident_bytes()
                .expect("bounded native session owner")
            + 3 * std::mem::size_of::<mondrian_core::EffectProcessorOwnerId>()
            + 2 * std::mem::size_of::<crate::openfx_adapter::VerifiedBinaryContent>()
            + 2 * std::mem::size_of::<crate::openfx_host::OpenFxInputLayout>();
        let frame_bytes =
            request.width as usize * request.height as usize * std::mem::size_of::<[f32; 4]>();
        assert_eq!(
            storage.active_peak_bytes() - storage.retained_bytes(),
            frame_bytes
        );
        assert_eq!(
            storage.retained_bytes(),
            fixed
                + crate::openfx_host::shared_frame_tests::expected_viewport_extent(2 * frame_bytes)
        );
        let complete = OpenFxFilterSession::storage_for_transport(
            request.width,
            request.height,
            &crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
            OpenFxFrameTransport::CompleteImage,
            1,
        )
        .unwrap();
        assert_eq!(complete.active_peak_bytes(), fixed);
        assert_eq!(complete.retained_bytes(), fixed);
        assert!(OpenFxFilterSession::storage(0, 1).is_err());
        assert!(OpenFxFilterSession::storage(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn native_factory_missing_geometry_refuses_before_helper_or_binary_preparation() {
        let factory = OpenFxProcessorFactory {
            helper: PathBuf::from("must-not-start-geometry-helper.exe"),
            inspection: OpenFxBinaryInspection::metadata_fixture(
                PathBuf::from("must-not-load-geometry.ofx"),
                "a".repeat(64),
                Vec::new(),
            ),
            plugin: OpenFxPluginDescriptor {
                identifier: "test.geometry".to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
            context: OpenFxContext::Filter,
            frame_order: OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            backend: OpenFxRenderBackend::Cpu,
            parameter_bytes_support: OpenFxBytesSupport::Disabled,
            current_source_only: false,
            input_layout: crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Filter)
                .unwrap(),
        };
        let request = EffectFloatProcessorPreparation {
            input_role: mondrian_effects::EffectFloatProcessorInputRole::SingleImage,
            format: mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            occurrence_id: mondrian_core::EffectId::new().into(),
            width: 3,
            height: 5,
            project_geometry: None,
        };
        let serial = mondrian_effects::EffectFloatProcessorSizing {
            occurrence_id: request.occurrence_id,
            width: request.width,
            height: request.height,
            alpha_formats: factory.alpha_contract().inputs(),
            parallelism: std::num::NonZeroUsize::MIN,
        };
        let parallel = mondrian_effects::EffectFloatProcessorSizing {
            parallelism: std::num::NonZeroUsize::new(2).unwrap(),
            ..serial
        };
        let serial_storage = factory.storage(serial).unwrap();
        let parallel_storage = factory.storage(parallel).unwrap();
        let stack_charge = crate::openfx_host::native_thread_resident_bytes(2).unwrap()
            - crate::openfx_host::native_thread_resident_bytes(1).unwrap();
        assert_eq!(
            parallel_storage.retained_bytes() - serial_storage.retained_bytes(),
            stack_charge
        );
        assert_eq!(
            parallel_storage.active_peak_bytes() - serial_storage.active_peak_bytes(),
            stack_charge
        );
        let error = factory
            .prepare(request, &mut EffectProcessorControl::uncancelled())
            .unwrap_err();
        assert!(
            matches!(error, MondrianError::WorkflowStepFailed { step_id, .. } if step_id == "openfx_project_geometry")
        );
    }

    #[test]
    fn native_transport_faults_do_not_invent_scheduler_cancellation() {
        let control = EffectProcessorControl::uncancelled();
        assert!(matches!(
            processor_host_error(OpenFxHostError::DeadlineExceeded, &control),
            MondrianError::WorkflowStepFailed { .. }
        ));
        let mut deadline = || Some(EffectProcessorStopReason::DeadlineExpired);
        let mut control = EffectProcessorControl::new(&mut deadline);
        assert!(matches!(
            processor_checkpoint(&mut control),
            Err(OpenFxHostError::DeadlineExceeded)
        ));
        assert!(matches!(
            processor_host_error(OpenFxHostError::DeadlineExceeded, &control),
            MondrianError::Cancelled
        ));
    }

    #[test]
    fn described_filter_binds_author_values_and_exact_frame_time_into_shared_graph() {
        let identifier = "test.mondrian.openfx.bridge";
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            std::path::PathBuf::from("C:/selected/Basic.ofx"),
            "a".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: identifier.to_owned(),
            label: "Example Gain".to_owned(),
            parameters: vec![
                crate::openfx_host::OpenFxParameterDescription {
                    name: "gain".to_owned(),
                    label: "Gain".to_owned(),
                    hint: "Multiply every channel".to_owned(),
                    default_value: OpenFxParameterValue::Double(1.0),
                    choices: Vec::new(),
                    preferred_interpolation:
                        mondrian_core::automation::ParameterInterpolation::Linear,
                    double_type: Some(OpenFxDoubleType::Scale),
                    spatial_defaults: None,
                    show_time_marker: false,
                    string_mode: None,
                    parametric_channel_labels: Vec::new(),
                    parametric_background: false,
                    numeric_channels: vec![crate::openfx_host::OpenFxNumericChannel {
                        minimum: 0.0,
                        maximum: 2.0,
                        display_minimum: 0.0,
                        display_maximum: 2.0,
                    }],
                    can_animate: true,
                    secret: false,
                    persistent: true,
                    enabled: true,
                },
                crate::openfx_host::OpenFxParameterDescription {
                    name: "internalSwitch".to_owned(),
                    label: "Internal Switch".to_owned(),
                    hint: String::new(),
                    default_value: OpenFxParameterValue::Boolean(false),
                    choices: Vec::new(),
                    preferred_interpolation:
                        mondrian_core::automation::ParameterInterpolation::Hold,
                    double_type: None,
                    spatial_defaults: None,
                    show_time_marker: false,
                    string_mode: None,
                    parametric_channel_labels: Vec::new(),
                    parametric_background: false,
                    numeric_channels: Vec::new(),
                    can_animate: false,
                    secret: true,
                    persistent: false,
                    enabled: true,
                },
            ],
        };
        let effect_type = effect_type_for_filter(&inspection, identifier).expect("effect identity");
        let definition = build_definition(
            Path::new("C:/selected/mondrian.exe"),
            &inspection,
            description,
            &effect_type,
        )
        .expect("build selected filter definition");
        assert_eq!(definition.display_name(), "Example Gain");
        register_effect_definition(definition).expect("register filter definition");
        let mut effect = instantiate_effect_node(effect_type).expect("insert filter instance");
        assert_eq!(
            effect.properties.iter().count(),
            1,
            "hidden control stays at its default"
        );
        let gain_id = effect
            .properties
            .iter()
            .next()
            .expect("gain property")
            .1
            .descriptor
            .parameter_id()
            .clone();
        effect
            .set_static_value_by_parameter(&gain_id, PropertyValue::Double(1.5))
            .expect("author gain");
        let range = TimelineTimeRange::new(
            TimelineTime::ZERO,
            TimelineTime::new(10, 24).expect("ten frames"),
        )
        .expect("clip range");
        let frame_context = EffectFrameContext::new(
            Rational::FPS_24,
            mondrian_effects::EffectProjectGeometry::new(2, 2, SampleAspectRatio::SQUARE)
                .expect("explicit owner project geometry"),
            range,
        )
        .expect("frame context");
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &[effect.clone()],
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            frame_context,
            &LutPreparationCache::uncached(),
        )
        .expect("compile selected filter");
        let first = program.evaluate(TimelineTime::ZERO).expect("first frame graph");
        let second = program
            .evaluate(TimelineTime::new(1, 24).expect("second frame"))
            .expect("second frame graph");
        assert_ne!(first.semantic_fingerprint(), second.semantic_fingerprint());
        let bindings = |graph: &mondrian_effects::CompiledEffectGraph| {
            let params = graph
                .graph()
                .nodes
                .iter()
                .find_map(|node| {
                    use mondrian_effects::graph::EffectGraphNodeKind;
                    match &node.kind {
                        EffectGraphNodeKind::UnaryEffect {
                            op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                            ..
                        }
                        | EffectGraphNodeKind::DomainEffect {
                            op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                            ..
                        } => Some(params.clone()),
                        _ => None,
                    }
                })
                .expect("compiled native processor parameters");
            serde_json::from_value::<OpenFxGraphParameters>(params).expect("typed query bindings")
        };
        let static_bindings = bindings(&first);
        assert_eq!(
            static_bindings.values["gain"].query_mode,
            crate::openfx_host::OpenFxParameterQueryMode::Constant {}
        );
        assert_eq!(
            static_bindings.values["gain"].value,
            OpenFxParameterValue::Double(1.5)
        );
        assert_eq!(
            static_bindings.values["internalSwitch"].query_mode,
            crate::openfx_host::OpenFxParameterQueryMode::Constant {}
        );
        let path = effect.properties.iter().next().expect("gain").0.to_owned();
        for (time, value) in [
            (TimelineTime::ZERO, 1.0),
            (TimelineTime::new(1, 24).expect("next frame"), 2.0),
        ] {
            effect
                .properties
                .apply_mutation(mondrian_core::automation::PropertyMutation::SetKeyframe {
                    path: path.clone(),
                    keyframe: mondrian_core::automation::Keyframe::from_preset(
                        time,
                        PropertyValue::Double(value),
                        mondrian_core::automation::InterpolationType::Linear,
                    ),
                })
                .expect("author automation");
        }
        let compile = |effect: &mondrian_effects::EffectNode| {
            PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                std::slice::from_ref(effect),
                &[],
                &[],
                &[],
                WorkingColorSpace::LinearRec709,
                frame_context,
                &LutPreparationCache::uncached(),
            )
            .expect("compile author binding")
            .evaluate(TimelineTime::ZERO)
            .expect("evaluate author binding")
        };
        let animated_bindings = bindings(&compile(&effect));
        let crate::openfx_host::OpenFxParameterQueryMode::Curve { property, time_scale } =
            &animated_bindings.values["gain"].query_mode
        else {
            panic!("complete curve binding");
        };
        assert_eq!(
            **property,
            effect.properties.property(&path).expect("gain").clone()
        );
        let query = mondrian_core::PreparedPropertyQuery::prepare(property, *time_scale)
            .expect("frame query");
        assert_eq!(query.key_times(), [0.0, 1.0]);
        assert_eq!(
            query
                .evaluate(mondrian_core::AutomationQueryTime::new(0.5).expect("subframe"))
                .expect("full source evaluation"),
            PropertyValue::Double(1.5)
        );
        assert_eq!(
            animated_bindings.values["gain"].value,
            OpenFxParameterValue::Double(1.0)
        );
        let mut disabled = effect.properties.property(&path).expect("gain").clone();
        disabled.set_animation_enabled(false);
        effect.properties.upsert(disabled);
        let disabled_bindings = bindings(&compile(&effect));
        assert_eq!(
            disabled_bindings.values["gain"].query_mode,
            crate::openfx_host::OpenFxParameterQueryMode::Constant {}
        );
        assert_eq!(
            disabled_bindings.values["gain"].value,
            OpenFxParameterValue::Double(1.5)
        );
        let status =
            mondrian_effects::effect_extension_runtime_status(&effect.effect_type.key()).unwrap();
        assert!(!status.disabled);
        assert!(matches!(
            PreparedEffectProgram::prepare(
                std::slice::from_ref(&effect),
                &[],
                WorkingColorSpace::LinearRec709,
            ),
            Err(EffectGraphBuildError::InvalidAuthorState { .. })
        ));
        assert_eq!(
            mondrian_effects::effect_extension_runtime_status(&effect.effect_type.key()).unwrap(),
            status
        );
        compile(&effect); // Same Definition still admits a valid bound context.
    }

    #[test]
    fn contextual_defaults_keep_hidden_values_native_and_bind_disabled_author_defaults() {
        use crate::openfx_host::{
            OpenFxNumericChannel, OpenFxParameterDescription, OpenFxSpatialDefaults,
        };
        let identifier = "test.mondrian.openfx.contextual.bridge";
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            PathBuf::from("C:/selected/Spatial.ofx"),
            "d".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: identifier.into(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let parameter = OpenFxParameterDescription {
            name: "size".into(),
            label: "Size".into(),
            hint: String::new(),
            default_value: OpenFxParameterValue::Double2([1.0, 0.5]),
            choices: vec![],
            preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
            double_type: Some(OpenFxDoubleType::Xy),
            spatial_defaults: Some(OpenFxSpatialDefaults::Normalised),
            show_time_marker: false,
            string_mode: None,
            parametric_channel_labels: Vec::new(),
            parametric_background: false,
            numeric_channels: vec![
                OpenFxNumericChannel {
                    minimum: 0.0,
                    maximum: 100.0,
                    display_minimum: 0.0,
                    display_maximum: 100.0
                };
                2
            ],
            can_animate: true,
            secret: false,
            persistent: true,
            enabled: true,
        };
        let mut hidden = parameter.clone();
        hidden.name = "hidden".into();
        hidden.secret = true;
        hidden.persistent = false;
        let mut disabled = parameter.clone();
        disabled.name = "disabled".into();
        disabled.enabled = false;
        let mut literal = parameter.clone();
        literal.name = "literal".into();
        literal.spatial_defaults = Some(OpenFxSpatialDefaults::Canonical);
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: identifier.into(),
            label: "Spatial".into(),
            parameters: vec![parameter, hidden, disabled, literal],
        };
        let kind = effect_type_for_filter(&inspection, identifier).unwrap();
        register_effect_definition(
            build_definition(
                Path::new("C:/selected/mondrian.exe"),
                &inspection,
                description,
                &kind,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(instantiate_effect_node(kind.clone()).is_err());
        for width in [3, 5] {
            let geometry = mondrian_effects::EffectProjectGeometry::new(
                width,
                2,
                SampleAspectRatio::new(2, 1).unwrap(),
            )
            .unwrap();
            let effect = mondrian_effects::instantiate_effect_node_with_project_geometry(
                kind.clone(),
                geometry,
            )
            .unwrap();
            let context = EffectFrameContext::new(
                Rational::FPS_24,
                geometry,
                TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
            )
            .unwrap();
            let graph = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                &[effect],
                &[],
                &[],
                &[],
                WorkingColorSpace::LinearRec709,
                context,
                &LutPreparationCache::uncached(),
            )
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap();
            let bindings = graph
                .graph()
                .nodes
                .iter()
                .find_map(|node| match &node.kind {
                    mondrian_effects::EffectGraphNodeKind::DomainEffect {
                        op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                        ..
                    }
                    | mondrian_effects::EffectGraphNodeKind::UnaryEffect {
                        op: mondrian_effects::EffectRenderOp::Custom { params, .. },
                        ..
                    } => Some(
                        serde_json::from_value::<OpenFxGraphParameters>(params.clone()).unwrap(),
                    ),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                bindings.values.keys().map(String::as_str).collect::<Vec<_>>(),
                ["disabled", "literal", "size"],
                "secret parameters remain native-owned even with a Normalised default"
            );
            let normalised = OpenFxParameterValue::Double2([f64::from(width) * 2.0, 1.0]);
            assert_eq!(bindings.values["size"].value, normalised);
            assert_eq!(bindings.values["disabled"].value, normalised);
            assert_eq!(
                bindings.values["literal"].value,
                OpenFxParameterValue::Double2([1.0, 0.5])
            );
        }
    }

    #[test]
    fn binary_revision_changes_effect_identity_without_rebinding_old_instances() {
        let inspection = OpenFxBinaryInspection::metadata_fixture(
            std::path::PathBuf::from("C:/selected/Basic.ofx"),
            "a".repeat(64),
            vec![OpenFxPluginDescriptor {
                identifier: "test.mondrian.openfx.revision".to_owned(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            }],
        );
        let original = effect_type_for_filter(&inspection, &inspection.plugins[0].identifier)
            .expect("original identity");
        let changed = OpenFxBinaryInspection::metadata_fixture(
            inspection.binary_path.clone(),
            "b".repeat(64),
            inspection.plugins.clone(),
        );
        let updated = effect_type_for_filter(&changed, &changed.plugins[0].identifier)
            .expect("updated identity");
        assert_ne!(original, updated);
        let mut changed = inspection.clone();
        changed.plugins[0].version_minor = 1;
        let versioned = effect_type_for_filter(&changed, &changed.plugins[0].identifier)
            .expect("versioned identity");
        assert_ne!(original, versioned);
        assert_eq!(
            original,
            effect_type_for_filter(&inspection, &inspection.plugins[0].identifier)
                .expect("stable identity")
        );
    }
}
