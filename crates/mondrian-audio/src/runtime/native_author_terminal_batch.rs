//! One finite, terminal, same-object native author frontier.
//!
//! This is an owned continuation of the original parameter handoff. It carries
//! no borrowed Runtime or author guard and creates no registry or native command.
//! Its caller serializes one pending prepared window on the actual Source; the
//! logical fee is not a whole-heap reservation for unrelated concurrent work.

use super::*;
use crate::processor_host::native_author::ParameterNativeBindingContext;
use std::alloc::Layout;

/// Owned terminal members, immutable Plan/scratch and original admission receipts.
///
/// Keep this owner on the original producer/retirement path through installation
/// and all member acknowledgements. Dropping it never acknowledges a prefix or
/// undoes an SDK Bind. Before CAS it owns new storage; after CAS it owns retired
/// storage. Source/author supersession never turns it into installation authority.
pub struct PreparedNativeAudioTerminalBatch {
    old_root: crate::AudioSessionCursorIdentity,
    old_serial: NonZeroU64,
    proposals: Vec<NativeAudioAuthorProposal>,
    destination: mondrian_core::AudioOwnerInstallationVerifier,
    locals: Vec<LocalReplacement>,
    resources: crate::AudioParameterPlanResourceCommit,
    unresolved_factory_owners: usize,
    installed_serial: Option<NonZeroU64>,
    retired_claim: Option<mondrian_core::AudioOwnerInstallationClaim>,
    retired_verifier: Option<mondrian_core::AudioOwnerInstallationVerifier>,
    // Last: all member/Plan/scratch/registration owners retire before fee credit.
    logical_fee: LogicalPlanFee,
}

impl PreparedNativeAudioTerminalBatch {
    /// Observe only this prepared owner's exact original member after installation.
    /// The returned Copy facts confer no current Source, object or Ack permission.
    pub fn installed_target(
        &self,
        proposal: &NativeAudioAuthorProposal,
    ) -> Option<mondrian_core::NativeAudioEditorTarget> {
        let serial = self.installed_serial?;
        let member =
            self.proposals.iter().find(|member| member.same_retained_proposal(proposal))?;
        self.locals
            .iter()
            .find(|local| local.current.session_id == member.target().local_session)?
            .bindings
            .selected_record(member)
            .map(|record| record.editor_target(serial))
    }
}

/// Fixed installation facts; the member collection remains owned by prepared.
pub struct NativeAudioTerminalBatchInstallReceipt {
    /// Actual same-Source claim published once for this whole frontier.
    pub claim: mondrian_core::AudioOwnerInstallationClaim,
    /// This first terminal API only preserves the actual existing Sessions.
    pub continuity: NativeAudioParameterHandoffContinuity,
    /// Same incomplete physical observer qualification as the original handoff.
    pub unresolved_factory_owners: usize,
}

fn overflow() -> AudioRuntimeBuildError {
    AudioRuntimeBuildError::ResourceFootprint(crate::AudioResourceFootprintError::ExtentOverflow)
}

fn add(a: usize, b: usize) -> Result<usize, AudioRuntimeBuildError> {
    a.checked_add(b).ok_or_else(overflow)
}

