//! Prepared finite storage and the same Hosted instance's exclusive Note ledger.

use super::note_ledger::{
    InputPortBinding, LedgerError, LedgerOrigin, NoteEnd, NoteLedger, NoteOn, NoteRestartEntry,
    ScoreNoteOccurrence,
};
use super::*;
use crate::render::{AudioExecutionBlock, NoteRenderSpan};
use crate::schedule::{PreparedNotePhase, PreparedNoteScore, ScheduledNoteEvent};
use crate::{
    AudioGeneratedEvent, AudioGeneratedNotePayload, AudioNoteEndEvent, AudioNoteEvent,
    AudioNoteInputPayload, AudioProcessorEvent, AudioProcessorNoteInputContract,
};
use mondrian_core::AudioSampleLoop;

const NO_EXPRESSION_INPUT: u16 = u16::MAX;
pub(super) struct HostedNoteState {
    pub(super) ledger: NoteLedger,
    pub(super) inputs: Vec<AudioProcessorEvent>,
    pub(super) ends: Vec<AudioNoteEndEvent>,
    input_limit: usize,
    pub(super) end_limit: usize,
    pub(super) ports: usize,
    pub(super) output_refused: bool,
    // One entry transaction only; included in storage_bytes through size_of<Self>().
    pending_entry: Option<PendingNoteEntry>,
    // Set only by committed same-child reprepare. The existing ledger retains
    // the prior producer and Note ID namespace until successful fresh entry.
    restart_entry: Option<NoteRestartEntry>,
}

// Not Clone/Copy: capture only from a currently Installed owner, before revoke.
pub(super) struct PendingNoteEntry {
    lease: crate::AudioNativeProcessorOwnerLease,
    object: crate::NativeAudioObjectObservation,
    entry: AudioStateEntry,
}

pub(super) struct ConfirmedNoteProducerReplacement {
    prior: LedgerOrigin,
    next: LedgerOrigin,
}

impl ConfirmedNoteProducerReplacement {
    pub(super) fn into_origins(self) -> (LedgerOrigin, LedgerOrigin) {
        (self.prior, self.next)
    }
}

impl PendingNoteEntry {
    fn capture(
        instance: &HostedProcessorInstance,
        entry: AudioStateEntry,
        context: &crate::native_runtime_owner::NativeStateEntryBindingContext,
        local: crate::AudioSessionCursorIdentity,
    ) -> Result<Self, AudioProcessorHostError> {
        let actual = origin(instance)?;
        let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, .. } =
            instance.native_binding
        else {
            unreachable!("origin checked installed owner")
        };
        let captured = Self { lease, object: actual.object, entry };
        captured.validate(
            entry,
            &instance.notes.as_ref().expect("Note origin").ledger,
            context,
            local,
        )?;
        Ok(captured)
    }

    fn prior(&self) -> LedgerOrigin {
        LedgerOrigin {
            address: self.lease.address(),
            binding: self.lease.binding(),
            object: self.object,
        }
    }

    fn validate(
        &self,
        entry: AudioStateEntry,
        ledger: &NoteLedger,
        context: &crate::native_runtime_owner::NativeStateEntryBindingContext,
        local: crate::AudioSessionCursorIdentity,
    ) -> Result<(), AudioProcessorHostError> {
        if self.entry != entry
            || ledger.origin() != Some(self.prior())
            || self.lease.address().root != context.root
            || self.lease.address().local != local
            || self.lease.installed_root_serial() != context.claim.generation()
        {
            return Err(refusal(
                "Note entry transaction no longer matches its installed owner",
            ));
        }
        Ok(())
    }

    fn confirm(
        self,
        next: LedgerOrigin,
        next_lease: crate::AudioNativeProcessorOwnerLease,
    ) -> Result<ConfirmedNoteProducerReplacement, AudioProcessorHostError> {
        let prior = self.prior();
        if next.address.root != prior.address.root
            || next.address.local != prior.address.local
            || next.address.occurrence != prior.address.occurrence
            || next.address.epoch != Some(self.entry.epoch)
            || next.address.epoch == prior.address.epoch
            || next.binding == prior.binding
            || next_lease.installed_root_serial() != self.lease.installed_root_serial()
            || next.object.process_id() != prior.object.process_id()
            || next.object.object_serial() <= prior.object.object_serial()
        {
            return Err(refusal(
                "Note entry did not bind the confirmed fresh producer",
            ));
        }
        Ok(ConfirmedNoteProducerReplacement { prior, next })
    }
}

pub(super) fn refusal(reason: &'static str) -> AudioProcessorHostError {
    AudioProcessorHostError::NoteExecutionRefused(reason)
}

pub(super) fn ledger_refusal(error: LedgerError) -> AudioProcessorHostError {
    refusal(match error {
        LedgerError::InputCapacity => "Note input event capacity",
        LedgerError::RecordCapacity => "retained Note record capacity",
        LedgerError::VoiceCapacity => "live/releasing Note voice capacity",
        LedgerError::NativeIdExhausted => "native Note ID namespace exhausted",
        LedgerError::UnboundOrigin | LedgerError::UnenteredOrigin => {
            "Note origin is not entered/bound"
        }
        LedgerError::StaleOrigin => "stale Note operation origin",
        LedgerError::InvalidOnAddress | LedgerError::InvalidEndAddress => "invalid Note address",
        LedgerError::WildcardEndIdUnsupported => "wildcard End ID is unsupported",
        LedgerError::DuplicateAuthorNote => "duplicate authored Note On",
        LedgerError::UnknownAuthorNote => "Off has no retained original On",
        LedgerError::OffPortMismatch => "Off changed its original input port",
        LedgerError::OffAlreadyDelivered => "Off was already delivered",
        LedgerError::StorageExtentOverflow | LedgerError::StorageAllocation => {
            "Note storage unavailable"
        }
        LedgerError::DifferentProducer => "Note producer object changed",
        LedgerError::DifferentCursorOrOccurrence => "Note occurrence/cursor changed",
        LedgerError::UnchangedEpoch => "cold Note entry did not change epoch",
        LedgerError::WrongCompletionPolicy => "unexpected Note completion policy",
        LedgerError::OffTupleMismatch => "successful Off changed its original tuple",
        LedgerError::AmbiguousGeneratedExpression => {
            "generated expression has multiple exact active addresses"
        }
    })
}

fn reserve<T>(count: usize) -> Result<Vec<T>, AudioProcessorHostError> {
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(count)
        .map_err(|_| refusal("Note storage unavailable"))?;
    if storage.capacity() != count {
        return Err(refusal("Note allocation exceeds admitted capacity"));
    }
    Ok(storage)
}

#[derive(Clone, Copy)]
struct EnteredNoteWindow {
    origin: LedgerOrigin,
    first_sample: i64,
}

