//! Known additional storage requests of the native main/reader/DSP lane.
//!
//! These requests are one input to the sole prepared Session admission. They
//! are neither a complete host-allocation receipt nor installed-owner authority.
//! Standard-library thread/TLS allocations, allocator metadata, OS/kernel
//! ownership and plugin-private memory require separate evidence.

use crate::NativeHostBufferLayout;
use std::alloc::Layout;

/// Requested reservation for the one scoped native command reader stack.
pub const SCOPED_NATIVE_READER_STACK_BYTES: usize = 2 * 1024 * 1024;
/// Requested reservation for the one scoped native DSP stack.
pub const SCOPED_NATIVE_DSP_STACK_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const NATIVE_EDITOR_RELAY_STACK_BYTES: usize = 2 * 1024 * 1024;
const NATIVE_EDITOR_RETAINED_TITLE_BYTES: usize = mondrian_core::NATIVE_AUDIO_EDITOR_TITLE_BYTES;
const NATIVE_EDITOR_RETAINED_BYTES: usize = NATIVE_EDITOR_RETAINED_TITLE_BYTES
    + size_of::<crate::native_audio_editor::NativeEditorOpenReceipt>()
    + size_of::<Option<crate::NativeAudioEditorOpenRequest>>();

/// A fixed known storage owner in one scoped native main/DSP implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeWorkerLaneStorageKind {
    /// The complete retained concrete Adapter Worker Box allocation.
    AdapterResident,
    /// Persistent scalar Note conversion element storage, separate from its header.
    AdapterNoteInput,
    /// Adapter parameter indexing and successful-value evidence backings.
    AdapterParameters,
    /// Main-owned command and reply acknowledgement slots.
    ReaderSlots,
    /// Main-owned job, completion and readiness slots.
    ProcessingSlots,
    /// Other explicitly measured inline main-role transport storage.
    MainInline,
    /// The complete concrete Audio main-role Box allocation.
    RuntimeMainRole,
    /// The complete concrete Audio DSP-role Box allocation.
    RuntimeDspRole,
    /// The complete concrete SDK editor-fields Box allocation.
    SdkMainRole,
    /// The complete concrete SDK process-fields Box allocation.
    SdkDspRole,
    /// Reserved element storage for the one decoded input message.
    DecodedInput,
    /// Reserved element storage for its simultaneously live response.
    ReplyStorage,
    /// Reserved element storage for an additional staged configuration seed.
    StagedSeed,
}

/// Actual requested layouts of the eight fixed known lane storage owners.
///
/// Construct these from the real owning types' `Layout::new`, or the SDK's
/// complete Box-owner observer. A trait-object pointer layout is insufficient.
/// The main inline storage is a separately identified logical stack obligation;
/// it is not an additional allocation inside the two requested worker stacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWorkerLaneOwnedLayouts {
    /// Complete retained Adapter Worker header, including its inline metadata.
    /// Nested allocations are separate owners and are not covered by this layout.
    pub adapter_resident: NativeHostBufferLayout,
    /// Combined requested layouts of the actual reader/ack slot values.
    pub reader_slots: NativeHostBufferLayout,
    /// Combined requested layouts of the actual job/completion/ready values.
    pub processing_slots: NativeHostBufferLayout,
    /// Additional main-stack values, excluding values counted in the slots.
    pub main_inline: NativeHostBufferLayout,
    /// Complete concrete runtime main-role allocation.
    pub runtime_main_role: NativeHostBufferLayout,
    /// Complete concrete runtime DSP-role allocation.
    pub runtime_dsp_role: NativeHostBufferLayout,
    /// Complete concrete SDK editor-fields allocation.
    pub sdk_main_role: NativeHostBufferLayout,
    /// Complete concrete SDK process-fields allocation.
    pub sdk_dsp_role: NativeHostBufferLayout,
}