impl AudioProgramRuntime {
    fn terminal_author_batch_identity(
        &self,
        proposals: &[NativeAudioAuthorProposal],
    ) -> Result<(crate::AudioSessionCursorIdentity, NonZeroU64), NativeAudioParameterHandoffError>
    {
        let Some(first) = proposals.first() else {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        };
        if proposals.len()
            > self
                .native_observation_sources()
                .map_err(NativeAudioAuthorAdmissionError::from)?
            || self.native_reprepare.attempt.is_some()
            || self.native_author_scope.is_some()
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        let root = self.session.native_owner_identity();
        let serial = self.native_author_installation_serial()?;
        for (index, proposal) in proposals.iter().enumerate() {
            let target = proposal.target();
            if !proposal.terminal()
                || proposal.sequence() != first.sequence()
                || target.root_plan != root.prepared_plan_id
                || target.root_session != root.session_id
                || target.installed_generation != serial
                || target.insertion == mondrian_core::NativeAudioEditorInsertion::Scope
                || proposals[..index].iter().any(|prior| locator(prior) == locator(proposal))
            {
                return Err(AudioNativeOwnerError::OwnerUnavailable.into());
            }
            self.find_resource_session(crate::AudioSessionCursorIdentity {
                prepared_plan_id: target.local_plan,
                session_id: target.local_session,
            })
            .ok_or(AudioNativeOwnerError::OwnerUnavailable)?
            .retain_native_author_proposal(proposal, root, serial)?;
            // Position alone cannot prove preserved execution (e.g. multiple
            // materializations). This is the actual original Runtime policy.
            if self.native_author_state_entry_required(proposal)? {
                return Err(AudioNativeOwnerError::OwnerUnavailable.into());
            }
        }
        Ok((root, serial))
    }

    /// Prepare one complete, finite terminal frontier on the same live Runtime tree.
    ///
    /// Public member facts are never permission: every item must share its actual
    /// private Hosted outstanding record. Omitted/unpolled peers retain all prior
    /// guards. All source checks precede the first Bind; every source is rechecked
    /// after the last Bind. This method performs no author or Source publication.
    /// A caller must retain this unique owner and exclude another prepared or
    /// reprepare window on the same Root until the original retirement completes.
    pub fn prepare_native_author_terminal_batch(
        &mut self,
        programs: &[NativeAudioAuthorProgram],
        proposals: &[NativeAudioAuthorProposal],
        destination: mondrian_core::AudioOwnerInstallationVerifier,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<PreparedNativeAudioTerminalBatch, NativeAudioParameterHandoffError> {
        if cancellation.is_canceled() {
            return Err(NativeAudioAuthorAdmissionError::Cancelled.into());
        }
        let (old_root, old_serial) = self.terminal_author_batch_identity(proposals)?;
        if programs.is_empty()
            || programs.iter().enumerate().any(|(index, program)| {
                program.sequence != proposals[0].sequence()
                    || programs[..index]
                        .iter()
                        .any(|prior| prior.program.output_id() == program.program.output_id())
            })
        {
            return Err(NativeAudioParameterHandoffError::ProgramMismatch);
        }
        if !self
            .native_installation
            .verifier
            .as_ref()
            .is_some_and(|current| current.same_source(&destination))
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        // Checked, actual-source-count-bounded collection requests precede their
        // allocation. Actual Vec capacities enter the original owner ledger below.
        let requested_members = Layout::array::<NativeAudioAuthorProposal>(proposals.len())
            .map_err(|_| overflow())?
            .size();
        let requested_locators = Layout::array::<NativeAudioEditorLocator>(proposals.len())
            .map_err(|_| overflow())?
            .size();
        self.check_resource_ceiling(
            AudioRuntimeResourceCategory::FixedResidentBytes,
            add(
                self.resource_footprint.fixed_resident_bytes,
                add(requested_members, requested_locators)?,
            )?,
        )?;
        let mut members = Vec::new();
        members
            .try_reserve_exact(proposals.len())
            .map_err(|_| AudioRuntimeBuildError::ResourceAdmissionAllocation)?;
        members.extend(proposals.iter().cloned()); // Share actual bounded content, not opaque-byte copies.
        let mut locators = Vec::new();
        locators
            .try_reserve_exact(proposals.len())
            .map_err(|_| AudioRuntimeBuildError::ResourceAdmissionAllocation)?;
        locators.extend(proposals.iter().map(locator));
        let requested_logical =
            self.requested_terminal_tree_logical_bytes(programs, &members, &locators)?;
        self.check_resource_ceiling(
            AudioRuntimeResourceCategory::PreparedLogicalBytes,
            add(
                self.resource_footprint.prepared_logical_bytes,
                requested_logical,
            )?,
        )?;
        let mut locals = Vec::new();
        let mut context = ParameterBindingTreeContext {
            old_root,
            next_root: old_root,
            serial: old_serial,
            proposal: &members[0],
            cancellation,
        };
        self.prepare_terminal_locals(programs, &members, &locators, &context, &mut locals)?;
        let extra = [
            members.host_allocation().map_err(AudioRuntimeBuildError::from)?,
            locators.host_allocation().map_err(AudioRuntimeBuildError::from)?,
        ];
        let (resources, unresolved) = self.admit_native_author_plan_resources(&locals, &extra)?;
        drop(locators);
        let (old_logical, new_logical) = resources.logical_role_weights();
        if new_logical > requested_logical {
            return Err(AudioRuntimeBuildError::InvalidResourceReplacement.into());
        }
        let mut cursor = 0;
        let footprint = self.prepare_parameter_footprints(&mut locals, &mut cursor)?;
        if cursor != locals.len() || footprint != resources.footprint() {
            return Err(AudioRuntimeBuildError::InvalidResourceReplacement.into());
        }
        context.next_root = locals[0].next_identity();
        let mut cursor = 0;
        self.visit_terminal_bindings(
            &mut locals,
            &mut cursor,
            &context,
            &mut |session, local, context| {
                session.prepare_terminal_author_bindings(&mut local.bindings, context, &members)?;
                Ok(())
            },
        )?;
        self.validate_terminal_tree(&mut locals, &context, &members)?;
        let logical_fee =
            self.prepare_native_plan_logical_fee(old_logical, new_logical, footprint)?;
        let mut prepared = PreparedNativeAudioTerminalBatch {
            old_root,
            old_serial,
            proposals: members,
            destination,
            locals,
            resources,
            unresolved_factory_owners: unresolved,
            installed_serial: None,
            retired_claim: None,
            retired_verifier: None,
            logical_fee,
        };
        prepared.logical_fee.enroll()?;
        Ok(prepared)
    }

    fn terminal_replacement_program<'a>(
        &self,
        programs: &'a [NativeAudioAuthorProgram],
        members: &[NativeAudioAuthorProposal],
    ) -> Result<Option<&'a Arc<crate::CompiledAudioProgram>>, NativeAudioParameterHandoffError>
    {
        if self.sequence_id != members[0].sequence() {
            return Ok(None);
        }
        let current = self.session.resource_plan().program();
        let next = &programs
            .iter()
            .find(|program| program.program.output_id() == current.output_id())
            .ok_or(NativeAudioParameterHandoffError::ProgramMismatch)?
            .program;
        let identity = self.session.native_owner_identity();
        // A selected delivery needs an installation receipt even when the
        // canonical edit is a no-op. Other copies only swap changed plans.
        Ok((current != next.as_ref()
            || members.iter().any(|p| p.target().local_session == identity.session_id))
        .then_some(next))
    }