impl HostedNoteState {
    pub(super) fn visit_storage<'a>(
        &'a self,
        visitor: &mut dyn FnMut(
            crate::AudioProcessorFactoryStorageBorrow<'a>,
        ) -> Result<(), crate::AudioProcessorFactoryStorageError>,
    ) -> Result<(), crate::AudioProcessorFactoryStorageError> {
        use crate::AudioProcessorFactoryStorageBorrow as Storage;
        self.ledger.visit_record_storage(visitor)?;
        visitor(Storage::complete(&self.inputs)?)?;
        visitor(Storage::complete(&self.ends)?)
    }
    pub(super) fn storage_bytes(
        contract: &AudioProcessorNoteInputContract,
    ) -> Result<usize, crate::AudioResourceFootprintError> {
        use crate::AudioResourceFootprintError::ExtentOverflow;
        if contract.ports.is_empty() {
            return Ok(0);
        }
        let limits = contract.limits;
        let records =
            NoteLedger::layout_bytes(limits.retained_records).map_err(|_| ExtentOverflow)?;
        let payload = std::alloc::Layout::array::<AudioProcessorEvent>(limits.input_events)
            .map_err(|_| ExtentOverflow)?
            .size()
            .checked_add(
                std::alloc::Layout::array::<AudioNoteEndEvent>(limits.output_ends)
                    .map_err(|_| ExtentOverflow)?
                    .size(),
            )
            .ok_or(ExtentOverflow)?;
        // Ledger header is included in HostedNoteState; count its payload once.
        records
            .checked_sub(size_of::<NoteLedger>())
            .and_then(|bytes| bytes.checked_add(size_of::<Self>()))
            .and_then(|bytes| bytes.checked_add(payload))
            .ok_or(ExtentOverflow)
    }

    pub(super) fn prepare(
        contract: &AudioProcessorNoteInputContract,
    ) -> Result<Option<Box<Self>>, AudioProcessorHostError> {
        if contract.ports.is_empty() {
            return Ok(None);
        }
        let limits = contract.limits;
        Ok(Some(Box::new(Self {
            ledger: NoteLedger::prepare_with_ports(
                limits.retained_records,
                limits.live_voices,
                std::array::from_fn(|index| contract.ports.get(index).map(|port| port.completion)),
            )
            .map_err(ledger_refusal)?,
            inputs: reserve(limits.input_events)?,
            ends: reserve(limits.output_ends)?,
            input_limit: limits.input_events,
            end_limit: limits.output_ends,
            ports: contract.ports.len(),
            output_refused: false,
            pending_entry: None,
            restart_entry: None,
        })))
    }

    pub(super) fn admits_retained_restart(&self, origin: LedgerOrigin) -> bool {
        self.pending_entry.is_none()
            && self.restart_entry.is_none()
            && self.ledger.origin() == Some(origin)
    }

    pub(super) fn admits_cold_restart(&self) -> bool {
        self.pending_entry.is_none()
            && self.restart_entry.is_none()
            && self.ledger.origin().is_none()
    }

    pub(super) fn requires_note_reentry_proof(&self) -> bool {
        self.ledger.origin().is_some() && self.restart_entry.is_none()
    }

    #[cfg(test)]
    fn preflight(
        &self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        origin: LedgerOrigin,
        start: i64,
        frames: usize,
        priming_frames: usize,
        block_frames: usize,
    ) -> Result<(), AudioProcessorHostError> {
        if frames.saturating_sub(priming_frames) > block_frames {
            return Err(refusal("invalid prospective Note block partition"));
        }
        self.preflight_span(
            score,
            processor_slot,
            Some(origin),
            crate::render::NoteRenderSpan {
                public_start: self.ledger.public_cutoff().map_err(ledger_refusal)?,
                execution_start: start,
                frames,
                priming_frames,
                block_frames,
                public_block_frames: block_frames,
            },
        )
    }

    fn preflight_span(
        &self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        origin: Option<LedgerOrigin>,
        span: crate::render::NoteRenderSpan,
    ) -> Result<(), AudioProcessorHostError> {
        let start = span.execution_start;
        let end = start
            .checked_add(i64::try_from(span.frames).map_err(|_| refusal("Note window overflow"))?)
            .ok_or_else(|| refusal("Note window overflow"))?;
        if span.block_frames == 0
            || span.public_block_frames == 0
            || span.priming_frames > span.frames
        {
            return Err(refusal("invalid prospective Note block partition"));
        }
        let cutoff = match origin {
            Some(_) => self.ledger.public_cutoff().map_err(ledger_refusal)?,
            None => span.public_start,
        };
        let events = score.playback_window(start..end, cutoff, None).map_err(refusal)?;
        let first_public_call = span.priming_frames.div_ceil(span.block_frames);
        self.preflight_events(
            score,
            processor_slot,
            events,
            origin.map(|origin| EnteredNoteWindow { origin, first_sample: start }),
            |sample| {
                let relative =
                    usize::try_from(sample - start).map_err(|_| refusal("Note window overflow"))?;
                if relative < span.priming_frames {
                    Ok(relative / span.block_frames)
                } else {
                    Ok(first_public_call
                        + (relative - span.priming_frames) / span.public_block_frames)
                }
            },
        )
    }

    /// Both an entered window and the initial chased batch use the same
    /// per-call input and occupancy rules. Only the entered window can refer
    /// to pitch/port records carried from a previous successful Process call.
    fn preflight_events(
        &self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        events: impl Iterator<Item = ScheduledNoteEvent>,
        entered: Option<EnteredNoteWindow>,
        call_for: impl Fn(i64) -> Result<usize, AudioProcessorHostError>,
    ) -> Result<(), AudioProcessorHostError> {
        self.preflight_sequence(score, processor_slot, entered, |visit| {
            for event in events {
                visit(call_for(event.execution_sample)?, event)?;
            }
            Ok(())
        })
    }

    fn preflight_loop_span(
        &self,
        schedule: &PreparedAudioSchedule,
        processor_slot: usize,
        origin: Option<LedgerOrigin>,
        span: NoteRenderSpan,
        delay: usize,
        sample_loop: AudioSampleLoop,
    ) -> Result<(), AudioExecutionError> {
        let start = subtract_signal_delay(span.execution_start, delay)?;
        let cutoff = match origin {
            Some(_) => self.ledger.public_cutoff().map_err(ledger_refusal)?,
            None => span.public_start,
        };
        if span.block_frames == 0
            || span.public_block_frames == 0
            || span.priming_frames > span.frames
        {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let graph = AudioExecutionBlock::new(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: span.execution_start,
                frames: span.frames,
            },
            Some(sample_loop),
        );
        self.preflight_sequence(
            &schedule.notes,
            processor_slot,
            origin.map(|origin| EnteredNoteWindow { origin, first_sample: start }),
            |visit| {
                let mut offset = 0;
                let mut call = 0;
                while offset < span.frames {
                    let (phase_end, block_frames) = if offset < span.priming_frames {
                        (span.priming_frames, span.block_frames)
                    } else {
                        (span.frames, span.public_block_frames)
                    };
                    let block_end = offset + block_frames.min(phase_end - offset);
                    while offset < block_end {
                        let block = graph
                            .part(offset..block_end)
                            .and_then(|block| block.prefix(schedule))
                            .map_err(|_| refusal("invalid compensated Note graph span"))?;
                        let signal = subtract_signal_delay(block.request.start_sample, delay)
                            .map_err(|_| refusal("Note window overflow"))?;
                        let frames = block.request.frames;
                        let end = crate::render::checked_advance_sample(signal, frames)
                            .map_err(|_| refusal("Note window overflow"))?;
                        let events = schedule
                            .notes
                            .playback_window(signal..end, cutoff, Some(sample_loop))
                            .map_err(refusal)?;
                        for event in events {
                            visit(call, event)?;
                        }
                        call += 1;
                        offset += frames;
                    }
                }
                Ok(())
            },
        )?;
        Ok(())
    }

    fn preflight_sequence(
        &self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        entered: Option<EnteredNoteWindow>,
        enumerate: impl FnOnce(
            &mut dyn FnMut(usize, ScheduledNoteEvent) -> Result<(), AudioProcessorHostError>,
        ) -> Result<(), AudioProcessorHostError>,
    ) -> Result<(), AudioProcessorHostError> {
        let mut records = entered.map_or(0, |_| self.ledger.retained_record_count());
        let mut peak = records;
        let mut total_ons = 0usize;
        let mut native_ons = 0usize;
        let mut call = None;
        let (mut ons, mut offs, mut inputs) = (0usize, 0usize, 0usize);
        enumerate(&mut |next_call, scheduled| {
            let event = scheduled.event;
            let target = &score.targets()[event.target_slot];
            if target.processor_slot != processor_slot {
                return Ok(());
            }
            if event.channel >= target.channel_count
                || Some(target.completion) != self.ledger.completion_policy(target.port_index)
            {
                return Err(refusal(
                    "Note channel or completion differs from admitted contract",
                ));
            }
            if call != Some(next_call) {
                // Only the prior successful DSP call can retire key/Off pairs.
                // Native End callbacks give no prospective capacity credit.
                let pending =
                    records.checked_add(ons).ok_or_else(|| refusal("Note window overflow"))?;
                peak = peak.max(pending);
                records = pending
                    .checked_sub(offs)
                    .ok_or_else(|| refusal("Off has no retained original On"))?;
                call = Some(next_call);
                (ons, offs, inputs) = (0, 0, 0);
            }
            inputs += 1
                + event.initial_expressions.iter().flatten().count()
                + score.onset_modulation(event).count();
            if inputs > self.input_limit {
                return Err(refusal("Note input event capacity"));
            }
            let port = InputPortBinding {
                stable_id: target.native_port_id,
                index: target.port_index as i16,
            };
            let occurrence = ScoreNoteOccurrence {
                author_id: event.note_id,
                iteration: scheduled.iteration,
            };
            match event.phase {
                PreparedNotePhase::On => {
                    if let Some(window) = entered {
                        self.ledger
                            .preflight_on_identity(
                                window.origin,
                                NoteOn {
                                    occurrence,
                                    port,
                                    channel: i16::from(event.channel),
                                    key: i16::from(event.key),
                                },
                            )
                            .map_err(ledger_refusal)?;
                    }
                    ons = ons.checked_add(1).ok_or_else(|| refusal("Note window overflow"))?;
                    total_ons =
                        total_ons.checked_add(1).ok_or_else(|| refusal("Note window overflow"))?;
                    native_ons += usize::from(!target.completion.completes_on_off_block());
                }
                PreparedNotePhase::Expression(_) | PreparedNotePhase::ParameterModulation(_) => {
                    if let Some(window) = entered
                        && scheduled.on_execution_sample < window.first_sample
                    {
                        self.ledger
                            .expression_address(window.origin, occurrence, port)
                            .map_err(ledger_refusal)?;
                    }
                }
                PreparedNotePhase::Off => {
                    // Mutual paired IR proves a same-window On's original tuple.
                    // An older effective On must still exist in the sole ledger.
                    if let Some(window) = entered
                        && scheduled.on_execution_sample < window.first_sample
                    {
                        let original = self
                            .ledger
                            .preflight_off(window.origin, occurrence, port)
                            .map_err(ledger_refusal)?;
                        if original.channel != i16::from(event.channel)
                            || original.key != i16::from(event.key)
                        {
                            return Err(refusal("successful Off changed its original tuple"));
                        }
                    }
                    if target.completion.completes_on_off_block() {
                        offs =
                            offs.checked_add(1).ok_or_else(|| refusal("Note window overflow"))?;
                    }
                }
            }
            Ok(())
        })?;
        peak = peak.max(records.checked_add(ons).ok_or_else(|| refusal("Note window overflow"))?);
        match entered {
            Some(window) => {
                self.ledger.preflight_window_peak(window.origin, peak, total_ons, native_ons)
            }
            None => self.ledger.preflight_cold_window_peak(peak, total_ons, native_ons),
        }
        .map_err(ledger_refusal)
    }

    #[cfg(test)]
    pub(super) fn prepare_admitted_block(
        &mut self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        origin: LedgerOrigin,
        request: AudioRenderRequest,
    ) -> Result<(), AudioProcessorHostError> {
        self.prepare_block(
            score,
            processor_slot,
            origin,
            request,
            request.start_sample,
            None,
            &[],
            &[],
            &[],
        )
    }

    pub(super) fn prepare_block(
        &mut self,
        score: &PreparedNoteScore,
        processor_slot: usize,
        origin: LedgerOrigin,
        request: AudioRenderRequest,
        execution_start: i64,
        sample_loop: Option<AudioSampleLoop>,
        generated: &[super::generated_notes::QueuedNote],
        routes: &[crate::schedule::PreparedGeneratedNoteRoute],
        ports: &[crate::AudioProcessorNoteInputPort],
    ) -> Result<(), AudioProcessorHostError> {
        self.inputs.clear();
        self.ends.clear();
        self.output_refused = false;
        let end = request
            .start_sample
            .checked_add(request.frames as i64)
            .ok_or_else(|| refusal("Note window overflow"))?;
        let cutoff = self.ledger.public_cutoff().map_err(ledger_refusal)?;
        let mut generated = generated.chunk_by(|a, b| a.due == b.due).peekable();
        let events = score
            .playback_window(request.start_sample..end, cutoff, sample_loop)
            .map_err(refusal)?;
        for scheduled in events {
            let event = scheduled.event;
            let target = &score.targets()[event.target_slot];
            if target.processor_slot != processor_slot {
                continue;
            }
            let score_offset = scheduled.execution_sample - request.start_sample;
            // Each source already owns the order of its same-sample events.
            // At a tie, finish the score's events before the generated batch.
            while generated
                .peek()
                .is_some_and(|sample| sample[0].due - execution_start < score_offset)
            {
                self.deliver_generated_sample(
                    processor_slot,
                    origin,
                    execution_start,
                    routes,
                    ports,
                    generated.next().expect("peeked generated Note"),
                )?;
            }
            if event.channel >= target.channel_count
                || Some(target.completion) != self.ledger.completion_policy(target.port_index)
            {
                return Err(refusal(
                    "Note channel or completion differs from admitted contract",
                ));
            }
            let modulations = score.onset_modulation(event);
            let required = 1
                + event.initial_expressions.iter().flatten().count()
                + score.onset_modulation(event).count();
            if self.input_limit - self.inputs.len() < required {
                return Err(refusal("Note input event capacity"));
            }
            let port = InputPortBinding {
                stable_id: target.native_port_id,
                index: target.port_index as i16,
            };
            let occurrence = ScoreNoteOccurrence {
                author_id: event.note_id,
                iteration: scheduled.iteration,
            };
            let tuple = match event.phase {
                PreparedNotePhase::On => self.ledger.commit_on(
                    origin,
                    NoteOn {
                        occurrence,
                        port,
                        channel: i16::from(event.channel),
                        key: i16::from(event.key),
                    },
                ),
                PreparedNotePhase::Off => self.ledger.commit_off(origin, occurrence, port),
                PreparedNotePhase::Expression(_) | PreparedNotePhase::ParameterModulation(_) => {
                    let Some(tuple) = self
                        .ledger
                        .expression_address(origin, occurrence, port)
                        .map_err(ledger_refusal)?
                    else {
                        continue;
                    };
                    Ok(tuple)
                }
            }
            .map_err(ledger_refusal)?;
            let input = AudioNoteEvent {
                ump_group: tuple.ump_group,
                sample_offset: score_offset as u32,
                payload: match event.phase {
                    PreparedNotePhase::Off => crate::AudioNoteInputPayload::Off(event.velocity),
                    PreparedNotePhase::On => crate::AudioNoteInputPayload::On(event.velocity),
                    PreparedNotePhase::Expression(kind) => {
                        crate::AudioNoteInputPayload::from_expression(kind, event.velocity)
                    }
                    PreparedNotePhase::ParameterModulation(lane) => {
                        crate::AudioNoteInputPayload::ParameterModulation {
                            lane,
                            amount: event.velocity,
                        }
                    }
                },
                port_index: tuple.port_index as u16,
                channel: tuple.channel as u8,
                key: tuple.key as u8,
                native_note_id: tuple.native_id,
            };
            self.inputs.push(input.into());
            use mondrian_timeline::audio::AudioNoteExpressionKind;
            for (kind, value) in
                AudioNoteExpressionKind::ALL.into_iter().zip(event.initial_expressions)
            {
                if let Some(value) = value {
                    self.inputs.push(AudioProcessorEvent::Note(AudioNoteEvent {
                        payload: crate::AudioNoteInputPayload::from_expression(kind, value),
                        ..input
                    }));
                }
            }
            self.inputs.extend(
                modulations
                    .map(|payload| AudioProcessorEvent::Note(AudioNoteEvent { payload, ..input })),
            );
        }
        for sample in generated {
            self.deliver_generated_sample(
                processor_slot,
                origin,
                execution_start,
                routes,
                ports,
                sample,
            )?;
        }
        Ok(())
    }

    fn deliver_generated_sample(
        &mut self,
        processor_slot: usize,
        origin: LedgerOrigin,
        execution_start: i64,
        routes: &[crate::schedule::PreparedGeneratedNoteRoute],
        ports: &[crate::AudioProcessorNoteInputPort],
        sample: &[super::generated_notes::QueuedNote],
    ) -> Result<(), AudioProcessorHostError> {
        use mondrian_timeline::audio::AudioNoteExpressionKind;
        // Preserve edge order. An expression at the onset sample applies even
        // when the producer submitted it before that onset in its callback.
        for note in sample.iter().filter(|note| {
            note.event.note().and_then(|note| note.payload.expression_kind()).is_none()
        }) {
            self.deliver_generated(
                processor_slot,
                origin,
                execution_start,
                routes,
                ports,
                note,
                &mut [],
            )?;
        }
        let mut expressions = sample
            .iter()
            .filter_map(|note| {
                note.event
                    .note()
                    .and_then(|event| event.payload.expression_kind())
                    .map(|kind| (note, kind))
            })
            .peekable();
        if expressions.peek().is_some() {
            let mut pressure = [NO_EXPRESSION_INPUT; crate::AUDIO_NOTE_RECORDS];
            let mut tuning = [NO_EXPRESSION_INPUT; crate::AUDIO_NOTE_RECORDS];
            for (note, kind) in expressions {
                let input_by_voice = match kind {
                    AudioNoteExpressionKind::Pressure => &mut pressure,
                    AudioNoteExpressionKind::Tuning => &mut tuning,
                };
                self.deliver_generated(
                    processor_slot,
                    origin,
                    execution_start,
                    routes,
                    ports,
                    note,
                    input_by_voice,
                )?;
            }
        }
        Ok(())
    }

    fn deliver_generated(
        &mut self,
        processor_slot: usize,
        origin: LedgerOrigin,
        execution_start: i64,
        routes: &[crate::schedule::PreparedGeneratedNoteRoute],
        ports: &[crate::AudioProcessorNoteInputPort],
        note: &super::generated_notes::QueuedNote,
        input_by_voice: &mut [u16],
    ) -> Result<(), AudioProcessorHostError> {
        let route = routes
            .get(note.route)
            .filter(|route| route.target_processor == processor_slot)
            .ok_or_else(|| refusal("generated Note changed its prepared target"))?;
        let port = ports
            .get(usize::from(route.target_port))
            .ok_or_else(|| refusal("generated Note changed its prepared target port"))?;
        let offset = note
            .due
            .checked_sub(execution_start)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| refusal("generated Note left its target execution window"))?;
        let source = match note.event {
            AudioGeneratedEvent::Channel(event) => {
                if event.channel >= port.channel_count
                    || !port.channel_input.accepts_group(event.ump_group)
                {
                    return Err(refusal(
                        "generated channel event exceeds the prepared input capability",
                    ));
                }
                if self.inputs.len() == self.input_limit {
                    return Err(refusal("performance input event capacity"));
                }
                self.inputs.push(AudioProcessorEvent::Channel(crate::AudioChannelEvent {
                    sample_offset: offset,
                    port_index: route.target_port,
                    ..event
                }));
                return Ok(());
            }
            AudioGeneratedEvent::Note(note) => note,
        };
        if !source.matches_channel_extent(port.channel_count)
            || !port.completion.accepts_ump_group(source.ump_group)
        {
            return Err(refusal(
                "generated Note exceeds target channel or UMP group extent",
            ));
        }
        let binding = InputPortBinding {
            stable_id: port.native_id,
            index: route.target_port as i16,
        };
        let payload = source.payload.into_input();
        let native_event = |tuple: super::note_ledger::NativeNoteTuple, payload| {
            AudioProcessorEvent::Note(AudioNoteEvent {
                ump_group: tuple.ump_group,
                sample_offset: offset,
                payload,
                port_index: route.target_port,
                channel: tuple.channel as u8,
                key: tuple.key as u8,
                native_note_id: tuple.native_id,
            })
        };
        if matches!(
            source.payload,
            AudioGeneratedNotePayload::ReleaseMatching(_)
                | AudioGeneratedNotePayload::ChokeMatching
        ) {
            if matches!(payload, AudioNoteInputPayload::Choke) && !port.supports_choke {
                return Err(refusal(
                    "generated Note Choke is unsupported by the prepared input",
                ));
            }
            return self
                .ledger
                .release_matching(
                    origin,
                    note.route,
                    binding,
                    source,
                    self.input_limit - self.inputs.len(),
                    |tuple| self.inputs.push(native_event(tuple, payload)),
                )
                .map_err(ledger_refusal);
        }
        if source.payload.expression_kind().is_none() {
            if self.inputs.len() == self.input_limit {
                return Err(refusal("Note input event capacity"));
            }
            let tuple = self
                .ledger
                .commit_generated(origin, note.route, binding, source)
                .map_err(ledger_refusal)?;
            self.inputs.push(native_event(tuple, payload));
            return Ok(());
        }

        let targets = self
            .ledger
            .generated_expression_targets(origin, note.route, binding, source)
            .map_err(ledger_refusal)?;
        let mut remaining = self.input_limit - self.inputs.len();
        for (slot, tuple, _) in targets.clone() {
            if !port.accepts_payload(tuple.channel as u8, payload) {
                return Err(refusal(
                    "generated expression is outside the prepared input channel capability",
                ));
            }
            if input_by_voice[slot] == NO_EXPRESSION_INPUT {
                remaining =
                    remaining.checked_sub(1).ok_or_else(|| refusal("Note input event capacity"))?;
            }
        }
        // The last matching value at one sample wins for each resolved voice.
        for (slot, tuple, onset_semitones) in targets {
            let payload = match payload {
                AudioNoteInputPayload::Tuning(semitones) if onset_semitones != 0.0 => {
                    AudioNoteInputPayload::TuningFromOnset { semitones, onset_semitones }
                }
                _ => payload,
            };
            let index = &mut input_by_voice[slot];
            if *index == NO_EXPRESSION_INPUT {
                *index = self.inputs.len() as u16;
                self.inputs.push(native_event(tuple, payload));
            } else {
                let AudioProcessorEvent::Note(note) = &mut self.inputs[usize::from(*index)] else {
                    unreachable!("expression index addresses a Note");
                };
                note.payload = payload;
            }
        }
        Ok(())
    }

    pub(super) fn accept_native_return(
        &mut self,
        origin: LedgerOrigin,
    ) -> Result<(), AudioProcessorHostError> {
        if self.output_refused {
            return Err(refusal("Note End retention refused"));
        }
        self.ledger
            .complete_successful_off_block(
                origin,
                self.inputs.iter().filter_map(|event| event.note()),
            )
            .map_err(ledger_refusal)?;
        for end in &self.ends {
            if !end.valid(self.ports) {
                return Err(refusal("invalid retained Note End"));
            }
            let observation = self
                .ledger
                .observe_end_after_native_return(
                    origin,
                    NoteEnd {
                        native_id: end.native_note_id,
                        port_index: end.port_index,
                        channel: end.channel,
                        key: end.key,
                    },
                )
                .map_err(ledger_refusal)?;
            if matches!(
                observation,
                super::note_ledger::EndObservation::AddressMismatch
                    | super::note_ledger::EndObservation::StaleOrigin
                    | super::note_ledger::EndObservation::UnknownId
            ) {
                return Err(refusal(
                    "Note End does not identify a delivered original On",
                ));
            }
        }
        Ok(())
    }
}

