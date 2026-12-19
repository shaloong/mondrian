use super::*;

/// Source views are borrowed for exactly one submitted Render, including its cancel drain.
pub(super) struct ExchangeInputs<'a> {
    pub(super) timing: &'a OpenFxRenderTiming,
    pub(super) sampling: mondrian_core::ImageSampling,
    pub(super) initial_source_count: usize,
    pub(super) action: FrameAction,
    pub(super) named_inputs: Option<&'a [named_inputs::DeliveredInput]>,
    pub(super) borrowed_current: Option<source_frames::SourceFrame<'a>>,
    pub(super) borrowed_history: &'a [source_frames::SourceFrame<'a>],
}

/// Charges and target ownership remain with render_inner on every exit path.
pub(super) struct RenderResources<'a> {
    pub(super) held_input_bytes: &'a mut usize,
    pub(super) input_metadata_bytes: usize,
    pub(super) memory_admission: &'a mut Option<MemoryAdmission>,
    pub(super) suite_grant: &'a mut usize,
    pub(super) target_refusal: &'a mut Option<mondrian_effects::EffectProcessorHostResourceRefusal>,
    pub(super) output_owner: Option<&'a mut NativeOutputAllocation>,
}

struct OutputRequest {
    action: FrameAction,
    spec: output_image::ImageSpec,
    reusable_device_bytes: usize,
}