/// Explicitly admitted element-storage limits for control overlap.
///
/// Only additional owners belong here; an unchanged retained seed must not be
/// charged again under a second identity. These are capacity ceilings, not
/// payload lengths or a claim that the maximum owners are always all live.
/// Each alignment is the maximum required alignment of its command union.
/// Legal observed alignments must divide that ceiling; all eight fixed owners
/// still require exact measured layouts. Actual capacity and alignment remain
/// the owning type's facts and must not be rewritten to fit the ceiling.
/// Descriptor strings, nested Vecs and error Strings need separate receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWorkerControlOverlapLayout {
    /// One decoded command's capacity and maximum required alignment.
    /// A union of f64 parameter values and byte/string seed/title owners uses
    /// alignment 8 while preserving each observed owner's real alignment.
    pub decoded_input: NativeHostBufferLayout,
    /// The correlated response storage that can overlap the request.
    pub reply_storage: NativeHostBufferLayout,
    /// The additional preowned configuration seed waiting for commit.
    pub staged_seed: NativeHostBufferLayout,
}

/// Failure to form or observe one known scoped-lane resource request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeWorkerLaneResourceError {
    /// A reported complete owner cannot form a legal Rust allocation layout.
    #[error("native lane {owner:?} reports invalid layout {bytes}/{alignment}")]
    InvalidLayout {
        /// Identified known owner.
        owner: NativeWorkerLaneStorageKind,
        /// Requested bytes.
        bytes: usize,
        /// Requested alignment.
        alignment: usize,
    },
    /// The checked sum of known additional requests overflowed.
    #[error("native lane known resource request overflowed")]
    ExtentOverflow,
    /// Actual adapter parameter backings exceed their admitted aggregate ceiling.
    #[error("native adapter parameter backing exceeds {prepared:?}: observed {observed:?}")]
    ParameterBackingCapacityExceeded {
        /// Aggregate prepared byte ceiling and maximum required alignment.
        prepared: NativeHostBufferLayout,
        /// Actual aggregate Vec capacities and required alignment.
        observed: NativeHostBufferLayout,
    },
    /// An actual fixed owner does not match its measured preparation layout.
    #[error("native lane {owner:?} actual layout {observed:?} differs from prepared {prepared:?}")]
    FixedOwnerChanged {
        /// Identified fixed owner.
        owner: NativeWorkerLaneStorageKind,
        /// Preparation-time actual owning-type layout.
        prepared: NativeHostBufferLayout,
        /// Actual complete owner after creation.
        observed: NativeHostBufferLayout,
    },
    /// Actual element-storage capacity exceeds the admitted overlap ceiling.
    #[error(
        "native lane {owner:?} actual capacity layout {observed:?} exceeds prepared {prepared:?}"
    )]
    ControlCapacityExceeded {
        /// Identified control owner.
        owner: NativeWorkerLaneStorageKind,
        /// Admitted owner capacity ceiling.
        prepared: NativeHostBufferLayout,
        /// Actual complete element-storage capacity.
        observed: NativeHostBufferLayout,
    },
}

/// Checked known additional request for one scoped native main/DSP lane.
///
/// Private fields prevent mutation after validation. A decoded request must be
/// compared with the real same-binary adapter profile before loading or spawning.
/// This request has no authority to install a graph or exceed a root grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWorkerLaneResourceProfile {
    owners: NativeWorkerLaneOwnedLayouts,
    control: NativeWorkerControlOverlapLayout,
    adapter_note_input_storage: NativeHostBufferLayout,
    adapter_parameter_storage: NativeHostBufferLayout,
    processor_input_vector_bytes: usize,
    processor_input_com_payload_bytes: usize,
    processing_audio_buffer_peak_bytes: usize,
    editor_open_relay: bool,
    known_storage_limit_bytes: usize,
    additional_session_reservation_bytes: usize,
}

impl NativeWorkerLaneResourceProfile {
    /// Form the known request from actual owning-type layouts and codec ceilings.
    ///
    /// The caller feeds `additional_session_reservation_bytes()` through the
    /// existing processor execution contract and sole root admission. This does
    /// not authorize allocations before that admission.
    pub fn scoped_main_dsp(
        owners: NativeWorkerLaneOwnedLayouts,
        control: NativeWorkerControlOverlapLayout,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        let mut bytes = 0usize;
        for (kind, layout) in std::iter::once((
            NativeWorkerLaneStorageKind::AdapterResident,
            owners.adapter_resident,
        ))
        .chain(lane_layouts(owners))
        .chain(control_layouts(control))
        {
            validate_layout(kind, layout)?;
            bytes = bytes
                .checked_add(layout.bytes)
                .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        }
        let additional_session_reservation_bytes = bytes
            .checked_add(SCOPED_NATIVE_READER_STACK_BYTES)
            .and_then(|value| value.checked_add(SCOPED_NATIVE_DSP_STACK_BYTES))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        Ok(Self {
            owners,
            control,
            adapter_note_input_storage: NativeHostBufferLayout { bytes: 0, alignment: 1 },
            adapter_parameter_storage: NativeHostBufferLayout { bytes: 0, alignment: 1 },
            processor_input_vector_bytes: 0,
            processor_input_com_payload_bytes: 0,
            processing_audio_buffer_peak_bytes: 0,
            editor_open_relay: false,
            known_storage_limit_bytes: bytes,
            additional_session_reservation_bytes,
        })
    }