fn validate_note_reentry_arm(
    instance: &HostedProcessorInstance,
    entry: AudioStateEntry,
    context: &crate::native_runtime_owner::NativeStateEntryBindingContext,
    local: crate::AudioSessionCursorIdentity,
) -> Result<(), AudioProcessorHostError> {
    let notes = instance.notes.as_ref().expect("selected Note reentry");
    if !matches!(
        instance.occurrence.owner,
        AudioProcessorOccurrenceOwner::Track(_)
    ) || !matches!(instance.continuity, HostedProcessorContinuity::Active { epoch, .. } if epoch != entry.epoch)
        || instance.native_editor_attachment.is_some()
        || instance.native_editor_detached.is_some()
    {
        return Err(refusal(
            "Note replacement requires a closed eager Track owner and fresh origin epoch",
        ));
    }
    if let Some(pending) = &notes.pending_entry {
        pending.validate(entry, &notes.ledger, context, local)?;
        if !matches!(
            instance.native_binding,
            crate::native_runtime_owner::NativeHostedBinding::Unbound
        ) {
            return Err(refusal(
                "Note entry transaction cannot be recaptured or rebound",
            ));
        }
    } else {
        PendingNoteEntry::capture(instance, entry, context, local)?;
    }
    Ok(())
}

pub(super) fn clear_pending_entry(instance: &mut HostedProcessorInstance) {
    if let Some(notes) = &mut instance.notes {
        notes.pending_entry = None;
    }
}