    fn requested_terminal_tree_logical_bytes(
        &self,
        programs: &[NativeAudioAuthorProgram],
        members: &[NativeAudioAuthorProposal],
        locators: &[NativeAudioEditorLocator],
    ) -> Result<usize, NativeAudioParameterHandoffError> {
        let mut bytes = match self.terminal_replacement_program(programs, members)? {
            Some(program) => self
                .session
                .resource_plan()
                .requested_terminal_author_logical_bytes(program, locators)?,
            None => 0,
        };
        for source in self.sources.entries.values() {
            if let RuntimeSource::Nested(nested) = source {
                bytes = add(
                    bytes,
                    nested
                        .runtime
                        .requested_terminal_tree_logical_bytes(programs, members, locators)?,
                )?;
            }
        }
        Ok(bytes)
    }

    fn prepare_terminal_locals(
        &mut self,
        programs: &[NativeAudioAuthorProgram],
        members: &[NativeAudioAuthorProposal],
        locators: &[NativeAudioEditorLocator],
        tree: &ParameterBindingTreeContext<'_>,
        locals: &mut Vec<LocalReplacement>,
    ) -> Result<(), NativeAudioParameterHandoffError> {
        if self.native_reprepare.attempt.is_some() || self.native_author_scope.is_some() {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        let current = self.session.native_owner_identity();
        self.session.preflight_terminal_author_sources(
            terminal_local_context(tree, current, current),
            members,
        )?;
        let plan = self
            .terminal_replacement_program(programs, members)?
            .map(|program| {
                self.session
                    .prepare_terminal_author_parameter_plan(Arc::clone(program), locators)
            })
            .transpose()?;
        locals.push(LocalReplacement {
            current,
            plan,
            bindings: self.session.allocate_parameter_native_bindings(),
            footprint: self.resource_footprint,
        });
        for source in self.sources.entries.values_mut() {
            if let RuntimeSource::Nested(nested) = source {
                nested
                    .runtime
                    .prepare_terminal_locals(programs, members, locators, tree, locals)?;
            }
        }
        Ok(())
    }

    fn visit_terminal_bindings(
        &mut self,
        locals: &mut [LocalReplacement],
        cursor: &mut usize,
        tree: &ParameterBindingTreeContext<'_>,
        visit: &mut impl FnMut(
            &mut AudioRenderSession,
            &mut LocalReplacement,
            ParameterNativeBindingContext<'_>,
        ) -> Result<(), NativeAudioParameterHandoffError>,
    ) -> Result<(), NativeAudioParameterHandoffError> {
        let local = locals.get_mut(*cursor).ok_or(AudioNativeOwnerError::OwnerUnavailable)?;
        if local.current != self.session.native_owner_identity()
            || self.native_reprepare.attempt.is_some()
            || self.native_author_scope.is_some()
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        let context = terminal_local_context(tree, local.current, local.next_identity());
        visit(&mut self.session, local, context)?;
        *cursor += 1;
        for source in self.sources.entries.values_mut() {
            if let RuntimeSource::Nested(nested) = source {
                nested.runtime.visit_terminal_bindings(locals, cursor, tree, visit)?;
            }
        }
        Ok(())
    }

    fn validate_terminal_tree(
        &mut self,
        locals: &mut [LocalReplacement],
        tree: &ParameterBindingTreeContext<'_>,
        members: &[NativeAudioAuthorProposal],
    ) -> Result<(), NativeAudioParameterHandoffError> {
        let mut cursor = 0;
        self.visit_terminal_bindings(locals, &mut cursor, tree, &mut |session, local, context| {
            session.validate_terminal_author_bindings(&local.bindings, context, members)?;
            if let Some(plan) = &local.plan {
                session.validate_terminal_parameter_plan_swap(plan, members, &local.bindings)?;
            }
            Ok(())
        })?;
        if cursor != locals.len()
            || members.iter().any(|member| {
                !locals
                    .iter()
                    .find(|local| local.current.session_id == member.target().local_session)
                    .is_some_and(|local| local.bindings.selected_record(member).is_some())
            })
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        Ok(())
    }

    /// Publish exactly one already prepared terminal frontier using the original
    /// same-Source authorization. All SDK checks occur before the Source guard;
    /// the guard contains no allocation, SDK call, owner Drop or fallible Result.
    /// This is not a canonical author publication or a native acknowledgement.
    pub fn install_native_author_terminal_batch(
        &mut self,
        prepared: &mut PreparedNativeAudioTerminalBatch,
        authorization: &mut mondrian_core::AudioOwnerRuntimeInstallationAuthorization,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<NativeAudioTerminalBatchInstallReceipt, NativeAudioParameterHandoffError> {
        self.install_native_author_terminal_batch_with_commit_guard(
            prepared,
            authorization,
            cancellation,
            || Ok(()),
        )
        .map(|(receipt, ())| receipt)
    }

    /// Recheck under the caller's original Runtime mutex, then acquire its real
    /// canonical commit guard. SDK calls and allocation precede acquire; one
    /// final atomic cancellation check follows it before Source commit. The
    /// returned guard remains alive for the adapter's same
    /// metadata publication; it must end before native Ack or owner retirement.
    /// A failed acquire/Source CAS leaves prepared and every prefix with its owner.
    pub fn install_native_author_terminal_batch_with_commit_guard<G>(
        &mut self,
        prepared: &mut PreparedNativeAudioTerminalBatch,
        authorization: &mut mondrian_core::AudioOwnerRuntimeInstallationAuthorization,
        cancellation: &ExecutionCancellationToken,
        acquire: impl FnOnce() -> Result<G, NativeAudioParameterHandoffError>,
    ) -> Result<(NativeAudioTerminalBatchInstallReceipt, G), NativeAudioParameterHandoffError> {
        if cancellation.is_canceled() {
            return Err(NativeAudioAuthorAdmissionError::Cancelled.into());
        }
        if prepared.installed_serial.is_some()
            || prepared.retired_claim.is_some()
            || prepared.retired_verifier.is_some()
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        let (root, serial) = self.terminal_author_batch_identity(&prepared.proposals)?;
        if root != prepared.old_root
            || serial != prepared.old_serial
            || prepared.resources.current_root() != root
            || prepared.locals[0].current != root
        {
            return Err(AudioNativeOwnerError::OwnerUnavailable.into());
        }
        let context = ParameterBindingTreeContext {
            old_root: root,
            next_root: prepared.locals[0].next_identity(),
            serial,
            proposal: &prepared.proposals[0],
            cancellation,
        };
        self.validate_terminal_tree(&mut prepared.locals, &context, &prepared.proposals)?;
        let footprint = prepared.resources.footprint();
        if prepared.locals[0].footprint != footprint {
            return Err(AudioRuntimeBuildError::InvalidResourceReplacement.into());
        }
        let fee_retirement =
            self.prepare_native_plan_fee_retirement(&prepared.logical_fee, footprint)?;
        let next_verifier = prepared.destination.clone();
        if cancellation.is_canceled() {
            return Err(NativeAudioAuthorAdmissionError::Cancelled.into());
        }
        let guard = acquire()?;
        // Acquiring a real author fence may block or cancel this work. The
        // Source CAS, not the preceding SDK preflight, is the irreversible seam.
        if cancellation.is_canceled() {
            return Err(NativeAudioAuthorAdmissionError::Cancelled.into());
        }
        let commit = authorization.begin_commit(&prepared.destination)?;
        let mut cursor = 0;
        self.swap_parameter_plans(&mut prepared.locals, &mut cursor);
        prepared.logical_fee.retire(fee_retirement);
        prepared.retired_verifier = self.native_installation.verifier.replace(next_verifier);
        let generation = commit.generation();
        let mut cursor = 0;
        self.publish_parameter_bindings(&prepared.locals, &mut cursor, generation);
        let claim = commit.commit();
        prepared.retired_claim = self.native_installation.claim.replace(claim.clone());
        prepared.installed_serial = Some(generation);
        self.refresh_native_entry_context();
        Ok((
            NativeAudioTerminalBatchInstallReceipt {
                claim,
                continuity: NativeAudioParameterHandoffContinuity::Preserved,
                unresolved_factory_owners: prepared.unresolved_factory_owners,
            },
            guard,
        ))
    }
}

fn terminal_local_context<'a>(
    tree: &ParameterBindingTreeContext<'a>,
    current: crate::AudioSessionCursorIdentity,
    next: crate::AudioSessionCursorIdentity,
) -> ParameterNativeBindingContext<'a> {
    ParameterNativeBindingContext {
        current_root: tree.old_root,
        current_local: current,
        next_root: tree.next_root,
        next_local: next,
        installed_serial: tree.serial,
        proposal: tree.proposal,
        cancellation: tree.cancellation,
    }
}

#[cfg(test)]
mod transfer_contract {
    use super::*;

    #[test]
    fn prepared_terminal_batch_is_owned_send_sync_without_runtime_borrow() {
        fn owned<T: Send + Sync + 'static>() {}
        owned::<PreparedNativeAudioTerminalBatch>();
        owned::<PreparedNativeAudioParameterHandoff>();
    }
}