impl OpenFxFilterSession {
    pub(super) fn await_render(
        &mut self,
        observation: RenderObservation<'_, impl ParentProbe>,
        budget: &mut question_budget::QuestionExecutionBudget,
        mut submission_stop: Option<OpenFxHostError>,
        inputs: ExchangeInputs<'_>,
        mut resources: RenderResources<'_>,
    ) -> Result<Response, OpenFxHostError> {
        let RenderObservation { owner: services, gui, probe } = observation;
        let ExchangeInputs {
            timing,
            sampling,
            initial_source_count,
            action,
            named_inputs,
            borrowed_current,
            borrowed_history,
        } = inputs;
        use mondrian_effects::{
            EffectProcessorQuestionReply as Reply, EffectProcessorQuestionState as State,
        };
        let purpose = action.wire_purpose();
        self.control.set_nonblocking(true).map_err(control_error)?;
        let allows_expired_retirement = self.render_mode == OpenFxRenderMode::Independent
            && self.backend == OpenFxRenderBackend::Cpu
            && !gui.is_open()
            && !gui.is_user_edited()
            && services.allows_expired_retirement();
        let mut stopped = None;
        let mut cancel_sent = false;
        // Render is committed. Only a partial reply can now leave the
        // control stream unable to carry a matching retirement Cancel.
        let mut progress = PacketWriteProgress::Complete;
        let mut drain_deadline = None;
        let mut progress_revision = 0;
        let mut last_service = 0;
        let render_invocation = self
            .last_invocation
            .checked_add(1)
            .ok_or_else(|| unavailable("native Render invocation exhausted"))?;
        let mut active: Option<ActiveQuestion> = None;
        let mut instance_request_seen = false;
        let mut pending_instance: Option<InstanceClaim> = None;
        let mut instance_refusal = None;
        let mut pending_render: Option<RenderWait> = None;
        let mut render_ordinal = 0u64;
        let mut pending_staging = None;
        let mut regional_cpu_staging = false;
        let mut pending_suite: Option<(u64, usize)> = None;
        let mut last_suite_request = 0u64;
        let initial_suite_grant = self.retained_suite_memory_bytes();
        let mut pending_input: Option<source_input::InputIdentity> = None;
        let mut output_requested = false;
        let mut last_input = 0u64;
        let borrowed_for = |identity: source_input::InputIdentity| {
            if identity.clip != source_input::InputClip::Source {
                return None;
            }
            borrowed_current.filter(|source| identity.time == source.time).or_else(|| {
                borrowed_history.iter().find(|source| identity.time == source.time).copied()
            })
        };
        let output_format = self.input_format;
        let input_contract = |clip: source_input::InputClip| {
            if let Some(inputs) = named_inputs {
                let input = inputs.iter().find(|v| v.clip == clip).ok_or_else(|| {
                    source_input::delivery_error("requested clip has no original input binding")
                })?;
                Ok((
                    OpenFxRenderTiming {
                        first_frame: input.range.first,
                        last_frame: input.range.last,
                        ..timing.clone()
                    },
                    input.sampling,
                    input.format(),
                    Some(input.current),
                ))
            } else if clip == source_input::InputClip::Source {
                Ok((timing.clone(), sampling, output_format, None))
            } else {
                Err(source_input::delivery_error(
                    "named clip cannot use a legacy Source binding",
                ))
            }
        };
        // Every exit clears only its original GUI service, including protocol,
        // native, cancellation and timeout errors. No borrowed native data is
        // retained in the product and no completed DSP invocation is replayed.
        let result = (|| loop {
            // The writer checks the owner even after the final Render byte.
            // Only cancellation enters the synchronous drain.
            if let Some(error) = submission_stop.take() {
                match error {
                    OpenFxHostError::Canceled => stopped = Some(error),
                    _ => return Err(error),
                }
            }
            if stopped.is_none() {
                match services.observe(OpenFxRenderObservation::Checkpoint) {
                    Ok(_) => {}
                    Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                    Err(error) => return Err(error),
                }
                self.process.check_liveness()?;
                if stopped.is_none() && budget.check(Instant::now()).is_err() {
                    return Err(OpenFxHostError::DeadlineExceeded);
                }
            }
            if stopped.is_some() && !cancel_sent {
                pending_instance = None;
                pending_render = None;
                let deadline = budget
                    .cancellation_deadline(Instant::now(), RETIRE)
                    .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                drain_deadline = Some(deadline);
                let request = Request::Cancel { owner: self.owner, sequence: self.sequence };
                self.request_writer.write(
                    &mut self.control,
                    &request,
                    deadline,
                    &mut || {
                        if Instant::now() >= deadline {
                            Err(OpenFxHostError::DeadlineExceeded)
                        } else {
                            Ok(())
                        }
                    },
                    &mut progress,
                )?;
                cancel_sent = true;
                #[cfg(test)]
                probe.event(ProbeEvent::CancelCommitted);
            }
            if let Some(claim) = pending_instance.as_mut()
                && let Some((decision, contention)) = self.process.poll_instance(claim)?
            {
                let policy = claim.policy;
                pending_instance = None;
                instance_refusal = contention;
                let deadline = budget
                    .deadline()
                    .ok_or_else(|| unavailable("instance admission lost its original deadline"))?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::InstanceReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        policy,
                        decision,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if let Some(waiting) = pending_render.as_mut() {
                match waiting.poll() {
                    render_admission::Admission::Granted(lease) => {
                        self.process.render_lease = Some((render_ordinal, lease));
                        pending_render = None;
                        let deadline = budget.deadline().ok_or_else(|| {
                            unavailable("native Render grant has no active deadline")
                        })?;
                        let sent = self.request_writer.write(
                            &mut self.control,
                            &Request::RenderGrant {
                                owner: self.owner,
                                sequence: self.sequence,
                                ordinal: render_ordinal,
                            },
                            deadline,
                            &mut || {
                                check_owner(
                                    &mut || {
                                        services
                                            .observe(OpenFxRenderObservation::Checkpoint)
                                            .map(|_| ())
                                    },
                                    deadline,
                                )
                            },
                            &mut progress,
                        );
                        match sent {
                            Err(error @ OpenFxHostError::Canceled)
                                if progress != PacketWriteProgress::Partial =>
                            {
                                stopped = Some(error);
                            }
                            other => other?,
                        }
                        continue;
                    }
                    render_admission::Admission::DependencyCycle => {
                        stopped = Some(OpenFxHostError::RenderDependencyCycle(
                            self.plugin_identifier.clone(),
                        ));
                        continue;
                    }
                    render_admission::Admission::Occupied => {}
                }
            }
            let deadline = drain_deadline.or_else(|| budget.deadline());
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            if stopped.is_none()
                && active.is_none()
                && let Some((previous_bytes, required_bytes)) = pending_staging.take()
            {
                let mut admission = resources.memory_admission.unwrap_or_default();
                let transient = admission
                    .transient_bytes
                    .checked_add(required_bytes - previous_bytes)
                    .ok_or_else(|| invalid("Output staging charge overflows"))?;
                admission.working_bytes = transient
                    .checked_add(*resources.held_input_bytes)
                    .and_then(|bytes| bytes.checked_add(resources.input_metadata_bytes))
                    .ok_or_else(|| invalid("simultaneous input and output storage overflows"))?;
                admission.native_required_bytes = required_bytes;
                let granted = services.acquire_memory(admission.working_bytes)?;
                admission.granted = granted;
                if granted {
                    admission.staging_bytes = required_bytes;
                    admission.transient_bytes = transient;
                }
                *resources.memory_admission = Some(admission);
                match services.observe(OpenFxRenderObservation::Checkpoint) {
                    Ok(_) => {}
                    Err(error @ OpenFxHostError::Canceled) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                let deadline = deadline
                    .ok_or_else(|| unavailable("memory admission lost its original deadline"))?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::MemoryReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        service: MemoryService::OutputStaging { previous_bytes },
                        required_bytes,
                        granted,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && active.is_none()
                && let Some((ordinal, required_bytes)) = pending_suite.take()
            {
                let growth = required_bytes.saturating_sub(*resources.suite_grant);
                let output_bytes =
                    resources.memory_admission.map_or(0, |admission| admission.transient_bytes);
                let held = resources
                    .held_input_bytes
                    .checked_add(resources.input_metadata_bytes)
                    .and_then(|bytes| bytes.checked_add(output_bytes))
                    .ok_or_else(|| invalid("simultaneous input and output storage overflows"))?;
                let granted = if growth == 0 {
                    true
                } else if resources
                    .memory_admission
                    .is_some_and(|v| !v.granted && v.transient_bytes != 0)
                {
                    false
                } else if let Some(required) = held.checked_add(growth) {
                    services.acquire_suite_growth(growth, required)?
                } else {
                    false
                };
                if granted {
                    *resources.suite_grant = (*resources.suite_grant).max(required_bytes);
                }
                let deadline = deadline.ok_or_else(|| {
                    unavailable("suite memory admission lost its active deadline")
                })?;
                self.request_writer.write(
                    &mut self.control,
                    &Request::MemoryReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        service: MemoryService::PluginSuite { ordinal },
                        required_bytes,
                        granted,
                    },
                    deadline,
                    &mut || {
                        check_owner(
                            &mut || {
                                services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ())
                            },
                            deadline,
                        )
                    },
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && active.is_none()
                && let Some(identity) = pending_input.take()
            {
                let deadline = budget
                    .deadline()
                    .ok_or_else(|| unavailable("input resolution has no active budget"))?;
                let domain_bytes = resources.memory_admission.map_or(0, |m| m.transient_bytes);
                let (source_timing, source_sampling, source_format, source_current) =
                    input_contract(identity.clip)?;
                let request = source_input::InputRequest {
                    clip: identity.clip,
                    negotiated: matches!(identity.clip, source_input::InputClip::Named { .. })
                        .then_some((source_format, source_sampling)),
                    time: identity.time,
                    held_native_bytes: resources
                        .held_input_bytes
                        .checked_add(domain_bytes)
                        .and_then(|n| n.checked_add(resources.input_metadata_bytes))
                        .ok_or_else(|| {
                            source_input::delivery_error("held input/output storage overflows")
                        })?,
                    deadline,
                    region: match identity.purpose {
                        source_input::InputPurpose::Region { bounds } => Some(bounds),
                        _ => None,
                    },
                };
                // A producer may fail/cancel while the native getImage call is
                // awaiting this reply. Retain its original error and backing,
                // then use the existing bounded Cancel/terminal handshake so
                // native teardown can finish before process retirement. A
                // partial wire write below remains an immediate retirement.
                let start = probe.start();
                let source = (|| -> Result<_, OpenFxHostError> {
                    let borrowed = borrowed_for(identity);
                    if identity.purpose == source_input::InputPurpose::Geometry {
                        let geometry = if let Some(source) = borrowed {
                            source_input::InputGeometry {
                                time: source.time,
                                x: source.rod.x1,
                                y: source.rod.y1,
                                width: source.rod.x2 - source.rod.x1,
                                height: source.rod.y2 - source.rod.y1,
                                pixel_aspect_ratio: source_sampling.sample_aspect_ratio().to_f64(),
                                canonical_rod: source.canonical_rod,
                            }
                        } else {
                            render_admission::resolve_source(
                                self.process.render_lease.as_ref().map(|(_, lease)| lease),
                                || services.resolve_geometry(request),
                            )?
                        };
                        source_input::check_input_owner(services, deadline)?;
                        geometry
                            .validate_for_clip(
                                identity.time,
                                &source_timing,
                                source_sampling,
                                identity.clip,
                            )
                            .map_err(source_input::classify_delivery_error)?;
                        if let Some(current) = source_current {
                            geometry
                                .validate_against_current(current)
                                .map_err(source_input::classify_delivery_error)?;
                        }
                        return Ok(source_input::InputValue::Geometry(geometry));
                    }
                    let resolved;
                    let (source, selection, returned_bytes) = if let Some(source) = borrowed {
                        // The scalar executor already charges and loans this
                        // complete raster. Admit only the new packed mapping.
                        (source, request.region, 0)
                    } else {
                        let result = render_admission::resolve_source(
                            self.process.render_lease.as_ref().map(|(_, lease)| lease),
                            || services.resolve_input(request),
                        );
                        source_input::check_input_owner(services, deadline)?;
                        resolved = result?;
                        if let Some(current) = source_current {
                            source_input::InputGeometry::from_resolved(identity.time, &resolved)
                                .and_then(|geometry| geometry.validate_against_current(current))
                                .map_err(source_input::classify_delivery_error)?;
                        }
                        if resolved.frame().extent().is_empty() {
                            if request.region.is_some() {
                                return Err(source_input::delivery_error(
                                    "nonempty Source region returned no coverage",
                                ));
                            }
                            let geometry = source_input::admit_absent_input(
                                &resolved,
                                request,
                                &source_timing,
                                source_sampling,
                                source_format,
                                services,
                            )
                            .map_err(source_input::classify_delivery_error)?;
                            return Ok(source_input::InputValue::Absent(geometry));
                        }
                        (
                            source_frames::SourceFrame {
                                time: identity.time,
                                x: resolved.x,
                                y: resolved.y,
                                frame: resolved.frame().view(),
                                rod: resolved.rod,
                                canonical_rod: resolved.canonical_rod,
                            },
                            None,
                            resolved.frame().retained_bytes(),
                        )
                    };
                    let delivery = source_frames::Delivery::acquire_frame(
                        source,
                        identity
                            .clip
                            .frame_domain(&source_timing, source_sampling, source_format)?
                            .with_layout(
                                identity
                                    .layout
                                    .ok_or_else(|| invalid("pixel request lacks native layout"))?,
                            ),
                        selection,
                        source_frames::SourceReuse {
                            scratch: services.image_scratch(),
                            pending: &self.pending_inputs,
                        },
                        #[cfg(target_os = "macos")]
                        Some(
                            self.source_transfer
                                .as_mut()
                                .ok_or_else(|| unavailable("native Source channel is absent"))?,
                        ),
                        &mut |service| match service {
                            source_frames::DeliveryService::Checkpoint => {
                                source_input::check_input_owner(services, deadline).map(|()| true)
                            }
                            source_frames::DeliveryService::Memory(bytes)
                            | source_frames::DeliveryService::ReusableMemory(bytes) => {
                                let required = request
                                    .held_native_bytes
                                    .checked_add(bytes)
                                    .and_then(|n| n.checked_add(returned_bytes))
                                    .ok_or_else(|| {
                                        source_input::delivery_error("input/output grant overflows")
                                    })?;
                                match service {
                                    source_frames::DeliveryService::ReusableMemory(_) => {
                                        services.acquire_reusable_source(bytes, required)
                                    }
                                    _ => services.acquire_memory(required),
                                }
                            }
                        },
                    )
                    .map_err(source_input::classify_delivery_error)?;
                    *resources.held_input_bytes = resources
                        .held_input_bytes
                        .checked_add(delivery.transient_backing_bytes())
                        .ok_or_else(|| invalid("held Source backing overflows"))?;
                    // Publication retains the backing under the committed
                    // Render. An incomplete reply retires that worker.
                    #[cfg(target_os = "windows")]
                    let delivery = delivery.duplicate_for_worker(&self.process.child)?;
                    #[cfg(target_os = "linux")]
                    let delivery = delivery.send_for_callback(
                        &self.process.descriptors,
                        descriptor_channel::InputReply {
                            sequence: self.sequence,
                            service: identity.service,
                        },
                    )?;
                    let source = delivery.publish(
                        #[cfg(target_os = "macos")]
                        self.source_transfer.as_ref(),
                        &mut self.pending_inputs,
                    )?;
                    Ok(match request.region {
                        Some(bounds) => source_input::InputValue::Region { bounds, source },
                        None => source_input::InputValue::Pixels(source),
                    })
                })();
                probe.serviced_input(start);
                let source = match source {
                    Ok(source) => source,
                    Err(error @ (OpenFxHostError::InputFailed(_) | OpenFxHostError::Canceled)) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                self.request_writer.write(
                    &mut self.control,
                    &Request::InputReply {
                        owner: self.owner,
                        sequence: self.sequence,
                        identity,
                        source,
                    },
                    deadline,
                    &mut || source_input::check_input_owner(services, deadline),
                    &mut progress,
                )?;
                continue;
            }
            if stopped.is_none()
                && let Some(question) = active.as_mut()
            {
                match services.observe(OpenFxRenderObservation::Question(&question.question)) {
                    Err(error @ OpenFxHostError::Canceled) => {
                        stopped = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                    Ok(State::Pending) => {}
                    Ok(State::Presented) => {
                        if !question.presented {
                            budget
                                .presented(question.identity, Instant::now())
                                .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                            question.presented = true;
                        }
                    }
                    Ok(state @ (State::Unavailable | State::Answered(_))) => {
                        let reply = match state {
                            State::Answered(Reply::Yes) => question::QuestionReply::Yes,
                            State::Answered(Reply::No) => question::QuestionReply::No,
                            _ => question::QuestionReply::Dismissed,
                        };
                        // A Yes/No without an actually painted original modal
                        // is not a real user reply and cannot unblock native.
                        let reply =
                            if !question.presented && reply != question::QuestionReply::Dismissed {
                                // The suite cannot invent a user answer. A product
                                // response without actual presentation is Failed;
                                // the plugin may legally continue its Render.
                                question::QuestionReply::Dismissed
                            } else {
                                reply
                            };
                        if question.presented {
                            budget
                                .answered(question.identity, Instant::now())
                                .map_err(|_| OpenFxHostError::DeadlineExceeded)?;
                        }
                        let deadline = budget.deadline().ok_or_else(|| {
                            unavailable("Question reply did not resume its active budget")
                        })?;
                        let request = Request::QuestionReply {
                            owner: self.owner,
                            sequence: self.sequence,
                            identity: question.identity,
                            reply,
                        };
                        self.request_writer.write(
                            &mut self.control,
                            &request,
                            deadline,
                            &mut || {
                                self.process.check(
                                    &mut || {
                                        services
                                            .observe(OpenFxRenderObservation::Checkpoint)
                                            .map(|_| ())
                                    },
                                    deadline,
                                )
                            },
                            &mut progress,
                        )?;
                        let original = active
                            .take()
                            .ok_or_else(|| unavailable("Question reply lost its service"))?;
                        let _ = services
                            .observe(OpenFxRenderObservation::QuestionEnded(&original.question));
                        continue;
                    }
                }
            }
            probe.event(ProbeEvent::PollStep);
            let response = match self.response_reader.step::<Response>(&mut self.control) {
                Ok(Some(response)) => response,
                Ok(None) => {
                    if self.response_reader.made_io_progress() {
                        probe.event(ProbeEvent::ReadMadeProgress);
                        continue;
                    }
                    let wait = deadline.map_or(Duration::from_millis(1), |deadline| {
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(1))
                    });
                    if !wait.is_zero() {
                        let start = probe.start();
                        // Prepare one private allocation chunk only after an
                        // empty read. The next iteration checks the owner and
                        // reads IPC again before any further preparation.
                        if cfg!(any(target_os = "windows", target_os = "linux"))
                            && stopped.is_none()
                            && active.is_none()
                            && let Some(bytes) = resources
                                .output_owner
                                .as_deref_mut()
                                .and_then(NativeOutputAllocation::prepare_next_pages)
                                .or_else(|| {
                                    self.process
                                        .pending_output
                                        .as_mut()
                                        .and_then(output_image::Pending::prepare_next_pages)
                                })
                        {
                            probe.prepared_output_pages(bytes, start);
                            continue;
                        }
                        pump::wait_readable(&self.control, wait).map_err(control_error)?;
                        probe.slept(wait, start);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            if let Response::RenderNeeded { owner, sequence, ordinal } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || render_ordinal.checked_add(1) != Some(ordinal)
                    || pending_render.is_some()
                    || self.process.render_lease.is_some()
                    || !self
                        .process
                        .instance_lease
                        .as_ref()
                        .is_some_and(|lease| lease.policy.exclusive_render)
                    || purpose == FramePurpose::OutputDomain
                {
                    return Err(invalid("Render entry lost its current native action"));
                }
                render_ordinal = ordinal;
                if stopped.is_none() {
                    pending_render =
                        Some(RenderWait::new(&self.plugin_identifier, owner, sequence));
                }
                continue;
            }
            if let Response::RenderReturned { owner, sequence, ordinal } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || !self
                        .process
                        .render_lease
                        .as_ref()
                        .is_some_and(|(active, _)| *active == ordinal)
                {
                    return Err(invalid("Render return lost its current native action"));
                }
                self.process.render_lease = None;
                continue;
            }
            if let Response::DeviceBackingReleased { owner, sequence, bytes } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || bytes == 0
                    || bytes != self.retained_device_bytes()
                    || output_requested
                {
                    return Err(invalid(
                        "device backing release lost its exact active charge",
                    ));
                }
                services.release_device_backing(bytes)?;
                self.worker_residency.device_bytes = 0;
                continue;
            }
            if let Response::InputNeeded { owner, sequence, identity } = response {
                let (source_timing, _, _, _) = input_contract(identity.clip)?;
                if owner != self.owner
                    || sequence != self.sequence
                    || (!services.resolves_input() && borrowed_for(identity).is_none())
                    || !identity.clip.admitted_by(&self.input_layout)
                    || match (identity.purpose, identity.layout) {
                        (source_input::InputPurpose::Geometry, None) => false,
                        (source_input::InputPurpose::Geometry, Some(_)) | (_, None) => true,
                        (_, Some(layout)) => {
                            !self.input_layout.allows_components(identity.clip, layout.components)
                        }
                    }
                    || last_input.checked_add(1) != Some(identity.service)
                    || identity.service
                        > source_input::MAX_INPUT_SERVICES * self.input_layout.input_count() as u64
                    || !identity.clip.admits_request_time(&source_timing, identity.time)
                    || matches!(identity.purpose, source_input::InputPurpose::Region { bounds } if !bounds.valid() || bounds.is_empty())
                    || (self.backend != OpenFxRenderBackend::Cpu
                        && (identity.service != 1
                            || identity.clip != source_input::InputClip::Source
                            || identity.time != source_timing.frame
                            || identity.purpose != source_input::InputPurpose::Pixels
                            || !identity.layout.is_some_and(|layout| {
                                layout.components == OpenFxClipComponent::Rgba
                                    && matches!(
                                        layout.depth,
                                        NativePixelDepth::Float | NativePixelDepth::Half
                                    )
                            })))
                    || pending_input.is_some()
                    || resources.memory_admission.is_some_and(|m| !m.granted)
                {
                    return Err(unavailable(
                        "input request lost its exact current work identity",
                    ));
                }
                if identity.service as usize
                    > 2 * (256 * self.input_layout.input_count() - initial_source_count)
                {
                    return Err(source_input::delivery_error(
                        "additional Source value count exceeds policy",
                    ));
                }
                last_input = identity.service;
                if stopped.is_none() {
                    pending_input = Some(identity);
                }
                continue;
            }
            if let Response::OutputNeeded { owner, sequence, spec, reusable_device_bytes } =
                response
            {
                if owner != self.owner
                    || sequence != self.sequence
                    || purpose.image_coverage().is_none()
                    || output_requested
                    || self.process.pending_output.is_some()
                    || resources.memory_admission.is_some()
                    || active.is_some()
                {
                    return Err(unavailable(
                        "complete-image allocation lost its current work identity",
                    ));
                }
                purpose.image_coverage().expect("image target guard").validate_spec(spec)?;
                spec.validate_backend(self.backend)?;
                if spec.is_empty() || spec.sampling() != sampling {
                    return Err(unavailable("invalid complete-image allocation grid"));
                }
                spec.origin(self.height)?;
                output_requested = true;
                if stopped.is_some() {
                    continue;
                }
                stopped = self.reply_to_output_request(
                    OutputRequest { action, spec, reusable_device_bytes },
                    services,
                    budget,
                    probe,
                    &mut resources,
                    &mut progress,
                    &mut regional_cpu_staging,
                )?;
                continue;
            }
            if let Response::InstanceNeeded { owner, sequence, policy } = response {
                if owner != self.owner || sequence != self.sequence || instance_request_seen {
                    return Err(unavailable(
                        "instance request lost its current native action",
                    ));
                }
                instance_request_seen = true;
                if stopped.is_none() {
                    pending_instance =
                        Some(InstanceClaim::new(&self.plugin_identifier, policy, owner));
                }
                continue;
            }
            if let Response::MemoryNeeded { owner, sequence, service, required_bytes } = response {
                if let MemoryService::PluginSuite { ordinal } = service {
                    if owner != self.owner
                        || sequence != self.sequence
                        || !services.meters_suite_memory()
                        || required_bytes == 0
                        || last_suite_request.checked_add(1) != Some(ordinal)
                        || pending_suite.is_some()
                        || pending_staging.is_some()
                    {
                        return Err(unavailable(
                            "suite memory lost its current allocation request",
                        ));
                    }
                    last_suite_request = ordinal;
                    if stopped.is_none() {
                        pending_suite = Some((ordinal, required_bytes));
                    }
                    continue;
                }
                let MemoryService::OutputStaging { previous_bytes } = service else {
                    return Err(unavailable("unrecognized transient memory request"));
                };
                let valid_staging = match (purpose, *resources.memory_admission) {
                    (_, Some(prior))
                        if regional_cpu_staging
                            || (purpose == FramePurpose::Pixels && previous_bytes != 0) =>
                    {
                        prior.granted
                            && previous_bytes == prior.staging_bytes
                            && required_bytes > previous_bytes
                            && self.backend == OpenFxRenderBackend::Cpu
                            && valid_transient_raster_bytes(required_bytes)
                    }
                    (FramePurpose::Pixels, None) => {
                        previous_bytes == 0
                            && self
                                .backend
                                .admits_viewport_transient(required_bytes, self.frame_bytes)
                    }
                    _ => false,
                };
                if owner != self.owner
                    || sequence != self.sequence
                    || !valid_staging
                    || pending_staging.is_some()
                    || pending_suite.is_some()
                {
                    return Err(unavailable(
                        "transient allocation lost its current bounded work identity",
                    ));
                }
                if stopped.is_none() {
                    pending_staging = Some((previous_bytes, required_bytes));
                }
                continue;
            }
            if let Response::Question { owner, sequence, identity, text } = response {
                if owner != self.owner
                    || sequence != self.sequence
                    || identity.invocation != render_invocation
                    || identity.native_owner == 0
                    || identity.service <= last_service
                    || self.native_owner.is_some_and(|old| old != identity.native_owner)
                    || !gui.is_open()
                    || !gui.allows_question()
                    || text.kind() != mondrian_effects::EffectProcessorNoticeKind::Information
                    || active.is_some()
                {
                    return Err(unavailable(
                        "Question lost its exact current GUI/native work identity",
                    ));
                }
                last_service = identity.service;
                self.native_owner = Some(identity.native_owner);
                if stopped.is_some() {
                    continue;
                }
                let id = mondrian_effects::EffectProcessorQuestionId::new(
                    identity.native_owner,
                    identity.invocation,
                    identity.service,
                )
                .ok_or_else(|| unavailable("Question service coordinates are invalid"))?;
                active = Some(ActiveQuestion {
                    identity,
                    presented: false,
                    question: mondrian_effects::EffectProcessorLiveQuestion {
                        owner: self.owner,
                        origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                            process_id: self.process_id,
                        },
                        id,
                        text,
                    },
                });
                continue;
            }
            if let Response::Progress { owner, sequence, revision, native_owner, progress } =
                response
            {
                if owner != self.owner
                    || sequence != self.sequence
                    || revision <= progress_revision
                    || native_owner == 0
                    || self.native_owner.is_some_and(|old| old != native_owner)
                    || progress.generation() < self.progress_generation
                {
                    return Err(unavailable(
                        "live progress lost its exact native work identity",
                    ));
                }
                probe.event(ProbeEvent::ProgressPacket);
                progress_revision = revision;
                self.progress_generation = progress.generation();
                self.native_owner = Some(native_owner);
                if stopped.is_none() {
                    match services.observe(OpenFxRenderObservation::Checkpoint) {
                        Ok(_) => {}
                        Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                        Err(error) => return Err(error),
                    }
                }
                if stopped.is_none() {
                    let progress = mondrian_effects::EffectProcessorLiveProgress {
                        owner: self.owner,
                        origin: mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                            process_id: self.process_id,
                        },
                        native_owner,
                        invocation: render_invocation,
                        revision,
                        progress,
                    };
                    match services.observe(OpenFxRenderObservation::Progress(progress)) {
                        Ok(_) => {}
                        Err(error @ OpenFxHostError::Canceled) => stopped = Some(error),
                        Err(error) => return Err(error),
                    }
                }
                continue;
            }
            if stopped.is_some() {
                if !self.release_settled_frame_backing(&response, false) {
                    return Err(unavailable("cancel completion lost its current work"));
                }
                if matches!(response, Response::Canceled { actions_closed: true, .. }) {
                    self.process.state = ProcessState::Retiring;
                    self.stopped_retirement = Some(StoppedRenderRetirement {
                        deadline: Instant::now() + RETIRE,
                        transient_bytes: *resources.suite_grant - initial_suite_grant,
                        phase: StoppedRenderPhase::ActionsClosed {
                            allow_deferral: allows_expired_retirement,
                        },
                    });
                }
                return Ok(response);
            }
            if active.is_some()
                || pending_input.is_some()
                || pending_render.is_some()
                || pending_instance.is_some()
            {
                return Err(unavailable(
                    "native completed while its Question was unacknowledged",
                ));
            }
            if let Response::Rejected { sequence, status: INSTANCE_BUSY } = response
                && sequence == self.sequence
            {
                let class_origin = instance_refusal.ok_or_else(|| {
                    invalid("native instance refusal lost the blocking class identity")
                })?;
                if !self.release_settled_frame_backing(&response, false) {
                    return Err(invalid(
                        "native instance refusal lost its terminal ownership",
                    ));
                }
                return Err(OpenFxHostError::SingleInstanceBusy {
                    identifier: self.plugin_identifier.clone(),
                    class_origin,
                });
            }
            return Ok(response);
        })();
        if let Some(original) = active.take() {
            let _ = services.observe(OpenFxRenderObservation::QuestionEnded(&original.question));
        }
        if (stopped.is_some() || result.is_err())
            && let Some((_, lease)) = &self.process.render_lease
        {
            lease.detach();
        }
        // Once selected, the owner's stop is authoritative across the entire
        // drain. Preserve child/transport observation for retirement, but
        // never publish the drain response or attribute its error to DSP.
        if let Some(reason) = stopped {
            if let Err(error) = result {
                tracing::debug!(pid = %self.process_id, %error, "OpenFX stop drain ended with an error");
            }
            return Err(reason);
        }
        if matches!(result, Err(OpenFxHostError::DeadlineExceeded))
            && progress != PacketWriteProgress::Partial
        {
            self.mark_expired_retirement(
                budget,
                allows_expired_retirement,
                *resources.held_input_bytes,
                resources.input_metadata_bytes,
                *resources.memory_admission,
                *resources.suite_grant - initial_suite_grant,
            );
        }
        result
    }

    // A cancellation before writing, or after a complete packet, can be drained.
    // A partial packet must escape as an error to retire the transport.
    #[allow(clippy::too_many_arguments)]
    fn reply_to_output_request(
        &mut self,
        request: OutputRequest,
        services: &mut dyn source_input::RenderOwner,
        budget: &question_budget::QuestionExecutionBudget,
        _probe: &mut impl ParentProbe,
        resources: &mut RenderResources<'_>,
        progress: &mut PacketWriteProgress,
        regional_cpu_staging: &mut bool,
    ) -> Result<Option<OpenFxHostError>, OpenFxHostError> {
        let OutputRequest { action, spec, reusable_device_bytes } = request;
        let device_bytes = spec.backend_bytes();
        let resident_device_bytes = self.retained_device_bytes();
        if reusable_device_bytes != 0
            && (reusable_device_bytes != resident_device_bytes
                || reusable_device_bytes != device_bytes)
        {
            return Err(invalid(
                "device reuse does not match the settled charge and target",
            ));
        }
        if device_bytes != 0 && reusable_device_bytes != resident_device_bytes {
            return Err(invalid(
                "new device storage requested before releasing incompatible backing",
            ));
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        let opencl_output = services.opencl_output();
        let storage = output_image::TargetStorage::plan(
            &spec,
            action,
            self.height,
            self.input_format.with_alpha(spec.alpha()),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            opencl_output.as_ref(),
        )?;
        let backing_charge = storage.backing_charge()?;
        let scratch = services.image_scratch();
        let backing = scratch
            .as_ref()
            .filter(|_| storage.is_raster())
            .and_then(|scratch| scratch.borrow_output(spec.raster_byte_len()));
        let already_charged = backing.as_ref().is_some_and(|(_, charged)| *charged);
        let (transferred_bytes, cpu_copy_bytes) = if storage.is_raster() {
            let bytes = spec.graph_pixel_bytes();
            (bytes, bytes)
        } else {
            (backing_charge, 0)
        };
        let uncharged_bytes = spec.required_bytes_with_backing(backing_charge, cpu_copy_bytes)?
            - if already_charged { backing_charge } else { 0 }
            - reusable_device_bytes;
        let mut admission = MemoryAdmission::price(
            spec.raster_byte_len(),
            uncharged_bytes,
            storage.output_copy_scratch_charge(),
            *resources.held_input_bytes,
            resources.input_metadata_bytes,
            transferred_bytes,
        )?;
        let retained_raster_bytes = scratch.as_ref().map_or(0, |slot| slot.retained_bytes());
        let retain_as = scratch.filter(|scratch| {
            storage.is_raster() && backing.is_none() && scratch.can_allocate_output(backing_charge)
        });
        let new_raster_bytes = if retain_as.is_some() {
            backing_charge
        } else {
            0
        };
        let retain_device = device_bytes != 0
            && storage.allows_device_retention()
            && device_bytes
                .saturating_add(retained_raster_bytes)
                .saturating_add(new_raster_bytes)
                .saturating_add(self.retained_curve_bytes())
                <= services.reusable_backing_limit();
        // For a matching loan the device charge is already active.
        let new_device_bytes = if retain_device {
            device_bytes - reusable_device_bytes
        } else {
            0
        };
        let admitted = if new_raster_bytes != 0 || new_device_bytes != 0 {
            services.acquire_reusable_image_output(
                transferred_bytes,
                admission.working_bytes,
                new_raster_bytes,
                if retain_device { device_bytes } else { 0 },
            )?
        } else if services.acquire_image_output(transferred_bytes, admission.working_bytes)? {
            source_input::ImageBackingAdmission::Transient
        } else {
            source_input::ImageBackingAdmission::Refused
        };
        let retain_as = retain_as
            .filter(|_| admitted == source_input::ImageBackingAdmission::Retained)
            .map(|scratch| (scratch, backing_charge));
        let deadline = budget
            .deadline()
            .ok_or_else(|| unavailable("complete-image target lost deadline"))?;
        // Consume the plan on both paths so a refused Vulkan reservation is
        // released before the next owner checkpoint.
        let pending = match (admitted, storage) {
            (source_input::ImageBackingAdmission::Refused, _) => None,
            (_, storage) => {
                match storage.acquire(backing.map(|(view, _)| view), retain_as, services, deadline)
                {
                    Ok(target) => Some(target),
                    Err(OpenFxHostError::HostResourceRefused(refusal)) => {
                        *resources.target_refusal = Some(refusal);
                        None
                    }
                    Err(error @ OpenFxHostError::Canceled) => {
                        return Ok(Some(error));
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let mut checkpoint = || {
            check_owner(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
        };
        match checkpoint() {
            Ok(()) => {}
            Err(error @ OpenFxHostError::Canceled) => {
                return Ok(Some(error));
            }
            Err(error) => return Err(error),
        }
        // Install ownership before sending any native handles.
        self.process.pending_output = pending;
        let target = if let Some(pending) = self.process.pending_output.as_ref() {
            pending.reply(
                #[cfg(target_os = "macos")]
                self.source_transfer
                    .as_mut()
                    .ok_or_else(|| unavailable("native frame descriptor channel is absent"))?,
                #[cfg(target_os = "linux")]
                &self.process.descriptors,
                #[cfg(target_os = "linux")]
                self.sequence,
                #[cfg(target_os = "windows")]
                &self.process.child,
            )?
        } else {
            output_image::TargetReply::Refused
        };
        let retain_device = retain_device
            && self.process.pending_output.is_some()
            && (new_device_bytes == 0 || admitted == source_input::ImageBackingAdmission::Retained);
        admission.retained_device_bytes = if retain_device { device_bytes } else { 0 };
        admission.granted = self.process.pending_output.is_some();
        if !admission.granted {
            admission.transient_bytes = 0;
        }
        *regional_cpu_staging = admission.granted
            && self.backend == OpenFxRenderBackend::Cpu
            && spec.needs_cpu_staging();
        *resources.memory_admission = Some(admission);
        let written = self.request_writer.write(
            &mut self.control,
            &Request::OutputReply {
                owner: self.owner,
                sequence: self.sequence,
                spec,
                target,
                retain_device,
            },
            deadline,
            &mut checkpoint,
            progress,
        );
        #[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
        if *progress == PacketWriteProgress::Complete
            && self
                .process
                .pending_output
                .as_ref()
                .is_some_and(|output| output.external_spec().is_some())
        {
            _probe.event(ProbeEvent::ExternalOutputReplyCommitted);
        }
        match written {
            Err(error @ OpenFxHostError::Canceled)
                if *progress == PacketWriteProgress::Complete =>
            {
                // The reply is already on the stream. The original
                // worker can now consume Cancel and settle its loan.
                return Ok(Some(error));
            }
            other => other?,
        }
        Ok(None)
    }
}