pub(super) fn origin(
    instance: &HostedProcessorInstance,
) -> Result<LedgerOrigin, AudioProcessorHostError> {
    if let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object } =
        instance.native_binding
        && lease.address().occurrence == instance.occurrence
        && matches!(instance.continuity, HostedProcessorContinuity::Active { epoch, .. } if lease.address().epoch == Some(epoch))
    {
        return Ok(LedgerOrigin {
            address: lease.address(),
            binding: lease.binding(),
            object,
        });
    }
    Err(refusal(
        "Note execution needs an entered installed native owner",
    ))
}

impl PreparedProcessorHost {
    pub(crate) fn stage_reprepare_notes(
        &self,
        next: &mut Self,
        program: &crate::CompiledAudioProgram,
        destination: crate::AudioSessionCursorIdentity,
    ) -> Result<(), crate::NativeAudioReprepareError> {
        use crate::{NativeAudioReprepareError as Error, NativeConfigurationFormat as Format};
        use mondrian_timeline::AudioProcessorDefinitionRef;

        // The entire Session moves. Stage each producer's own entry proof
        // in unused storage. The live ledger remains intact until commit.
        for (slot, hosted) in self.instances.iter().enumerate() {
            let prepared = next.prepared_notes.get_mut(slot).and_then(Option::as_mut);
            let (prior, prepared) = match (&hosted.notes, prepared) {
                (None, None) => continue,
                (Some(prior), Some(prepared)) => (prior, prepared),
                _ => {
                    return Err(Error::Admission(
                        "restart destination Note storage does not match its occurrence",
                    ))
                }
            };
            // A cold owner still enters through the ordinary first-entry
            // acknowledgement. Only an entered producer carries a prior origin.
            if matches!(hosted.continuity, HostedProcessorContinuity::Unentered)
                && prior.admits_cold_restart()
            {
                continue;
            }
            let format = match &crate::schedule::processor(program, hosted.occurrence)?.definition {
                AudioProcessorDefinitionRef::Clap { .. } => Format::ClapState,
                AudioProcessorDefinitionRef::Vst3 { .. } => Format::Vst3ComponentAndController,
                _ => return Err(Error::Admission("restart needs a native Note producer")),
            };
            prepared.restart_entry = Some(NoteRestartEntry { destination, format });
        }
        Ok(())
    }

    pub(crate) fn install_retained_note_restart(&mut self, retiring: &mut Self) {
        // After the Hosted swap the staged boxes are in the retiring host.
        // Exchange them for old rows without allocation or drop under commit.
        for (instance, prepared) in self.instances.iter_mut().zip(&mut retiring.prepared_notes) {
            if let (Some(prior), Some(next)) = (&mut instance.notes, prepared) {
                next.ledger.inherit_retained_restart_identity(&prior.ledger);
                std::mem::swap(prior, next);
            }
        }
    }

    pub(crate) fn note_storage_bytes(
        schedule: &PreparedAudioSchedule,
    ) -> Result<usize, crate::AudioResourceFootprintError> {
        Self::note_storage_bytes_with_replacement(schedule, None)
    }

    pub(crate) fn note_storage_bytes_with_replacement(
        schedule: &PreparedAudioSchedule,
        replacement: Option<(usize, &AudioProcessorNoteInputContract)>,
    ) -> Result<usize, crate::AudioResourceFootprintError> {
        if !schedule.has_note_inputs() {
            return Ok(0);
        }
        let slots =
            std::alloc::Layout::array::<Option<Box<HostedNoteState>>>(schedule.processors.len())
                .map_err(|_| crate::AudioResourceFootprintError::ExtentOverflow)?
                .size();
        schedule.processors.iter().enumerate().try_fold(
            slots
                .checked_add(super::generated_notes::GeneratedNoteRouting::storage_bytes(
                    schedule.generated_note_routes.len(),
                )?)
                .ok_or(crate::AudioResourceFootprintError::ExtentOverflow)?,
            |bytes, (slot, processor)| {
                if !schedule.processor_has_note_input(slot) {
                    return Ok(bytes);
                }
                let notes = replacement
                    .filter(|(selected, _)| *selected == slot)
                    .map_or_else(|| processor.factory.note_inputs(), |(_, notes)| notes);
                bytes
                    .checked_add(HostedNoteState::storage_bytes(notes)?)
                    .ok_or(crate::AudioResourceFootprintError::ExtentOverflow)
            },
        )
    }

    /// Read only the actual selected occurrence and existing Hosted/ledger
    /// state. Completion policy and raw event-bus presence grant no entry.
    pub(crate) fn validate_vst3_note_entry(
        &self,
        program: &crate::CompiledAudioProgram,
        entry: AudioStateEntry,
    ) -> Result<(), AudioExecutionError> {
        let mut deferred_refusal = None;
        for instance in &self.instances {
            let Some(notes) = &instance.notes else {
                continue;
            };
            let processor = crate::schedule::processor(program, instance.occurrence)
                .map_err(|_| AudioExecutionError::InvalidPreparedSchedule)?;
            if !matches!(
                &processor.definition,
                mondrian_timeline::AudioProcessorDefinitionRef::Vst3 { .. }
            ) {
                continue;
            }
            // A failed first entry can still have no origin; it is poisoned,
            // never mistaken for a fresh producer or recoverable repeat.
            if matches!(instance.continuity, HostedProcessorContinuity::Failed) {
                return Err(AudioProcessorHostError::PoisonedInstance.into());
            }
            if let Some(restart) = notes.restart_entry {
                if restart.format != crate::NativeConfigurationFormat::Vst3ComponentAndController
                    || !matches!(instance.continuity, HostedProcessorContinuity::Unentered)
                    || notes
                        .ledger
                        .origin()
                        .is_none_or(|origin| origin.address.epoch == Some(entry.epoch))
                {
                    return Err(refusal(
                        "VST3 Note restart requires a fresh entry for its destination",
                    )
                    .into());
                }
                continue;
            }
            if notes.ledger.origin().is_some() {
                if !matches!(
                    instance.continuity,
                    HostedProcessorContinuity::Active { .. }
                ) {
                    return Err(AudioProcessorHostError::PoisonedInstance.into());
                }
                if !matches!(
                    instance.occurrence.owner,
                    AudioProcessorOccurrenceOwner::Track(_)
                ) {
                    deferred_refusal
                        .get_or_insert("Note producer replacement requires an eager Track owner");
                }
            } else if !matches!(instance.continuity, HostedProcessorContinuity::Unentered) {
                return Err(AudioProcessorHostError::PoisonedInstance.into());
            }
        }
        // Any failed target dominates a repeat/seek refusal, even when a
        // preceding target already entered before a later target failed.
        match deferred_refusal {
            Some(reason) => Err(refusal(reason).into()),
            None => Ok(()),
        }
    }

    pub(crate) fn validate_note_entry(
        &self,
        entry: AudioStateEntry,
    ) -> Result<(), AudioExecutionError> {
        self.validate_note_entry_context(entry, self.entry_binding.is_some())
    }