    /// Reserve the relay and the title that stays live after Begin is acknowledged.
    /// The ingress may then decode another payload under decoded_input.
    pub(crate) fn with_editor_open_relay(
        mut self,
        enabled: bool,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        if enabled == self.editor_open_relay {
            return Ok(self);
        }
        let reservation = NATIVE_EDITOR_RETAINED_BYTES + NATIVE_EDITOR_RELAY_STACK_BYTES;
        let apply = |total: usize, delta| {
            if enabled {
                total.checked_add(delta)
            } else {
                total.checked_sub(delta)
            }
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)
        };
        self.known_storage_limit_bytes =
            apply(self.known_storage_limit_bytes, NATIVE_EDITOR_RETAINED_BYTES)?;
        self.additional_session_reservation_bytes =
            apply(self.additional_session_reservation_bytes, reservation)?;
        self.editor_open_relay = enabled;
        Ok(self)
    }

    pub(crate) const fn editor_open_relay(self) -> bool {
        self.editor_open_relay
    }

    pub(crate) fn permits_editor_open_overlap(self, retained: NativeHostBufferLayout) -> bool {
        self.editor_open_relay
            && retained.alignment == 1
            && retained.bytes <= NATIVE_EDITOR_RETAINED_TITLE_BYTES
    }

    /// Reserve one adapter-owned Note conversion backing. The Vec header is
    /// already part of AdapterResident; SDK event/COM storage is not covered.
    /// A zero-byte layout retains its real element alignment.
    pub fn with_adapter_note_input_storage(
        mut self,
        layout: NativeHostBufferLayout,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        validate_layout(NativeWorkerLaneStorageKind::AdapterNoteInput, layout)?;
        let known = self
            .known_storage_limit_bytes
            .checked_sub(self.adapter_note_input_storage.bytes)
            .and_then(|bytes| bytes.checked_add(layout.bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        let reserved = self
            .additional_session_reservation_bytes
            .checked_sub(self.adapter_note_input_storage.bytes)
            .and_then(|bytes| bytes.checked_add(layout.bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.known_storage_limit_bytes = known;
        self.additional_session_reservation_bytes = reserved;
        self.adapter_note_input_storage = layout;
        Ok(self)
    }

    /// Prepared element layout, not a ninth fixed owner or complete SDK heap.
    pub const fn adapter_note_input_storage(self) -> NativeHostBufferLayout {
        self.adapter_note_input_storage
    }

    /// Compare the actual retained Vec capacity before Ready. Do not replace
    /// its capacity with its length, or treat zero bytes as alignment one.
    pub fn admit_adapter_note_input_storage(
        self,
        observed: NativeHostBufferLayout,
    ) -> Result<(), NativeWorkerLaneResourceError> {
        let owner = NativeWorkerLaneStorageKind::AdapterNoteInput;
        validate_layout(owner, observed)?;
        let prepared = self.adapter_note_input_storage;
        if observed != prepared {
            return Err(NativeWorkerLaneResourceError::FixedOwnerChanged {
                owner,
                prepared,
                observed,
            });
        }
        Ok(())
    }

    /// Reserve distinct adapter parameter index/evidence Vec backings. Headers
    /// remain part of AdapterResident; SDK input queues are charged separately.
    /// This aggregate is a ceiling because the author can select fewer lanes.
    pub fn with_adapter_parameter_storage(
        mut self,
        layout: NativeHostBufferLayout,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        validate_layout(NativeWorkerLaneStorageKind::AdapterParameters, layout)?;
        let known = self
            .known_storage_limit_bytes
            .checked_sub(self.adapter_parameter_storage.bytes)
            .and_then(|bytes| bytes.checked_add(layout.bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        let reserved = self
            .additional_session_reservation_bytes
            .checked_sub(self.adapter_parameter_storage.bytes)
            .and_then(|bytes| bytes.checked_add(layout.bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.known_storage_limit_bytes = known;
        self.additional_session_reservation_bytes = reserved;
        self.adapter_parameter_storage = layout;
        Ok(self)
    }

    /// Aggregate byte ceiling and maximum required alignment, not one allocation.
    pub const fn adapter_parameter_storage(self) -> NativeHostBufferLayout {
        self.adapter_parameter_storage
    }

    /// Admit actual capacities before native loading/Ready. A subset of the
    /// writable lane inventory may require fewer bytes, never greater alignment.
    pub fn admit_adapter_parameter_storage(
        self,
        observed: NativeHostBufferLayout,
    ) -> Result<(), NativeWorkerLaneResourceError> {
        validate_layout(NativeWorkerLaneStorageKind::AdapterParameters, observed)?;
        let prepared = self.adapter_parameter_storage;
        if observed.bytes > prepared.bytes || !prepared.alignment.is_multiple_of(observed.alignment)
        {
            return Err(
                NativeWorkerLaneResourceError::ParameterBackingCapacityExceeded {
                    prepared,
                    observed,
                },
            );
        }
        Ok(())
    }

    /// Add an independently identified persistent processor-input request.
    /// Vector element storage and COM payload coverage remain separate; the
    /// latter does not include the std Arc prefix. This is not control overlap.
    pub fn with_processor_input_storage(
        mut self,
        vector_bytes: usize,
        com_payload_bytes: usize,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        let old = self
            .processor_input_vector_bytes
            .checked_add(self.processor_input_com_payload_bytes)
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        let new = vector_bytes
            .checked_add(com_payload_bytes)
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.known_storage_limit_bytes = self
            .known_storage_limit_bytes
            .checked_sub(old)
            .and_then(|bytes| bytes.checked_add(new))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.additional_session_reservation_bytes = self
            .additional_session_reservation_bytes
            .checked_sub(old)
            .and_then(|bytes| bytes.checked_add(new))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.processor_input_vector_bytes = vector_bytes;
        self.processor_input_com_payload_bytes = com_payload_bytes;
        Ok(self)
    }

    /// Independent persistent input ceilings, not a complete Arc allocation receipt.
    pub const fn processor_input_storage(self) -> (usize, usize) {
        (
            self.processor_input_vector_bytes,
            self.processor_input_com_payload_bytes,
        )
    }

    /// Reserve the adapter's declared audio-buffer family peak before native load.
    /// This includes that family's temporary overlap, not COM, plugin heaps or
    /// a complete SDK instance. Replacing the same request never charges twice.
    pub fn with_processing_audio_buffer_peak_bytes(
        mut self,
        bytes: usize,
    ) -> Result<Self, NativeWorkerLaneResourceError> {
        let known = self
            .known_storage_limit_bytes
            .checked_sub(self.processing_audio_buffer_peak_bytes)
            .and_then(|value| value.checked_add(bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        let reserved = self
            .additional_session_reservation_bytes
            .checked_sub(self.processing_audio_buffer_peak_bytes)
            .and_then(|value| value.checked_add(bytes))
            .ok_or(NativeWorkerLaneResourceError::ExtentOverflow)?;
        self.known_storage_limit_bytes = known;
        self.additional_session_reservation_bytes = reserved;
        self.processing_audio_buffer_peak_bytes = bytes;
        Ok(self)
    }

    /// The independently identified audio-buffer-family ceiling, not live usage.
    pub const fn processing_audio_buffer_peak_bytes(self) -> usize {
        self.processing_audio_buffer_peak_bytes
    }

    /// Exact layouts used to construct this validated request.
    pub const fn owning_layouts(self) -> NativeWorkerLaneOwnedLayouts {
        self.owners
    }

    /// Explicit capacity limits for the identified additional control owners.
    pub const fn control_overlap(self) -> NativeWorkerControlOverlapLayout {
        self.control
    }

    /// Sum of the identified known host storage limits, excluding worker stacks.
    ///
    /// This is a reserved ceiling. An actual simultaneously-live allocation
    /// union still needs the canonical ledger and de-duplication evidence.
    pub const fn known_storage_limit_bytes(self) -> usize {
        self.known_storage_limit_bytes
    }

    /// Combined explicit requested reservation of the native worker stacks.
    ///
    /// These are `Builder::stack_size` requests, not observed RSS, committed
    /// pages, kernel/thread bookkeeping or a portable guard-page measurement.
    pub const fn requested_stack_reservation_bytes(self) -> usize {
        SCOPED_NATIVE_READER_STACK_BYTES
            + SCOPED_NATIVE_DSP_STACK_BYTES
            + if self.editor_open_relay {
                NATIVE_EDITOR_RELAY_STACK_BYTES
            } else {
                0
            }
    }

    /// Additional requested ceiling for the existing Session scratch contract.
    ///
    /// This combines identified storage obligations and requested stack
    /// reservations. It is not a complete physical-allocation measurement.
    pub const fn additional_session_reservation_bytes(self) -> usize {
        self.additional_session_reservation_bytes
    }

    /// Check the seven scoped lane owners and actual control Vec capacities.
    ///
    /// Call before scoped thread entry/Ready or publication of a control result.
    /// Failure cannot be hidden by counting lengths or dropping the excess from
    /// a receipt. No allocation or locking occurs in this comparison.
    /// The retained Worker header is not borrowed by these scoped roles. Its
    /// `adapter_resident` field is ignored here, never reported as an actual
    /// observation; startup separately calls `admit_adapter_resident` on the
    /// same Box that remains owned throughout all subsequent role borrows.
    pub fn admit_observed_lane_owners(
        self,
        owners: NativeWorkerLaneOwnedLayouts,
        control: NativeWorkerControlOverlapLayout,
    ) -> Result<(), NativeWorkerLaneResourceError> {
        for ((kind, prepared), (_, observed)) in
            lane_layouts(self.owners).into_iter().zip(lane_layouts(owners))
        {
            validate_layout(kind, observed)?;
            if observed != prepared {
                return Err(NativeWorkerLaneResourceError::FixedOwnerChanged {
                    owner: kind,
                    prepared,
                    observed,
                });
            }
        }
        self.admit_control_overlap(control)
    }

    /// Per-command payloads can change while the same scoped lane is alive.
    /// Fixed storage is checked against its concrete owners at scope entry.
    pub(crate) fn admit_control_overlap(
        &self,
        control: NativeWorkerControlOverlapLayout,
    ) -> Result<(), NativeWorkerLaneResourceError> {
        for ((kind, prepared), (_, observed)) in
            control_layouts(self.control).into_iter().zip(control_layouts(control))
        {
            validate_layout(kind, observed)?;
            if observed.bytes > prepared.bytes || prepared.alignment % observed.alignment != 0 {
                return Err(NativeWorkerLaneResourceError::ControlCapacityExceeded {
                    owner: kind,
                    prepared,
                    observed,
                });
            }
        }
        Ok(())
    }

    /// Verify the complete concrete retained Worker Box before Ready.
    ///
    /// Derive this layout from `Layout::for_value` on the actual boxed worker,
    /// not the trait-object pointer or a scoped role. This does not observe any
    /// nested heap allocation or any of the separately borrowed lane owners.
    pub fn admit_adapter_resident(
        self,
        observed: NativeHostBufferLayout,
    ) -> Result<(), NativeWorkerLaneResourceError> {
        let owner = NativeWorkerLaneStorageKind::AdapterResident;
        validate_layout(owner, observed)?;
        let prepared = self.owners.adapter_resident;
        if observed != prepared {
            return Err(NativeWorkerLaneResourceError::FixedOwnerChanged {
                owner,
                prepared,
                observed,
            });
        }
        Ok(())
    }
}

fn validate_layout(
    kind: NativeWorkerLaneStorageKind,
    layout: NativeHostBufferLayout,
) -> Result<(), NativeWorkerLaneResourceError> {
    Layout::from_size_align(layout.bytes, layout.alignment)
        .map(|_| ())
        .map_err(|_| NativeWorkerLaneResourceError::InvalidLayout {
            owner: kind,
            bytes: layout.bytes,
            alignment: layout.alignment,
        })
}

fn lane_layouts(
    owners: NativeWorkerLaneOwnedLayouts,
) -> [(NativeWorkerLaneStorageKind, NativeHostBufferLayout); 7] {
    use NativeWorkerLaneStorageKind::*;
    [
        (ReaderSlots, owners.reader_slots),
        (ProcessingSlots, owners.processing_slots),
        (MainInline, owners.main_inline),
        (RuntimeMainRole, owners.runtime_main_role),
        (RuntimeDspRole, owners.runtime_dsp_role),
        (SdkMainRole, owners.sdk_main_role),
        (SdkDspRole, owners.sdk_dsp_role),
    ]
}

fn control_layouts(
    control: NativeWorkerControlOverlapLayout,
) -> [(NativeWorkerLaneStorageKind, NativeHostBufferLayout); 3] {
    use NativeWorkerLaneStorageKind::*;
    [
        (DecodedInput, control.decoded_input),
        (ReplyStorage, control.reply_storage),
        (StagedSeed, control.staged_seed),
    ]
}

#[cfg(test)]
mod note_backing_tests {
    use super::*;

    #[test]
    fn parameter_backing_is_independent_replaceable_and_checks_actual_capacity() {
        let base = profile();
        let layout = Layout::array::<u64>(7).unwrap();
        let backing = NativeHostBufferLayout { bytes: layout.size(), alignment: layout.align() };
        let prepared = base.with_adapter_parameter_storage(backing).unwrap();
        assert_eq!(prepared.adapter_parameter_storage(), backing);
        assert_eq!(
            prepared.known_storage_limit_bytes(),
            base.known_storage_limit_bytes() + backing.bytes
        );
        assert_eq!(
            prepared.additional_session_reservation_bytes(),
            base.additional_session_reservation_bytes() + backing.bytes
        );
        assert_eq!(
            prepared.adapter_note_input_storage(),
            base.adapter_note_input_storage()
        );
        assert_eq!(
            prepared.processor_input_storage(),
            base.processor_input_storage()
        );
        assert_eq!(
            prepared.with_adapter_parameter_storage(backing).unwrap(),
            prepared
        );
        let smaller = NativeHostBufferLayout { bytes: layout.size() - layout.align(), ..backing };
        prepared.admit_adapter_parameter_storage(smaller).unwrap();
        prepared.admit_adapter_parameter_storage(backing).unwrap();
        assert!(matches!(
            prepared.admit_adapter_parameter_storage(NativeHostBufferLayout {
                bytes: backing.bytes + 1,
                ..backing
            }),
            Err(NativeWorkerLaneResourceError::ParameterBackingCapacityExceeded { .. })
        ));
        assert!(matches!(
            prepared.admit_adapter_parameter_storage(NativeHostBufferLayout {
                bytes: 0,
                alignment: backing.alignment * 2
            }),
            Err(NativeWorkerLaneResourceError::ParameterBackingCapacityExceeded { .. })
        ));
        assert!(prepared
            .with_adapter_parameter_storage(NativeHostBufferLayout { bytes: 0, alignment: 0 })
            .is_err());
        let removed = prepared
            .with_adapter_parameter_storage(base.adapter_parameter_storage())
            .unwrap();
        assert_eq!(removed, base);
        let full = base
            .with_processor_input_storage(
                usize::MAX - base.additional_session_reservation_bytes(),
                0,
            )
            .unwrap();
        assert_eq!(
            full.with_adapter_parameter_storage(backing),
            Err(NativeWorkerLaneResourceError::ExtentOverflow)
        );
    }

    fn profile() -> NativeWorkerLaneResourceProfile {
        let zero = NativeHostBufferLayout { bytes: 0, alignment: 1 };
        NativeWorkerLaneResourceProfile::scoped_main_dsp(
            NativeWorkerLaneOwnedLayouts {
                adapter_resident: zero,
                reader_slots: zero,
                processing_slots: zero,
                main_inline: zero,
                runtime_main_role: zero,
                runtime_dsp_role: zero,
                sdk_main_role: zero,
                sdk_dsp_role: zero,
            },
            NativeWorkerControlOverlapLayout {
                decoded_input: zero,
                reply_storage: zero,
                staged_seed: zero,
            },
        )
        .unwrap()
    }

    #[test]
    fn command_admission_checks_each_payload_without_reobserving_fixed_owners() {
        use NativeWorkerLaneStorageKind::{DecodedInput, ReplyStorage, StagedSeed};
        let fixed = profile().owning_layouts();
        let limit = NativeHostBufferLayout { bytes: 64, alignment: 8 };
        let control = NativeWorkerControlOverlapLayout {
            decoded_input: limit,
            reply_storage: limit,
            staged_seed: limit,
        };
        let profile = NativeWorkerLaneResourceProfile::scoped_main_dsp(fixed, control).unwrap();
        profile.admit_control_overlap(control).unwrap();
        for owner in [DecodedInput, ReplyStorage, StagedSeed] {
            for observed in [
                NativeHostBufferLayout { bytes: limit.bytes + 1, ..limit },
                NativeHostBufferLayout { alignment: limit.alignment * 2, ..limit },
            ] {
                let mut actual = control;
                match owner {
                    DecodedInput => actual.decoded_input = observed,
                    ReplyStorage => actual.reply_storage = observed,
                    StagedSeed => actual.staged_seed = observed,
                    _ => unreachable!(),
                }
                let expected = Err(NativeWorkerLaneResourceError::ControlCapacityExceeded {
                    owner,
                    prepared: limit,
                    observed,
                });
                assert_eq!(profile.admit_control_overlap(actual), expected);
                assert_eq!(profile.admit_observed_lane_owners(fixed, actual), expected);
            }
        }
    }

    #[test]
    fn editor_relay_charges_retained_title_separately_from_decoded_input_and_stack() {
        let base = profile();
        let relay = base.with_editor_open_relay(true).unwrap();
        let title = NativeHostBufferLayout {
            bytes: NATIVE_EDITOR_RETAINED_TITLE_BYTES,
            alignment: 1,
        };
        assert!(!base.permits_editor_open_overlap(title));
        assert!(relay.permits_editor_open_overlap(title));
        assert!(!relay.permits_editor_open_overlap(NativeHostBufferLayout {
            bytes: title.bytes + 1,
            ..title
        }));
        assert!(
            !relay.permits_editor_open_overlap(NativeHostBufferLayout { alignment: 8, ..title })
        );
        assert_eq!(base.control_overlap(), relay.control_overlap());
        assert_eq!(
            relay.known_storage_limit_bytes() - base.known_storage_limit_bytes(),
            NATIVE_EDITOR_RETAINED_BYTES
        );
        assert_eq!(
            relay.requested_stack_reservation_bytes() - base.requested_stack_reservation_bytes(),
            NATIVE_EDITOR_RELAY_STACK_BYTES,
        );
        assert_eq!(
            relay.additional_session_reservation_bytes()
                - base.additional_session_reservation_bytes(),
            NATIVE_EDITOR_RETAINED_BYTES + NATIVE_EDITOR_RELAY_STACK_BYTES,
        );
        assert_eq!(relay.with_editor_open_relay(true).unwrap(), relay);
        assert_eq!(relay.with_editor_open_relay(false).unwrap(), base);
        let saturated = base
            .with_processing_audio_buffer_peak_bytes(
                usize::MAX - base.additional_session_reservation_bytes(),
            )
            .unwrap();
        assert!(matches!(
            saturated.with_editor_open_relay(true),
            Err(NativeWorkerLaneResourceError::ExtentOverflow)
        ));
    }

    #[test]
    fn processing_audio_buffer_peak_is_independent_replaceable_and_checked() {
        let base = profile()
            .with_processor_input_storage(24, 64)
            .unwrap()
            .with_adapter_note_input_storage(NativeHostBufferLayout { bytes: 16, alignment: 8 })
            .unwrap();
        assert_eq!(base.processing_audio_buffer_peak_bytes(), 0);
        let prepared = base.with_processing_audio_buffer_peak_bytes(4096).unwrap();
        assert_eq!(prepared.processing_audio_buffer_peak_bytes(), 4096);
        assert_eq!(
            prepared.known_storage_limit_bytes() - base.known_storage_limit_bytes(),
            4096
        );
        assert_eq!(
            prepared.additional_session_reservation_bytes()
                - base.additional_session_reservation_bytes(),
            4096
        );
        assert_eq!(
            prepared.processor_input_storage(),
            base.processor_input_storage()
        );
        assert_eq!(
            prepared.adapter_note_input_storage(),
            base.adapter_note_input_storage()
        );
        assert_eq!(prepared.owning_layouts(), base.owning_layouts());
        assert_eq!(prepared.control_overlap(), base.control_overlap());
        assert_eq!(
            prepared.requested_stack_reservation_bytes(),
            base.requested_stack_reservation_bytes()
        );
        assert_eq!(
            prepared.with_processing_audio_buffer_peak_bytes(4096).unwrap(),
            prepared
        );
        assert_eq!(
            prepared.with_processing_audio_buffer_peak_bytes(0).unwrap(),
            base
        );
        let smaller = prepared.with_processing_audio_buffer_peak_bytes(1024).unwrap();
        assert_eq!(
            smaller.additional_session_reservation_bytes()
                - base.additional_session_reservation_bytes(),
            1024
        );
        assert_eq!(
            base.with_processing_audio_buffer_peak_bytes(usize::MAX),
            Err(NativeWorkerLaneResourceError::ExtentOverflow)
        );
        let almost_full = profile()
            .with_processing_audio_buffer_peak_bytes(
                usize::MAX - profile().requested_stack_reservation_bytes(),
            )
            .unwrap();
        assert_eq!(
            almost_full.with_processor_input_storage(1, 0),
            Err(NativeWorkerLaneResourceError::ExtentOverflow)
        );
    }

    #[test]
    fn adapter_note_backing_charges_capacity_once_and_keeps_zero_alignment_exact() {
        let baseline = profile();
        let empty: Vec<vst3_host::PluginEvent> = Vec::new();
        let zero = NativeHostBufferLayout::for_vector(&empty).unwrap();
        assert_eq!(zero.bytes, 0);
        assert_eq!(
            zero.alignment,
            std::mem::align_of::<vst3_host::PluginEvent>()
        );
        let prepared = baseline.with_adapter_note_input_storage(zero).unwrap();
        assert_eq!(
            prepared.additional_session_reservation_bytes(),
            baseline.additional_session_reservation_bytes()
        );
        prepared.admit_adapter_note_input_storage(zero).unwrap();
        assert!(prepared
            .admit_adapter_note_input_storage(NativeHostBufferLayout { bytes: 0, alignment: 1 })
            .is_err());

        let mut events = Vec::<vst3_host::PluginEvent>::new();
        events.try_reserve_exact(crate::AUDIO_NOTE_EVENTS_PER_BLOCK).unwrap();
        let actual = NativeHostBufferLayout::for_vector(&events).unwrap();
        let prepared = prepared.with_adapter_note_input_storage(actual).unwrap();
        assert_eq!(
            prepared.additional_session_reservation_bytes()
                - baseline.additional_session_reservation_bytes(),
            actual.bytes
        );
        assert_eq!(prepared.known_storage_limit_bytes(), actual.bytes);
        assert_eq!(
            prepared.with_adapter_note_input_storage(actual).unwrap(),
            prepared
        );
        prepared.admit_adapter_note_input_storage(actual).unwrap();
        assert!(prepared.admit_adapter_note_input_storage(zero).is_err());
        assert!(prepared
            .admit_adapter_note_input_storage(NativeHostBufferLayout {
                alignment: actual.alignment * 2,
                ..actual
            })
            .is_err());
        assert_eq!(prepared.owning_layouts(), baseline.owning_layouts());
        assert_eq!(prepared.processor_input_storage(), (0, 0));
        assert_eq!(prepared.control_overlap(), baseline.control_overlap());
    }

    #[test]
    fn adapter_note_backing_rejects_invalid_layout_and_reservation_overflow() {
        assert!(profile()
            .with_adapter_note_input_storage(NativeHostBufferLayout { bytes: 0, alignment: 0 })
            .is_err());
        let large = profile().with_processor_input_storage(isize::MAX as usize, 0).unwrap();
        assert!(matches!(
            large.with_adapter_note_input_storage(NativeHostBufferLayout {
                bytes: isize::MAX as usize,
                alignment: 1
            }),
            Err(NativeWorkerLaneResourceError::ExtentOverflow)
        ));
    }
}