    pub(crate) fn validate_note_entry_context(
        &self,
        _entry: AudioStateEntry,
        installed_root: bool,
    ) -> Result<(), AudioExecutionError> {
        if self.instances.iter().any(|instance| instance.notes.is_some()) {
            if self.instances.iter().any(|instance| {
                instance.notes.is_some()
                    && !matches!(
                        instance.occurrence.owner,
                        AudioProcessorOccurrenceOwner::Track(_)
                    )
            }) {
                return Err(refusal("Note entry requires an eager Track owner").into());
            }
            if !installed_root {
                return Err(
                    refusal("Note score execution requires the installed root owner").into(),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn validate_note_cold_capacity(
        &self,
        schedule: &PreparedAudioSchedule,
        entry: AudioStateEntry,
    ) -> Result<(), AudioExecutionError> {
        if schedule.notes.is_empty() {
            return Ok(());
        }
        if schedule.processors.len() != self.instances.len()
            || !schedule.notes.matches_factory_contracts(&schedule.processors)
        {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let events = schedule.notes.entry_events(entry.start_sample);
        for processor in &schedule.processors {
            if processor.factory.contract().requires_state_entry()
                && !matches!(
                    processor.occurrence.owner,
                    AudioProcessorOccurrenceOwner::Contribution { .. }
                )
            {
                subtract_signal_delay(entry.start_sample, processor.input_signal_delay_frames)?;
            }
        }
        for (slot, instance) in self.instances.iter().enumerate() {
            let Some(notes) = &instance.notes else {
                continue;
            };
            notes.preflight_events(
                &schedule.notes,
                slot,
                events
                    .clone()
                    .map(|event| schedule.notes.linear_note_event(event, entry.start_sample)),
                None,
                |_| Ok(0),
            )?;
        }
        Ok(())
    }

    pub(crate) fn clear_note_entry_permits(&mut self) {
        for instance in &mut self.instances {
            if let Some(notes) = &mut instance.notes {
                notes.pending_entry = None;
            }
        }
    }

    pub(crate) fn ensure_note_entry_permits_consumed(&self) -> Result<(), AudioExecutionError> {
        if self.instances.iter().any(|instance| {
            instance.notes.as_ref().is_some_and(|notes| notes.pending_entry.is_some())
        }) {
            return Err(refusal("Note entry transaction was not consumed by eager entry").into());
        }
        Ok(())
    }

    pub(crate) fn arm_current_note_reentry(
        &mut self,
        program: &crate::CompiledAudioProgram,
        entry: AudioStateEntry,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
    ) -> Result<(), AudioExecutionError> {
        let context = self.entry_binding.clone();
        self.arm_note_reentry(program, entry, context.as_ref(), cancellation)
    }

    pub(crate) fn arm_note_reentry(
        &mut self,
        program: &crate::CompiledAudioProgram,
        entry: AudioStateEntry,
        context: Option<&(
            crate::native_runtime_owner::NativeStateEntryBindingContext,
            crate::AudioSessionCursorIdentity,
        )>,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
    ) -> Result<(), AudioExecutionError> {
        // Validate the complete finite owner set before writing any slot.
        for instance in &self.instances {
            let Some(notes) = &instance.notes else {
                continue;
            };
            if let Some(restart) = notes.restart_entry {
                let (context, local) = context
                    .ok_or_else(|| refusal("Note restart requires its installed destination"))?;
                context.validate(cancellation)?;
                if restart.destination != context.root || restart.destination != *local {
                    return Err(refusal("Note restart destination changed").into());
                }
                continue;
            }
            let processor = crate::schedule::processor(program, instance.occurrence)
                .map_err(|_| AudioExecutionError::InvalidPreparedSchedule)?;
            if !matches!(
                &processor.definition,
                mondrian_timeline::AudioProcessorDefinitionRef::Vst3 { .. }
            ) || notes.ledger.origin().is_none()
            {
                continue;
            }
            let (context, local) = context
                .ok_or_else(|| refusal("Note replacement needs the installed root owner"))?;
            context.validate(cancellation)?;
            validate_note_reentry_arm(instance, entry, context, *local)?;
        }
        for instance in &mut self.instances {
            let Some(notes) = &mut instance.notes else {
                continue;
            };
            if notes.restart_entry.is_some()
                || notes.pending_entry.is_some()
                || notes.ledger.origin().is_none()
            {
                continue;
            }
            let processor = crate::schedule::processor(program, instance.occurrence)
                .map_err(|_| AudioExecutionError::InvalidPreparedSchedule)?;
            if matches!(
                &processor.definition,
                mondrian_timeline::AudioProcessorDefinitionRef::Vst3 { .. }
            ) {
                let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object } =
                    instance.native_binding
                else {
                    unreachable!("validated installed Note owner")
                };
                notes.pending_entry = Some(PendingNoteEntry { lease, object, entry });
            }
        }
        Ok(())
    }

    pub(super) fn take_note_entry(
        instance: &mut HostedProcessorInstance,
        entry: AudioStateEntry,
        context: Option<&(
            crate::native_runtime_owner::NativeStateEntryBindingContext,
            crate::AudioSessionCursorIdentity,
        )>,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
        replacement_required: bool,
    ) -> Result<Option<PendingNoteEntry>, AudioExecutionError> {
        let Some(notes) = &mut instance.notes else {
            return Ok(None);
        };
        let Some(pending) = notes.pending_entry.take() else {
            return if replacement_required {
                Err(refusal("Note replacement has no captured installed producer").into())
            } else {
                Ok(None)
            };
        };
        let (context, local) =
            context.ok_or_else(|| refusal("Note entry lost its installed context"))?;
        context.validate(cancellation)?;
        pending.validate(entry, &notes.ledger, context, *local)?;
        Ok(Some(pending))
    }

    pub(super) fn refuse_pending_note_entry_pcm(
        instance: &mut HostedProcessorInstance,
    ) -> Result<(), AudioExecutionError> {
        if instance
            .notes
            .as_mut()
            .is_some_and(|notes| notes.pending_entry.take().is_some())
        {
            instance.continuity = HostedProcessorContinuity::Failed;
            return Err(refusal("Note entry transaction cannot be consumed by PCM").into());
        }
        Ok(())
    }

    pub(super) fn bind_note_cold_entry(
        instance: &mut HostedProcessorInstance,
        pending: Option<PendingNoteEntry>,
        entry: AudioStateEntry,
    ) -> Result<(), AudioExecutionError> {
        if instance.notes.is_none() {
            return Ok(());
        }
        let next = origin(instance)?;
        let replacement = if let Some(pending) = pending {
            let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, .. } =
                instance.native_binding
            else {
                unreachable!("origin checked installed owner")
            };
            Some(pending.confirm(next, lease)?)
        } else {
            None
        };
        let notes = instance.notes.as_mut().expect("observed Note owner");
        let ledger = &mut notes.ledger;
        if let Some(restart) = notes.restart_entry.take() {
            if replacement.is_some() {
                return Err(refusal("Note restart and ordinary replacement proofs overlap").into());
            }
            ledger.commit_confirmed_restart(next, restart, entry.start_sample)
        } else if let Some(proof) = replacement {
            ledger.commit_confirmed_replacement(proof, entry.start_sample)
        } else {
            ledger.commit_confirmed_cold_entry(next, entry.start_sample)
        }
        .map_err(ledger_refusal)?;
        Ok(())
    }

    pub(crate) fn preflight_notes(
        &self,
        schedule: &PreparedAudioSchedule,
        span: crate::render::NoteRenderSpan,
        cold: bool,
        sample_loop: Option<AudioSampleLoop>,
    ) -> Result<(), AudioExecutionError> {
        if schedule.notes.sample_rate() != self.render_contract.sample_rate {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        if !schedule.notes.matches_factory_contracts(&schedule.processors) {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        for (slot, (processor, instance)) in
            schedule.processors.iter().zip(&self.instances).enumerate()
        {
            let Some(notes) = &instance.notes else {
                continue;
            };
            let bound = if cold { None } else { Some(origin(instance)?) };
            if let Some(sample_loop) = sample_loop {
                notes.preflight_loop_span(
                    schedule,
                    slot,
                    bound,
                    span,
                    processor.input_signal_delay_frames,
                    sample_loop,
                )?;
                continue;
            }
            let execution_start =
                subtract_signal_delay(span.execution_start, processor.input_signal_delay_frames)?;
            notes.preflight_span(
                &schedule.notes,
                slot,
                bound,
                crate::render::NoteRenderSpan { execution_start, ..span },
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{PreparedNoteEvent, PreparedNoteTarget};
    use crate::AudioNoteEventKind;
    use crate::{
        AudioContinuityEpoch, AudioNativeProcessorAddress, AudioSessionCursorIdentity,
        NativeAudioObjectObservation,
    };
    use mondrian_core::{
        AudioNoteId, AudioNoteLaneId, AudioPreparedPlanId, AudioProcessorBindingId,
        AudioProcessorInstanceId, AudioRenderSessionId, TrackId,
    };
    use std::num::{NonZeroU32, NonZeroU64};

    // Owned scalar/IR controls: this models an already confirmed operation; it
    // does not manufacture or qualify an installed product/native authority.
    struct NoPcm;
    impl AudioProcessor for NoPcm {
        fn enter_state(&mut self, _: i64) -> Result<(), AudioProcessorHostError> {
            panic!("transaction controls must not execute native lifecycle")
        }

        fn process(
            &mut self,
            _: AudioProcessorProcessContext,
            _: &mut dyn AudioProcessorAudioIo,
            _: crate::AudioParameterEventBatch<'_>,
        ) -> Result<(), AudioProcessorHostError> {
            panic!("transaction controls must not execute PCM")
        }
    }

    fn retained_note_owner() -> (
        mondrian_core::AudioOwnerInstallationSource,
        crate::native_runtime_owner::NativeStateEntryBindingContext,
        HostedProcessorInstance,
    ) {
        let origin = operation();
        let source = mondrian_core::AudioOwnerInstallationSource::new();
        let (registration, verifier) = source.register().unwrap();
        let claim = source
            .begin_commit(source.reserve_install(&registration, None).unwrap())
            .unwrap()
            .commit()
            .unwrap();
        let context = crate::native_runtime_owner::NativeStateEntryBindingContext {
            root: origin.address.root,
            verifier,
            claim,
        };
        let lease = crate::AudioNativeProcessorOwnerLease::issue(
            origin.address,
            origin.binding,
            context.claim.generation(),
        );
        let instance = HostedProcessorInstance {
            occurrence: origin.address.occurrence,
            processor: Box::new(NoPcm),
            continuity: HostedProcessorContinuity::Active {
                epoch: origin.address.epoch.unwrap(),
                next_sample: 1,
            },
            observed_tail: None,
            notes: Some(state(origin, 2)),
            native_binding: crate::native_runtime_owner::NativeHostedBinding::Installed {
                lease,
                object: origin.object,
            },
            native_author_outstanding: None,
            native_reprepare_seed_bytes: 0,
            native_editor_detached: None,
            native_editor_attachment: None,
            native_editor_open_pending: None,
        };
        (source, context, instance)
    }

    fn next_entry() -> AudioStateEntry {
        AudioStateEntry {
            epoch: AudioContinuityEpoch::new(2),
            start_sample: 0,
        }
    }

    fn stage_entry(
        instance: &mut HostedProcessorInstance,
        context: &crate::native_runtime_owner::NativeStateEntryBindingContext,
    ) {
        let pending =
            PendingNoteEntry::capture(instance, next_entry(), context, context.root).unwrap();
        instance.notes.as_mut().unwrap().pending_entry = Some(pending);
        instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
    }

    #[test]
    fn note_reentry_permit_requires_installed_origin_and_survives_only_matching_revoke() {
        let (_source, context, mut instance) = retained_note_owner();
        let entry = next_entry();
        validate_note_reentry_arm(&instance, entry, &context, context.root).unwrap();
        stage_entry(&mut instance, &context);
        let prior = instance.notes.as_ref().unwrap().pending_entry.as_ref().unwrap().prior();
        // Models the two existing local revocations. Neither can re-mint from
        // the ledger: only the captured transaction permits the second arm.
        for _ in 0..2 {
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
            validate_note_reentry_arm(&instance, entry, &context, context.root).unwrap();
            assert_eq!(
                instance.notes.as_ref().unwrap().pending_entry.as_ref().unwrap().prior(),
                prior
            );
            assert!(PendingNoteEntry::capture(&instance, entry, &context, context.root).is_err());
        }
        let wrong = AudioStateEntry { epoch: AudioContinuityEpoch::new(3), ..entry };
        assert!(validate_note_reentry_arm(&instance, wrong, &context, context.root).is_err());
        // This exact helper is called before ordinary observation/publication
        // Bind. Losing the slot cannot turn Unbound into cold proof.
        assert!(!PreparedProcessorHost::prepare_native_binding(
            &mut instance,
            context.root,
            context.root
        )
        .unwrap());
        assert!(instance.notes.as_ref().unwrap().pending_entry.is_none());
        assert!(validate_note_reentry_arm(&instance, entry, &context, context.root).is_err());
        assert!(PreparedProcessorHost::take_note_entry(
            &mut instance,
            entry,
            Some(&(context.clone(), context.root)),
            None,
            true
        )
        .is_err());
    }

    #[test]
    fn note_reentry_capture_rejects_wrong_claim_object_occurrence_and_open_gui() {
        for control in 0..4 {
            let (_source, context, mut instance) = retained_note_owner();
            let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object } =
                instance.native_binding
            else {
                unreachable!()
            };
            match control {
                0 => {
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Installed {
                            lease: crate::AudioNativeProcessorOwnerLease::issue(
                                lease.address(),
                                lease.binding(),
                                NonZeroU64::new(context.claim.generation().get() + 1).unwrap(),
                            ),
                            object,
                        }
                }
                1 => {
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Installed {
                            lease,
                            object: NativeAudioObjectObservation::new(
                                object.process_id(),
                                NonZeroU64::new(object.object_serial().get() + 1).unwrap(),
                            ),
                        }
                }
                2 => {
                    instance.occurrence.owner = AudioProcessorOccurrenceOwner::Track(TrackId::new())
                }
                3 => instance.native_editor_attachment = Some((lease, object)),
                _ => unreachable!(),
            }
            let before = instance.notes.as_ref().unwrap().ledger.usage().unwrap();
            assert!(
                validate_note_reentry_arm(&instance, next_entry(), &context, context.root).is_err()
            );
            assert!(instance.notes.as_ref().unwrap().pending_entry.is_none());
            assert_eq!(
                instance.notes.as_ref().unwrap().ledger.usage().unwrap(),
                before
            );
        }
    }

    #[test]
    fn note_reentry_permit_is_consumed_once_and_replacement_keeps_native_id_counter() {
        let (_source, context, mut instance) = retained_note_owner();
        let prior = origin(&instance).unwrap();
        let score = score(prior, &[(0, 3)]);
        instance
            .notes
            .as_mut()
            .unwrap()
            .prepare_admitted_block(
                &score,
                0,
                prior,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 1,
                },
            )
            .unwrap();
        assert_eq!(
            instance.notes.as_ref().unwrap().ledger.usage().unwrap().next_native_id,
            1
        );
        stage_entry(&mut instance, &context);
        let pending = PreparedProcessorHost::take_note_entry(
            &mut instance,
            next_entry(),
            Some(&(context.clone(), context.root)),
            None,
            true,
        )
        .unwrap();
        assert!(instance.notes.as_ref().unwrap().pending_entry.is_none());
        assert!(PreparedProcessorHost::take_note_entry(
            &mut instance,
            next_entry(),
            Some(&(context.clone(), context.root)),
            None,
            true
        )
        .is_err());
        // Scalar proof-shape control only. The ignored native gate supplies the
        // real Enter/retirement/Bind witnesses; these fields are not native ACKs.
        let next = LedgerOrigin {
            address: crate::AudioNativeProcessorAddress {
                epoch: Some(next_entry().epoch),
                ..prior.address
            },
            binding: AudioProcessorBindingId::new(),
            object: NativeAudioObjectObservation::new(
                prior.object.process_id(),
                NonZeroU64::new(prior.object.object_serial().get() + 1).unwrap(),
            ),
        };
        instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Installed {
            lease: crate::AudioNativeProcessorOwnerLease::issue(
                next.address,
                next.binding,
                context.claim.generation(),
            ),
            object: next.object,
        };
        instance.continuity =
            HostedProcessorContinuity::Active { epoch: next_entry().epoch, next_sample: 0 };
        PreparedProcessorHost::bind_note_cold_entry(&mut instance, pending, next_entry()).unwrap();
        let usage = instance.notes.as_ref().unwrap().ledger.usage().unwrap();
        assert_eq!(
            (
                usage.retained_records,
                usage.active_voices,
                usage.next_native_id
            ),
            (0, 0, 1)
        );
        instance
            .notes
            .as_mut()
            .unwrap()
            .prepare_admitted_block(
                &score,
                0,
                next,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 1,
                },
            )
            .unwrap();
        assert_eq!(
            instance.notes.as_ref().unwrap().inputs[0].note().unwrap().native_note_id,
            1
        );
    }

    #[test]
    fn note_reentry_wrong_request_and_pcm_cannot_reuse_captured_permit() {
        for pcm in [false, true] {
            let (_source, context, mut instance) = retained_note_owner();
            stage_entry(&mut instance, &context);
            let before = instance.notes.as_ref().unwrap().ledger.usage().unwrap();
            if pcm {
                assert!(
                    PreparedProcessorHost::refuse_pending_note_entry_pcm(&mut instance).is_err()
                );
                assert!(matches!(
                    instance.continuity,
                    HostedProcessorContinuity::Failed
                ));
            } else {
                let wrong = AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(3),
                    ..next_entry()
                };
                assert!(PreparedProcessorHost::take_note_entry(
                    &mut instance,
                    wrong,
                    Some(&(context.clone(), context.root)),
                    None,
                    true
                )
                .is_err());
            }
            assert!(instance.notes.as_ref().unwrap().pending_entry.is_none());
            assert_eq!(
                instance.notes.as_ref().unwrap().ledger.usage().unwrap(),
                before
            );
            assert!(PreparedProcessorHost::take_note_entry(
                &mut instance,
                next_entry(),
                Some(&(context.clone(), context.root)),
                None,
                true
            )
            .is_err());
        }
    }

    fn operation() -> LedgerOrigin {
        let cursor = AudioSessionCursorIdentity {
            prepared_plan_id: AudioPreparedPlanId::new(),
            session_id: AudioRenderSessionId::new(),
        };
        LedgerOrigin {
            address: AudioNativeProcessorAddress {
                root: cursor,
                local: cursor,
                occurrence: AudioProcessorOccurrence {
                    instance_id: AudioProcessorInstanceId::new(),
                    owner: AudioProcessorOccurrenceOwner::Track(TrackId::new()),
                    insertion: crate::AudioProcessorInsertionPoint::PreFader,
                },
                epoch: Some(AudioContinuityEpoch::new(1)),
            },
            binding: AudioProcessorBindingId::new(),
            object: NativeAudioObjectObservation::new(
                NonZeroU32::new(7).unwrap(),
                NonZeroU64::new(11).unwrap(),
            ),
        }
    }
    fn contract(input_events: usize) -> AudioProcessorNoteInputContract {
        AudioProcessorNoteInputContract {
            ports: vec![crate::AudioProcessorNoteInputPort {
                completion: crate::AudioNoteCompletionPolicy::NativeEnd,
                supports_pressure: true,
                supports_choke: true,
                channel_input: crate::AudioChannelInput::Unsupported,
                tuning_channels: u16::MAX,
                channel_count: 16,
                port_key: "clap.note-input.27".to_owned(),
                native_id: 27,
                native_index: 0,
            }],
            limits: crate::AudioNoteExecutionLimits {
                input_events,
                output_ends: 2,
                retained_records: 4,
                live_voices: 4,
            },
        }
    }
    fn state(origin: LedgerOrigin, input_events: usize) -> Box<HostedNoteState> {
        let mut state = HostedNoteState::prepare(&contract(input_events)).unwrap().unwrap();
        state.ledger.commit_confirmed_cold_entry(origin, 0).unwrap();
        state
    }
    fn score(origin: LedgerOrigin, pairs: &[(i64, i64)]) -> PreparedNoteScore {
        let lane_id = AudioNoteLaneId::new();
        let mut events = Vec::new();
        for &(start, end) in pairs {
            assert!(end > start);
            let note_id = AudioNoteId::new();
            for (sample, phase, velocity) in [
                (start, PreparedNotePhase::On, -0.0),
                (end, PreparedNotePhase::Off, 0.5),
            ] {
                events.push(PreparedNoteEvent {
                    sample,
                    phase,
                    lane_id,
                    note_id,
                    target_slot: 0,
                    channel: 3,
                    key: 60,
                    velocity,
                    initial_expressions: [None; 2],
                    expression_ranges: [[0; 2]; 2],
                    modulation_curves: [0; 2],
                    mate_event_index: usize::MAX,
                });
            }
        }
        PreparedNoteScore::from_test_parts(
            vec![PreparedNoteTarget {
                lane_id,
                processor_slot: 0,
                occurrence: origin.address.occurrence,
                input_port_key: "clap.note-input.27".to_owned(),
                native_port_id: 27,
                native_port_index: 0,
                port_index: 0,
                channel_count: 16,
                requires_pressure: false,
                requires_tuning_channels: 0,
                requires_parameter_modulation: false,
                completion: crate::AudioNoteCompletionPolicy::NativeEnd,
                limits: contract(4).limits,
            }],
            events,
        )
        .unwrap()
    }

    #[test]
    fn compensated_score_wrap_releases_the_old_iteration_before_chasing_the_new_one() {
        use mondrian_core::{AudioSampleLoop, AudioSampleRate, TimelineTime, TimelineTimeRange};

        let score = score(operation(), &[(1, 12), (2, 4), (4, 10), (6, 8), (10, 13)]);
        let rate = AudioSampleRate::new(score.sample_rate()).unwrap();
        let time = |samples| TimelineTime::new(samples, i64::from(rate.hz())).unwrap();
        let sample_loop =
            AudioSampleLoop::from_timeline(TimelineTimeRange::new(time(4), time(6)).unwrap(), rate)
                .unwrap();
        let events = |execution, cutoff| {
            score
                .playback_window(execution, cutoff, Some(sample_loop))
                .unwrap()
                .collect::<Vec<_>>()
        };
        let id_at = |project_on| {
            score
                .events()
                .iter()
                .find(|event| event.phase == PreparedNotePhase::On && event.sample == project_on)
                .unwrap()
                .note_id
        };
        let long = id_at(1);
        let edge = id_at(4);
        let inner = id_at(6);

        assert!(events(0..3, 3).is_empty());
        assert!(score.playback_window(9..11, 3, Some(sample_loop)).is_err());
        let before = events(8..10, 3);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].event.note_id, inner);
        assert_eq!(before[0].event.phase, PreparedNotePhase::Off);

        for (seam, iteration, previous_onsets) in [(10, 1, [3, 4]), (16, 2, [10, 10])] {
            let batch = events(seam..seam + 3, 3);
            assert_eq!(batch.len(), 5);
            for release in &batch[..2] {
                assert_eq!(release.event.phase, PreparedNotePhase::Off);
                assert_eq!(release.execution_sample, seam);
                assert_eq!(release.iteration, iteration - 1);
                let note_index =
                    [long, edge].iter().position(|id| *id == release.event.note_id).unwrap();
                assert_eq!(release.on_execution_sample, previous_onsets[note_index]);
            }
            for onset in &batch[2..4] {
                assert_eq!(onset.event.phase, PreparedNotePhase::On);
                assert_eq!(onset.execution_sample, seam);
                assert_eq!(onset.iteration, iteration);
                assert!([long, edge].contains(&onset.event.note_id));
            }
            assert_eq!(batch[4].event.note_id, inner);
            assert_eq!(batch[4].execution_sample, seam + 2);
        }
        let cold_seam = events(10..11, 10);
        assert_eq!(cold_seam.len(), 2);
        assert!(cold_seam.iter().all(|item| item.event.phase == PreparedNotePhase::On));
        let mid_iteration = events(10..12, 11);
        assert_eq!(mid_iteration.len(), 2);
        assert!(mid_iteration
            .iter()
            .all(|item| item.execution_sample == 11 && item.iteration == 1));
    }

    #[test]
    fn generated_events_merge_into_score_delivery_at_the_target_clock() {
        use super::super::generated_notes::GeneratedNoteRouting;
        use crate::schedule::PreparedGeneratedNoteRoute;

        let origin = operation();
        let mut state = state(origin, 4);
        let score = score(origin, &[(3, 7), (9, 12)]);
        let mut events = score.events().to_vec();
        events.iter_mut().find(|event| event.sample == 9).unwrap().initial_expressions[0] =
            Some(0.5);
        let mut targets = score.targets().to_vec();
        targets[0].requires_pressure = true;
        let score = PreparedNoteScore::from_test_parts(targets, events).unwrap();
        let contract = contract(4);
        let routes = [PreparedGeneratedNoteRoute {
            source_processor: 1,
            target_processor: 0,
            source_port: 6,
            target_port: 0,
            delay_frames: 4,
        }];
        let mut routing = GeneratedNoteRouting::allocate(routes.len()).unwrap().unwrap();
        let generated = crate::AudioGeneratedNote {
            ump_group: 0,
            sample_offset: 1,
            payload: AudioGeneratedNotePayload::On(0.75),
            port_index: 6,
            channel: 3,
            key: 60,
            native_note_id: -1,
        };
        let mut generated_id = None;
        let mut authored_id = None;
        for (execution_start, signal_start) in [(100, 0), (104, 4), (108, 8)] {
            let frame_count = 4;
            if execution_start < 108 {
                let event = if execution_start == 100 {
                    generated
                } else {
                    crate::AudioGeneratedNote {
                        payload: AudioGeneratedNotePayload::Off(0.75),
                        ..generated
                    }
                };
                routing.capture.clear();
                assert!(routing.capture.capture(frame_count, &mut [event.into()].into_iter()));
                routing.publish(&routes, 1, execution_start).unwrap();
            }
            let ready = routing.ready(0, execution_start, frame_count).unwrap();
            state
                .prepare_block(
                    &score,
                    0,
                    origin,
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: signal_start,
                        frames: frame_count,
                    },
                    execution_start,
                    None,
                    routing.queued(ready.clone()),
                    &routes,
                    &contract.ports,
                )
                .unwrap();
            routing.consume(ready);
            match state.inputs.as_slice() {
                [AudioProcessorEvent::Note(event)] if signal_start == 0 => {
                    assert_eq!(
                        (event.payload.edge_kind().unwrap(), event.sample_offset),
                        (AudioNoteEventKind::On, 3)
                    );
                    authored_id = Some(event.native_note_id);
                }
                [AudioProcessorEvent::Note(on), AudioProcessorEvent::Note(off)]
                    if signal_start == 4 =>
                {
                    assert_eq!(
                        (on.payload.edge_kind().unwrap(), on.sample_offset),
                        (AudioNoteEventKind::On, 1)
                    );
                    assert_eq!(
                        (off.payload.edge_kind().unwrap(), off.sample_offset),
                        (AudioNoteEventKind::Off, 3)
                    );
                    assert_eq!(Some(off.native_note_id), authored_id);
                    assert_ne!(Some(on.native_note_id), authored_id);
                    generated_id = Some(on.native_note_id);
                }
                [AudioProcessorEvent::Note(on), AudioProcessorEvent::Note(pressure), AudioProcessorEvent::Note(off)]
                    if signal_start == 8 =>
                {
                    assert_eq!(on.payload, crate::AudioNoteInputPayload::On(-0.0));
                    assert_eq!(
                        *pressure,
                        AudioNoteEvent {
                            payload: crate::AudioNoteInputPayload::Pressure(0.5),
                            ..*on
                        }
                    );
                    assert_eq!(off.payload, crate::AudioNoteInputPayload::Off(0.75));
                    assert_eq!(Some(off.native_note_id), generated_id);
                    assert_ne!(on.native_note_id, off.native_note_id);
                    assert_eq!((on.sample_offset, off.sample_offset), (1, 1));
                }
                events => panic!("unexpected input batch {events:?}"),
            }
            state.accept_native_return(origin).unwrap();
        }
        assert!(routing.ready(0, 112, 4).unwrap().is_empty());
    }

    #[test]
    fn generated_pressure_and_tuning_keep_independent_values_at_one_sample() {
        use super::super::generated_notes::GeneratedNoteRouting;
        use crate::processor_isolation::measure_host_allocations_for_test;
        use crate::schedule::PreparedGeneratedNoteRoute;
        use crate::AudioGeneratedNote;

        let origin = operation();
        let mut state = state(origin, 6);
        let score = score(origin, &[(99, 100)]);
        let contract = contract(6);
        let routes = [PreparedGeneratedNoteRoute {
            source_processor: 1,
            target_processor: 0,
            source_port: 6,
            target_port: 0,
            delay_frames: 4,
        }];
        let mut routing = GeneratedNoteRouting::allocate(1).unwrap().unwrap();
        let on = AudioGeneratedNote {
            ump_group: 0,
            sample_offset: 1,
            payload: AudioGeneratedNotePayload::On(0.75),
            port_index: 6,
            channel: 3,
            key: 60,
            native_note_id: 7,
        };
        let second = AudioGeneratedNote { key: 61, native_note_id: 8, ..on };
        let wildcard = AudioGeneratedNote {
            channel: AudioGeneratedNote::WILDCARD,
            key: AudioGeneratedNote::WILDCARD,
            native_note_id: -1,
            ..on
        };
        let pressure = AudioGeneratedNote {
            payload: AudioGeneratedNotePayload::Pressure(0.25),
            ..wildcard
        };
        let tuning = AudioGeneratedNote {
            payload: AudioGeneratedNotePayload::Tuning(1.0),
            ..wildcard
        };
        let exact = AudioGeneratedNote {
            payload: AudioGeneratedNotePayload::Pressure(0.75),
            ..on
        };
        let request = AudioRenderRequest {
            transport_activity: None,
            start_sample: 4,
            frames: 4,
        };
        let (_, allocations) = measure_host_allocations_for_test(|| {
            assert!(routing.capture.capture(
                4,
                &mut [pressure, on, second, tuning, exact].into_iter().map(Into::into)
            ));
            routing.publish(&routes, 1, 100).unwrap();
            let ready = routing.ready(0, 104, 4).unwrap();
            state
                .prepare_block(
                    &score,
                    0,
                    origin,
                    request,
                    104,
                    None,
                    routing.queued(ready.clone()),
                    &routes,
                    &contract.ports,
                )
                .unwrap();
            routing.consume(ready);
        });
        assert_eq!(allocations, [0; 4]);
        assert_eq!(state.inputs.len(), 6);
        let [AudioProcessorEvent::Note(first_on), AudioProcessorEvent::Note(second_on), AudioProcessorEvent::Note(first_pressure), AudioProcessorEvent::Note(second_pressure), AudioProcessorEvent::Note(first_tuning), AudioProcessorEvent::Note(second_tuning)] =
            state.inputs.as_slice()
        else {
            unreachable!()
        };
        assert_eq!(first_on.key, 60);
        assert_eq!(second_on.key, 61);
        for (edge, pressure, tuning, value) in [
            (first_on, first_pressure, first_tuning, 0.75),
            (second_on, second_pressure, second_tuning, 0.25),
        ] {
            assert_eq!(edge.sample_offset, 1);
            assert_eq!(
                *pressure,
                AudioNoteEvent {
                    payload: AudioNoteInputPayload::Pressure(value),
                    ..*edge
                }
            );
            assert_eq!(
                *tuning,
                AudioNoteEvent {
                    payload: AudioNoteInputPayload::Tuning(1.0),
                    ..*edge
                }
            );
        }
    }

    #[test]
    fn cold_entry_admits_chased_and_authored_ons_in_the_same_initial_call() {
        let origin = operation();
        let cutoff = 5;
        let score = score(origin, &[(1, cutoff), (2, 8), (cutoff, 9)]);
        for limit in [1, 2] {
            let state = state(origin, limit);
            let before = state.ledger.usage().unwrap();
            let result = state.preflight_events(
                &score,
                0,
                score.entry_events(cutoff).map(|event| score.linear_note_event(event, cutoff)),
                None,
                |_| Ok(0),
            );
            assert_eq!(
                result,
                if limit == 1 {
                    Err(refusal("Note input event capacity"))
                } else {
                    Ok(())
                },
            );
            assert_eq!(state.ledger.usage().unwrap(), before);
            assert_eq!(state.ledger.public_cutoff().unwrap(), 0);
            assert!(state.inputs.is_empty());
        }
    }

    #[test]
    fn onset_expressions_follow_chased_and_retriggered_voice_ids_and_count_toward_capacity() {
        use crate::AudioNoteInputPayload;
        use mondrian_core::{AudioSampleLoop, AudioSampleRate, TimelineTime, TimelineTimeRange};

        let origin = operation();
        let cutoff = 4;
        let original = score(origin, &[(1, 12), (cutoff, 12)]);
        let mut events = original.events().to_vec();
        let mut value = 0.25;
        for event in events.iter_mut().filter(|event| event.phase == PreparedNotePhase::On) {
            event.initial_expressions = [Some(value), Some(-12.0 * value)];
            value *= 2.0;
        }
        let mut targets = original.targets().to_vec();
        targets[0].requires_pressure = true;
        targets[0].requires_tuning_channels = u16::MAX;
        let score = PreparedNoteScore::from_test_parts(targets, events).unwrap();
        let request =
            |start_sample| AudioRenderRequest { transport_activity: None, start_sample, frames: 1 };
        let insufficient = state(origin, 5);
        let before = insufficient.ledger.usage().unwrap();
        assert_eq!(
            insufficient.preflight_events(
                &score,
                0,
                score.entry_events(cutoff).map(|event| score.linear_note_event(event, cutoff)),
                None,
                |_| Ok(0),
            ),
            Err(refusal("Note input event capacity"))
        );
        assert_eq!(insufficient.ledger.usage().unwrap(), before);

        let mut state = HostedNoteState::prepare(&contract(8)).unwrap().unwrap();
        state.ledger.commit_confirmed_cold_entry(origin, cutoff).unwrap();
        let rate = AudioSampleRate::new(score.sample_rate()).unwrap();
        let time = |sample| TimelineTime::new(sample, i64::from(rate.hz())).unwrap();
        let loop_frames = 2;
        let sample_loop = AudioSampleLoop::from_timeline(
            TimelineTimeRange::new(time(cutoff), time(loop_frames)).unwrap(),
            rate,
        )
        .unwrap();
        let paired = |events: &[AudioProcessorEvent]| {
            assert_eq!(events.len(), 6);
            events
                .chunks_exact(3)
                .map(|pair| {
                    let on = pair[0].note().unwrap();
                    assert!(matches!(on.payload, AudioNoteInputPayload::On(_)));
                    assert_eq!(on.sample_offset, 0);
                    let pressure = pair[1].note().unwrap();
                    assert!(matches!(
                        pressure.payload,
                        AudioNoteInputPayload::Pressure(_)
                    ));
                    assert_eq!(pressure, AudioNoteEvent { payload: pressure.payload, ..on });
                    let tuning = pair[2].note().unwrap();
                    assert_eq!(
                        tuning,
                        AudioNoteEvent {
                            payload: AudioNoteInputPayload::Tuning(
                                -12.0 * pressure.payload.value()
                            ),
                            ..on
                        }
                    );
                    (pressure.payload.value().to_bits(), on.native_note_id)
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        state
            .prepare_block(
                &score,
                0,
                origin,
                request(cutoff),
                cutoff,
                Some(sample_loop),
                &[],
                &[],
                &[],
            )
            .unwrap();
        let first = paired(&state.inputs);
        assert_eq!(
            first.keys().copied().collect::<Vec<_>>(),
            [0.25_f64.to_bits(), 0.5_f64.to_bits()]
        );

        let seam = cutoff + loop_frames;
        state
            .prepare_block(
                &score,
                0,
                origin,
                request(seam),
                seam,
                Some(sample_loop),
                &[],
                &[],
                &[],
            )
            .unwrap();
        let (off, new_notes) = state.inputs.split_at(2);
        assert!(off
            .iter()
            .all(|event| matches!(event.note().unwrap().payload, AudioNoteInputPayload::Off(_))));
        for previous_id in first.values() {
            assert!(off.iter().any(|event| event.note().unwrap().native_note_id == *previous_id));
        }
        let second = paired(new_notes);
        for (pressure, id) in second {
            assert!(!first.values().any(|previous| *previous == id));
            assert!(first.contains_key(&pressure));
        }
    }

    #[test]
    fn partial_priming_public_call_capacity_refuses_without_assigning_ids() {
        let origin = operation();
        let state = state(origin, 1);
        let score = score(origin, &[(3, 20), (6, 21)]);
        let before = state.ledger.usage().unwrap();
        assert!(matches!(
            state.preflight(&score, 0, origin, 0, 7, 3, 4),
            Err(AudioProcessorHostError::NoteExecutionRefused(
                "Note input event capacity"
            ))
        ));
        assert_eq!(state.ledger.usage().unwrap(), before);
        assert!(state.inputs.is_empty());
    }

    #[test]
    fn partial_priming_and_public_window_are_distinct_native_calls() {
        let origin = operation();
        let state = state(origin, 1);
        let score = score(origin, &[(2, 20), (3, 21)]);
        let before = state.ledger.usage().unwrap();
        assert_eq!(state.preflight(&score, 0, origin, 0, 7, 3, 4), Ok(()));
        assert_eq!(state.ledger.usage().unwrap(), before);
        assert_eq!(
            state.preflight(&score, 0, origin, 0, 7, 0, 7),
            Err(refusal("Note input event capacity"))
        );
    }

    #[test]
    fn half_open_off_is_paired_next_block_and_zero_on_bits_survive() {
        let origin = operation();
        let mut state = state(origin, 2);
        let score = score(origin, &[(0, 1)]);
        let before = state.ledger.usage().unwrap();
        assert_eq!(state.preflight(&score, 0, origin, 0, 1, 0, 4), Ok(()));
        assert_eq!(state.ledger.usage().unwrap(), before);
        state
            .prepare_admitted_block(
                &score,
                0,
                origin,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 1,
                },
            )
            .unwrap();
        let on = state.inputs[0].note().unwrap();
        assert_eq!(on.payload.edge_kind().unwrap(), AudioNoteEventKind::On);
        assert_eq!(on.payload.value().to_bits(), (-0.0f64).to_bits());
        assert_eq!(on.sample_offset, 0);
        assert_eq!(state.ledger.usage().unwrap().next_native_id, 1);
        assert_eq!(state.preflight(&score, 0, origin, 1, 1, 0, 4), Ok(()));
        state
            .prepare_admitted_block(
                &score,
                0,
                origin,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 1,
                    frames: 1,
                },
            )
            .unwrap();
        let off = state.inputs[0].note().unwrap();
        assert_eq!(off.payload.edge_kind().unwrap(), AudioNoteEventKind::Off);
        assert_eq!(
            (off.native_note_id, off.port_index, off.channel, off.key),
            (on.native_note_id, on.port_index, on.channel, on.key)
        );
        assert_eq!(state.ledger.usage().unwrap().active_voices, 1);
    }

    #[test]
    fn same_window_on_off_preflight_uses_staged_facts_without_committing() {
        let origin = operation();
        let mut state = state(origin, 2);
        let score = score(origin, &[(0, 1)]);
        let before = state.ledger.usage().unwrap();
        assert_eq!(state.preflight(&score, 0, origin, 0, 2, 0, 4), Ok(()));
        assert_eq!(state.ledger.usage().unwrap(), before);
        state
            .prepare_admitted_block(
                &score,
                0,
                origin,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 2,
                },
            )
            .unwrap();
        assert_eq!(state.inputs.len(), 2);
        assert_eq!(
            state.inputs[0].note().unwrap().native_note_id,
            state.inputs[1].note().unwrap().native_note_id
        );
        assert_eq!(state.ledger.usage().unwrap().active_voices, 1);
    }

    #[test]
    fn successful_off_preflight_uses_block_peaks_including_partial_priming() {
        let origin = operation();
        let make = |pairs: &[(i64, i64)]| {
            let mut contract = contract(2);
            contract.ports[0].completion = crate::AudioNoteCompletionPolicy::SuccessfulOffBlock;
            contract.limits.output_ends = 0;
            contract.limits.live_voices = 0;
            contract.limits.retained_records = 1;
            let mut state = HostedNoteState::prepare(&contract).unwrap().unwrap();
            state.ledger.commit_confirmed_cold_entry(origin, 0).unwrap();
            let old = score(origin, pairs);
            let mut targets = old.targets().to_vec();
            targets[0].completion = contract.ports[0].completion;
            targets[0].limits = contract.limits;
            (
                state,
                PreparedNoteScore::from_test_parts(targets, old.events().to_vec()).unwrap(),
            )
        };
        let pairs = (0..1100).map(|n| (n * 2, n * 2 + 1)).collect::<Vec<_>>();
        let (state, score) = make(&pairs);
        let before = state.ledger.usage().unwrap();
        assert_eq!(state.preflight(&score, 0, origin, 0, 2200, 2199, 2), Ok(()));
        assert_eq!(state.ledger.usage().unwrap(), before);
        assert!(state.inputs.is_empty());
        // Partial priming [0,3) ends its own call before public [3,7).
        let (state, score) = make(&[(0, 2), (3, 6)]);
        assert_eq!(state.preflight(&score, 0, origin, 0, 7, 3, 4), Ok(()));
        assert_eq!(
            state.preflight(&score, 0, origin, 0, 7, 0, 7),
            Err(refusal("Note input event capacity"))
        );
        let (mut state, score) = make(&[(0, 1), (1, 2)]);
        state.preflight(&score, 0, origin, 0, 1, 0, 2).unwrap();
        state
            .prepare_admitted_block(
                &score,
                0,
                origin,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 1,
                },
            )
            .unwrap();
        state.accept_native_return(origin).unwrap();
        let before = state.ledger.usage().unwrap();
        assert_eq!(
            state.preflight(&score, 0, origin, 1, 1, 0, 2),
            Err(refusal("retained Note record capacity"))
        );
        assert_eq!(state.ledger.usage().unwrap(), before);
    }

    #[test]
    fn successful_off_preflight_refuses_adversarial_cached_identity_and_channel() {
        let origin = operation();
        let mut contract = contract(4);
        contract.ports[0].completion = crate::AudioNoteCompletionPolicy::SuccessfulOffBlock;
        contract.limits.output_ends = 0;
        contract.limits.live_voices = 0;
        let mut state = HostedNoteState::prepare(&contract).unwrap().unwrap();
        state.ledger.commit_confirmed_cold_entry(origin, 0).unwrap();
        let source = score(origin, &[(0, 1), (2, 3)]);
        let mut targets = source.targets().to_vec();
        targets[0].completion = contract.ports[0].completion;
        targets[0].limits = contract.limits;
        let mut events = source.events().to_vec();
        let first_id = events[0].note_id;
        events[2].note_id = first_id;
        events[3].note_id = first_id;
        let before = state.ledger.usage().unwrap();
        // Invalid cached IR cannot cross the same paired construction boundary
        // as production bind. This is still before provider/ledger/input work.
        assert_eq!(
            PreparedNoteScore::from_test_parts(targets.clone(), events).unwrap_err(),
            crate::AudioCompileError::InvalidPreparedGraph("duplicate authored Note On".into())
        );
        let mut events = source.events().to_vec();
        events[3].key = 61;
        assert_eq!(
            PreparedNoteScore::from_test_parts(targets.clone(), events).unwrap_err(),
            crate::AudioCompileError::InvalidPreparedGraph(
                "Off changed its original input port".into()
            )
        );
        targets[0].channel_count = 3;
        let narrowed =
            PreparedNoteScore::from_test_parts(targets, source.events().to_vec()).unwrap();
        assert_eq!(
            state.preflight(&narrowed, 0, origin, 0, 4, 3, 1),
            Err(refusal(
                "Note channel or completion differs from admitted contract"
            ))
        );
        assert_eq!(state.ledger.usage().unwrap(), before);
        assert!(state.inputs.is_empty());
    }

    #[test]
    fn actual_state_storage_matches_charge_and_end_sink_latches_unknown_flags() {
        use crate::AudioProcessorFactoryStorageBorrow as Storage;
        let origin = operation();
        let mut state = state(origin, 2);
        let mut bytes = Storage::complete(&state).unwrap().layout().size();
        state
            .visit_storage(&mut |owner| {
                bytes += owner.layout().size();
                Ok(())
            })
            .unwrap();
        assert_eq!(bytes, HostedNoteState::storage_bytes(&contract(2)).unwrap());
        let end_ptr = state.ends.as_ptr();
        let mut pcm = [1.0];
        let end = AudioNoteEndEvent {
            native_note_id: 0,
            port_index: -1,
            channel: -1,
            key: -1,
            flags: 4,
        };
        {
            let mut io = MainBusAudioIo {
                output_buses: &[],
                output_pcm: &mut [],
                channel_layout: AudioChannelLayout::Mono,
                frames: 1,
                pcm: &mut pcm,
                auxiliary_buses: &[],
                auxiliary_pcm: &[],
                tail: &mut None,
                generated: None,
                notes: Some(NoteBlockIo {
                    inputs: &state.inputs,
                    ends: &mut state.ends,
                    end_limit: state.end_limit,
                    ports: state.ports,
                    refused: &mut state.output_refused,
                }),
            };
            assert!(!io.try_push_note_end(end));
            assert!(!io.try_push_note_end(AudioNoteEndEvent { flags: 0, ..end }));
        }
        assert!(state.ends.is_empty());
        assert_eq!(state.ends.as_ptr(), end_ptr);
        assert_eq!(
            state.accept_native_return(origin),
            Err(refusal("Note End retention refused"))
        );
        assert_eq!(pcm, [1.0]);
    }
}
