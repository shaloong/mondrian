use super::*;

/// Run one real Window/Surface and Device reopen over an already-open Project.
///
/// The event loop exits only after the fresh generation presents the exact
/// original Timeline picture or after a fail-closed timeout/error.
pub fn run_app_ui_surface_device_reopen_validation(
    initial_state: AppState,
    cycle_index: u32,
    operation_id: String,
    timeout: Duration,
) -> Result<AppUiSurfaceDeviceReopenValidationBatch, AppUiSurfaceDeviceReopenValidationError> {
    run_app_ui_surface_device_reopen_validation_batch(
        initial_state,
        vec![AppUiSurfaceDeviceReopenValidationRequest { cycle_index, operation_id, timeout }],
    )
}

/// One operation in a same-process Surface/Device validation batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUiSurfaceDeviceReopenValidationRequest {
    /// Recovery-cycle identity bound into the sealed receipt.
    pub cycle_index: u32,
    /// Unique operation identity bound into the sealed receipt.
    pub operation_id: String,
    /// Absolute wall-clock budget for this Window session.
    pub timeout: Duration,
}

struct AppUiPreparedSurfaceDeviceReopenValidationRequest {
    pub(super) cycle_index: u32,
    pub(super) operation_id: String,
    pub(super) timeout: Duration,
}

/// Mutually exclusive terminal class for a Surface/Device validation batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppUiSurfaceDeviceReopenValidationFailureKind {
    /// No operation was supplied.
    EmptyBatch,
    /// The bounded operation count was exceeded.
    TooManyOperations,
    /// A cycle/operation identity was invalid or replayed within the batch.
    InvalidOrReplayedIdentity,
    /// At least one operation supplied a zero timeout.
    ZeroTimeout,
    /// At least one absolute operation deadline could not be represented.
    DeadlineOverflow,
    /// No process-local event-loop owner could be constructed.
    EventLoopConstruction(AppUiEventLoopConstructionFailureKind),
    /// A per-operation absolute deadline could not be frozen before Window entry.
    OperationDeadlineOverflow,
    /// One Window operation failed after the event loop existed.
    WindowOperation,
    /// Operations succeeded but consuming App shutdown was incomplete.
    AppShutdownIncomplete,
}

/// Successful batch outcome retaining every final owner handback receipt.
#[derive(Debug)]
pub struct AppUiSurfaceDeviceReopenValidationBatch {
    submitted_request_count: usize,
    receipts: Vec<AppUiWindowRunReceipt>,
    event_loop_shutdown: AppUiEventLoopShutdownEvidence,
    app_shutdown: AppEnduranceShutdownEvidence,
}

impl AppUiSurfaceDeviceReopenValidationBatch {
    /// Number of operations admitted to this batch request.
    pub const fn submitted_request_count(&self) -> usize {
        self.submitted_request_count
    }

    /// Successful per-Window receipts in request order.
    pub fn receipts(&self) -> &[AppUiWindowRunReceipt] {
        &self.receipts
    }

    /// Event-loop Rust-owner handback evidence.
    pub const fn event_loop_shutdown(&self) -> AppUiEventLoopShutdownEvidence {
        self.event_loop_shutdown
    }

    /// Seal the EventLoop Rust-owner handback for durable batch evidence.
    pub fn event_loop_shutdown_receipt(
        &self,
    ) -> Result<AppUiEventLoopShutdownReceipt, AppUiEventLoopShutdownReceiptError> {
        AppUiEventLoopShutdownReceipt::seal(self.event_loop_shutdown)
    }

    /// Exact final consuming App shutdown evidence.
    pub const fn app_shutdown(&self) -> &AppEnduranceShutdownEvidence {
        &self.app_shutdown
    }

    /// Whether EventLoop and App ownership both returned cleanly.
    pub fn all_returned_authority_released(&self) -> bool {
        self.event_loop_shutdown.rust_owner_released() && self.app_shutdown.all_resources_released()
    }
}

#[derive(Debug)]
enum AppUiSurfaceDeviceReopenRequestFailureKind {
    EmptyBatch,
    TooManyOperations,
    InvalidOrReplayedIdentity,
    ZeroTimeout,
    DeadlineOverflow,
}

#[derive(Debug)]
enum AppUiSurfaceDeviceReopenPrimaryFailure {
    Request {
        kind: AppUiSurfaceDeviceReopenRequestFailureKind,
        diagnostic: String,
    },
    EventLoopConstruction {
        failure: AppUiEventLoopConstructionFailure,
    },
    OperationAdmission {
        cycle_index: u32,
        operation_id: String,
        diagnostic: String,
        event_loop_shutdown: AppUiEventLoopShutdownEvidence,
    },
    WindowOperation {
        cycle_index: u32,
        operation_id: String,
        diagnostic: String,
        window_shutdown: Option<Box<AppUiWindowClosedEvidence>>,
        event_loop_shutdown: AppUiEventLoopShutdownEvidence,
    },
    AppShutdownIncomplete {
        diagnostic: String,
        event_loop_shutdown: AppUiEventLoopShutdownEvidence,
    },
}

impl AppUiSurfaceDeviceReopenPrimaryFailure {
    pub(super) fn request(
        kind: AppUiSurfaceDeviceReopenRequestFailureKind,
        diagnostic: impl Into<String>,
    ) -> Self {
        Self::Request { kind, diagnostic: diagnostic.into() }
    }
}

/// Typed terminal failure retaining completed work and every available owner receipt.
#[derive(Debug)]
pub struct AppUiSurfaceDeviceReopenValidationError {
    primary: Box<AppUiSurfaceDeviceReopenPrimaryFailure>,
    submitted_request_count: usize,
    completed_receipts: Vec<AppUiWindowRunReceipt>,
    app_shutdown: Box<AppEnduranceShutdownEvidence>,
    cleanup_diagnostic: Option<String>,
}

impl AppUiSurfaceDeviceReopenValidationError {
    /// Number of operations supplied before request preflight.
    pub const fn submitted_request_count(&self) -> usize {
        self.submitted_request_count
    }

    /// Stable primary failure class; App cleanup never replaces it.
    pub fn kind(&self) -> AppUiSurfaceDeviceReopenValidationFailureKind {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::Request { kind, .. } => match kind {
                AppUiSurfaceDeviceReopenRequestFailureKind::EmptyBatch => {
                    AppUiSurfaceDeviceReopenValidationFailureKind::EmptyBatch
                }
                AppUiSurfaceDeviceReopenRequestFailureKind::TooManyOperations => {
                    AppUiSurfaceDeviceReopenValidationFailureKind::TooManyOperations
                }
                AppUiSurfaceDeviceReopenRequestFailureKind::InvalidOrReplayedIdentity => {
                    AppUiSurfaceDeviceReopenValidationFailureKind::InvalidOrReplayedIdentity
                }
                AppUiSurfaceDeviceReopenRequestFailureKind::ZeroTimeout => {
                    AppUiSurfaceDeviceReopenValidationFailureKind::ZeroTimeout
                }
                AppUiSurfaceDeviceReopenRequestFailureKind::DeadlineOverflow => {
                    AppUiSurfaceDeviceReopenValidationFailureKind::DeadlineOverflow
                }
            },
            AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction { failure } => {
                AppUiSurfaceDeviceReopenValidationFailureKind::EventLoopConstruction(failure.kind())
            }
            AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission { .. } => {
                AppUiSurfaceDeviceReopenValidationFailureKind::OperationDeadlineOverflow
            }
            AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation { .. } => {
                AppUiSurfaceDeviceReopenValidationFailureKind::WindowOperation
            }
            AppUiSurfaceDeviceReopenPrimaryFailure::AppShutdownIncomplete { .. } => {
                AppUiSurfaceDeviceReopenValidationFailureKind::AppShutdownIncomplete
            }
        }
    }

    /// Receipts completed before the terminal failure.
    pub fn completed_receipts(&self) -> &[AppUiWindowRunReceipt] {
        &self.completed_receipts
    }

    /// Failed Window cycle identity, when a Window operation started.
    pub fn failed_cycle_index(&self) -> Option<u32> {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission { cycle_index, .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation { cycle_index, .. } => {
                Some(*cycle_index)
            }
            _ => None,
        }
    }

    /// Failed Window operation identity, when a Window operation started.
    pub fn failed_operation_id(&self) -> Option<&str> {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission { operation_id, .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation { operation_id, .. } => {
                Some(operation_id)
            }
            _ => None,
        }
    }

    /// Original primary diagnostic before any App cleanup annotation.
    pub fn primary_diagnostic(&self) -> &str {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::Request { diagnostic, .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission { diagnostic, .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation { diagnostic, .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::AppShutdownIncomplete {
                diagnostic, ..
            } => diagnostic,
            AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction { failure } => {
                failure.diagnostic()
            }
        }
    }

    /// Additional App cleanup diagnostic, if cleanup failed after a primary error.
    pub fn cleanup_diagnostic(&self) -> Option<&str> {
        self.cleanup_diagnostic.as_deref()
    }

    /// Whether exact outer Window shutdown evidence was returned.
    pub fn window_shutdown(&self) -> Option<&AppUiWindowClosedEvidence> {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation { window_shutdown, .. } => {
                window_shutdown.as_deref()
            }
            _ => None,
        }
    }

    /// Event-loop shutdown evidence, present only after successful construction.
    pub fn event_loop_shutdown(&self) -> Option<AppUiEventLoopShutdownEvidence> {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation {
                event_loop_shutdown, ..
            }
            | AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission {
                event_loop_shutdown,
                ..
            }
            | AppUiSurfaceDeviceReopenPrimaryFailure::AppShutdownIncomplete {
                event_loop_shutdown,
                ..
            } => Some(*event_loop_shutdown),
            AppUiSurfaceDeviceReopenPrimaryFailure::Request { .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction { .. } => None,
        }
    }

    /// Seal EventLoop handback evidence when construction succeeded.
    pub fn event_loop_shutdown_receipt(
        &self,
    ) -> Result<Option<AppUiEventLoopShutdownReceipt>, AppUiEventLoopShutdownReceiptError> {
        self.event_loop_shutdown().map(AppUiEventLoopShutdownReceipt::seal).transpose()
    }

    /// Seal exact outer Window closure evidence when a Window run returned it.
    pub fn window_shutdown_receipt(
        &self,
    ) -> Result<Option<AppUiWindowClosedReceipt>, AppUiWindowClosedReceiptError> {
        self.window_shutdown().map(AppUiWindowClosedEvidence::seal_receipt).transpose()
    }

    /// Exact final consuming App shutdown evidence.
    pub fn app_shutdown(&self) -> &AppEnduranceShutdownEvidence {
        &self.app_shutdown
    }

    /// Whether all authority applicable to this failure class returned cleanly.
    pub fn all_returned_authority_released(&self) -> bool {
        let primary_released = match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::Request { .. }
            | AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction { .. } => true,
            AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission {
                event_loop_shutdown,
                ..
            } => event_loop_shutdown.rust_owner_released(),
            AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation {
                window_shutdown,
                event_loop_shutdown,
                ..
            } => {
                event_loop_shutdown.rust_owner_released()
                    && window_shutdown
                        .as_deref()
                        .is_some_and(AppUiWindowClosedEvidence::all_owned_authority_released)
            }
            AppUiSurfaceDeviceReopenPrimaryFailure::AppShutdownIncomplete {
                event_loop_shutdown,
                ..
            } => event_loop_shutdown.rust_owner_released(),
        };
        primary_released
            && self.app_shutdown.all_resources_released()
            && self.cleanup_diagnostic.is_none()
    }
}

impl std::fmt::Display for AppUiSurfaceDeviceReopenValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.primary.as_ref() {
            AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction { failure } => {
                write!(
                    formatter,
                    "could not create the Surface validation event loop: {failure}"
                )?;
            }
            _ => formatter.write_str(self.primary_diagnostic())?,
        }
        if let Some(cleanup) = &self.cleanup_diagnostic {
            write!(formatter, "; consuming App cleanup also failed: {cleanup}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AppUiSurfaceDeviceReopenValidationError {}

/// Run orthogonal Surface/Device reopen sessions on one process-local event loop.
///
/// The same App owner crosses every operation, while each Window, Surface,
/// Device, Queue, and callback session is destroyed before the next on-demand
/// event-loop run. The App is consumed by a bounded endurance shutdown before
/// this function returns.
pub fn run_app_ui_surface_device_reopen_validation_batch(
    initial_state: AppState,
    requests: Vec<AppUiSurfaceDeviceReopenValidationRequest>,
) -> Result<AppUiSurfaceDeviceReopenValidationBatch, AppUiSurfaceDeviceReopenValidationError> {
    run_app_ui_surface_device_reopen_validation_batch_with_factory(
        initial_state,
        requests,
        AppUiReusableEventLoop::new,
    )
}

pub(super) fn run_app_ui_surface_device_reopen_validation_batch_with_factory(
    initial_state: AppState,
    requests: Vec<AppUiSurfaceDeviceReopenValidationRequest>,
    event_loop_factory: impl FnOnce()
        -> Result<AppUiReusableEventLoop, AppUiEventLoopConstructionFailure>,
) -> Result<AppUiSurfaceDeviceReopenValidationBatch, AppUiSurfaceDeviceReopenValidationError> {
    let mut state = initial_state;
    let submitted_request_count = requests.len();
    if requests.is_empty() {
        return finish_surface_device_validation(
            state,
            Vec::new(),
            submitted_request_count,
            Err(AppUiSurfaceDeviceReopenPrimaryFailure::request(
                AppUiSurfaceDeviceReopenRequestFailureKind::EmptyBatch,
                "Surface/device validation batch must not be empty",
            )),
        );
    }
    if requests.len() > MAXIMUM_SURFACE_REOPEN_VALIDATION_BATCH_CYCLES {
        return finish_surface_device_validation(
            state,
            Vec::new(),
            submitted_request_count,
            Err(AppUiSurfaceDeviceReopenPrimaryFailure::request(
                AppUiSurfaceDeviceReopenRequestFailureKind::TooManyOperations,
                format!(
                    "Surface/device validation batch exceeds {} operations",
                    MAXIMUM_SURFACE_REOPEN_VALIDATION_BATCH_CYCLES
                ),
            )),
        );
    }
    let unique_cycles = requests
        .iter()
        .map(|request| request.cycle_index)
        .collect::<std::collections::BTreeSet<_>>();
    let unique_operations = requests
        .iter()
        .map(|request| request.operation_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    if unique_cycles.len() != requests.len()
        || unique_operations.len() != requests.len()
        || requests
            .iter()
            .any(|request| !valid_surface_validation_operation_id(&request.operation_id))
    {
        return finish_surface_device_validation(
            state,
            Vec::new(),
            submitted_request_count,
            Err(AppUiSurfaceDeviceReopenPrimaryFailure::request(
                AppUiSurfaceDeviceReopenRequestFailureKind::InvalidOrReplayedIdentity,
                "Surface/device validation batch identities are invalid or replayed",
            )),
        );
    }
    if requests.iter().any(|request| request.timeout.is_zero()) {
        return finish_surface_device_validation(
            state,
            Vec::new(),
            submitted_request_count,
            Err(AppUiSurfaceDeviceReopenPrimaryFailure::request(
                AppUiSurfaceDeviceReopenRequestFailureKind::ZeroTimeout,
                "Surface/device reopen validation timeout must be nonzero",
            )),
        );
    }
    let deadline_probe = Instant::now();
    if requests
        .iter()
        .any(|request| deadline_probe.checked_add(request.timeout).is_none())
    {
        return finish_surface_device_validation(
            state,
            Vec::new(),
            submitted_request_count,
            Err(AppUiSurfaceDeviceReopenPrimaryFailure::request(
                AppUiSurfaceDeviceReopenRequestFailureKind::DeadlineOverflow,
                "Surface/device reopen validation deadline overflow",
            )),
        );
    }
    let mut prepared_requests = Vec::with_capacity(requests.len());
    for request in requests {
        prepared_requests.push(AppUiPreparedSurfaceDeviceReopenValidationRequest {
            cycle_index: request.cycle_index,
            operation_id: request.operation_id,
            timeout: request.timeout,
        });
    }
    let mut event_loop = match event_loop_factory() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            return finish_surface_device_validation(
                state,
                Vec::new(),
                submitted_request_count,
                Err(
                    AppUiSurfaceDeviceReopenPrimaryFailure::EventLoopConstruction {
                        failure: error,
                    },
                ),
            );
        }
    };
    let mut receipts = Vec::with_capacity(prepared_requests.len());
    for request in prepared_requests {
        let failed_cycle_index = request.cycle_index;
        let failed_operation_id = request.operation_id.clone();
        let Some(deadline) = Instant::now().checked_add(request.timeout) else {
            let event_loop_shutdown = event_loop.shutdown();
            return finish_surface_device_validation(
                state,
                receipts,
                submitted_request_count,
                Err(AppUiSurfaceDeviceReopenPrimaryFailure::OperationAdmission {
                    cycle_index: failed_cycle_index,
                    operation_id: failed_operation_id,
                    diagnostic: "Surface/device reopen operation deadline overflow".to_owned(),
                    event_loop_shutdown,
                }),
            );
        };
        let run = run_app_ui_surface_device_reopen_validation_returning_state_with_deadline(
            event_loop.event_loop_mut(),
            state,
            None,
            request.cycle_index,
            request.operation_id,
            deadline,
        );
        state = run.app_state;
        match run.result {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => {
                let event_loop_shutdown = event_loop.shutdown();
                return finish_surface_device_validation(
                    state,
                    receipts,
                    submitted_request_count,
                    Err(AppUiSurfaceDeviceReopenPrimaryFailure::WindowOperation {
                        cycle_index: failed_cycle_index,
                        operation_id: failed_operation_id,
                        diagnostic: error,
                        window_shutdown: run.shutdown.map(Box::new),
                        event_loop_shutdown,
                    }),
                );
            }
        }
    }
    let event_loop_shutdown = event_loop.shutdown();
    finish_surface_device_validation(
        state,
        receipts,
        submitted_request_count,
        Ok(event_loop_shutdown),
    )
}

fn valid_surface_validation_operation_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn finish_surface_device_validation(
    app_state: AppState,
    completed_receipts: Vec<AppUiWindowRunReceipt>,
    submitted_request_count: usize,
    result: Result<AppUiEventLoopShutdownEvidence, AppUiSurfaceDeviceReopenPrimaryFailure>,
) -> Result<AppUiSurfaceDeviceReopenValidationBatch, AppUiSurfaceDeviceReopenValidationError> {
    let (shutdown_deadline, deadline_failure) =
        match Instant::now().checked_add(Duration::from_secs(30)) {
            Some(deadline) => (deadline, None),
            None => (
                Instant::now(),
                Some("Surface/device validation App shutdown deadline overflow".to_owned()),
            ),
        };
    let shutdown = app_state.shutdown_for_endurance(shutdown_deadline);
    let cleanup_failure = deadline_failure.or_else(|| {
        (!shutdown.all_resources_released())
            .then(|| format!("Surface/device validation App shutdown was incomplete: {shutdown:?}"))
    });
    match result {
        Ok(event_loop_shutdown) if cleanup_failure.is_none() => {
            Ok(AppUiSurfaceDeviceReopenValidationBatch {
                submitted_request_count,
                receipts: completed_receipts,
                event_loop_shutdown,
                app_shutdown: shutdown,
            })
        }
        Ok(event_loop_shutdown) => Err(AppUiSurfaceDeviceReopenValidationError {
            primary: Box::new(
                AppUiSurfaceDeviceReopenPrimaryFailure::AppShutdownIncomplete {
                    diagnostic: cleanup_failure
                        .clone()
                        .expect("incomplete App shutdown has a diagnostic"),
                    event_loop_shutdown,
                },
            ),
            submitted_request_count,
            completed_receipts,
            app_shutdown: Box::new(shutdown),
            cleanup_diagnostic: None,
        }),
        Err(primary) => Err(AppUiSurfaceDeviceReopenValidationError {
            primary: Box::new(primary),
            submitted_request_count,
            completed_receipts,
            app_shutdown: Box::new(shutdown),
            cleanup_diagnostic: cleanup_failure,
        }),
    }
}

pub(crate) struct AppUiSurfaceDeviceReopenRun {
    pub(crate) app_state: AppState,
    pub(crate) result: Result<AppUiWindowRunReceipt, String>,
    pub(crate) shutdown: Option<AppUiWindowClosedEvidence>,
    pub(crate) recovery_pump:
        Option<crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump>,
}

#[cfg(test)]
pub(crate) fn run_app_ui_surface_device_reopen_validation_returning_state(
    initial_state: AppState,
    cycle_index: u32,
    operation_id: String,
    timeout: Duration,
) -> AppUiSurfaceDeviceReopenRun {
    if timeout.is_zero() {
        return AppUiSurfaceDeviceReopenRun {
            app_state: initial_state,
            result: Err("Surface/device reopen validation timeout must be nonzero".to_owned()),
            shutdown: None,
            recovery_pump: None,
        };
    }
    if Instant::now().checked_add(timeout).is_none() {
        return AppUiSurfaceDeviceReopenRun {
            app_state: initial_state,
            result: Err("Surface/device reopen validation deadline overflow".to_owned()),
            shutdown: None,
            recovery_pump: None,
        };
    }
    let mut event_loop = match AppUiReusableEventLoop::new() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            return AppUiSurfaceDeviceReopenRun {
                app_state: initial_state,
                result: Err(format!(
                    "could not create the Surface validation event loop: {error}"
                )),
                shutdown: None,
                recovery_pump: None,
            };
        }
    };
    run_app_ui_surface_device_reopen_validation_returning_state_inner(
        event_loop.event_loop_mut(),
        initial_state,
        None,
        cycle_index,
        operation_id,
        timeout,
    )
}

pub(super) fn run_app_ui_surface_device_reopen_validation_returning_state_inner(
    event_loop: &mut winit::event_loop::EventLoop<AppUiUserEvent>,
    initial_state: AppState,
    recovery_pump: Option<crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump>,
    cycle_index: u32,
    operation_id: String,
    timeout: Duration,
) -> AppUiSurfaceDeviceReopenRun {
    if timeout.is_zero() {
        return AppUiSurfaceDeviceReopenRun {
            app_state: initial_state,
            result: Err("Surface/device reopen validation timeout must be nonzero".to_owned()),
            shutdown: None,
            recovery_pump,
        };
    }
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return AppUiSurfaceDeviceReopenRun {
            app_state: initial_state,
            result: Err("Surface/device reopen validation deadline overflow".to_owned()),
            shutdown: None,
            recovery_pump,
        };
    };
    run_app_ui_surface_device_reopen_validation_returning_state_with_deadline(
        event_loop,
        initial_state,
        recovery_pump,
        cycle_index,
        operation_id,
        deadline,
    )
}

fn run_app_ui_surface_device_reopen_validation_returning_state_with_deadline(
    event_loop: &mut winit::event_loop::EventLoop<AppUiUserEvent>,
    initial_state: AppState,
    recovery_pump: Option<crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump>,
    cycle_index: u32,
    operation_id: String,
    deadline: Instant,
) -> AppUiSurfaceDeviceReopenRun {
    let result = Arc::new(Mutex::new(None));
    let returned_state: AppUiValidationReturnSlot = Rc::new(RefCell::new(None));
    let recovery_pump_return = Rc::new(RefCell::new(None));
    let generation_history = Rc::new(RefCell::new(
        super::super::window_generation_history::WindowGenerationHistory::default(),
    ));
    let validation = AppUiSurfaceDeviceReopenValidation {
        generation_history: Rc::clone(&generation_history),
        state: AppUiSurfaceDeviceReopenValidationState::AwaitingOriginalPicture(
            AppUiSurfaceDeviceReopenRequest { cycle_index, operation_id },
        ),
        result: Arc::clone(&result),
        deadline,
        recovery_pump,
        recovery_pump_return: Rc::clone(&recovery_pump_return),
    };
    let ui_result = run_app_ui_with_initial_state_on_event_loop(
        event_loop,
        initial_state,
        None,
        Some(validation),
        None,
        Some(Rc::clone(&returned_state)),
    );
    let returned = returned_state.borrow_mut().take();
    let recovery_pump = recovery_pump_return.borrow_mut().take();
    let AppUiValidationReturnedState { app_state, shutdown, .. } = returned
        .unwrap_or_else(|| panic!("validation Window exited without returning its AppState owner"));
    let native = AppUiWindowNativeReturnEvidence::after_window_function_return();
    let (shutdown, outer_failure) = match shutdown {
        AppUiValidationWindowShutdown::PendingActive { runtime, host, gpu } => (
            Some(AppUiWindowOuterShutdownEvidence::active_exited(
                runtime, host, gpu, native,
            )),
            None,
        ),
        AppUiValidationWindowShutdown::PendingActivePublicationFailure { runtime, host, gpu } => (
            Some(AppUiWindowOuterShutdownEvidence::active_publication_failed(
                runtime, host, gpu, native,
            )),
            None,
        ),
        AppUiValidationWindowShutdown::Complete(evidence) => (Some(evidence), None),
        AppUiValidationWindowShutdown::PendingHostActive { .. } => (
            None,
            Some("Window validation returned before Runtime shutdown evidence".to_owned()),
        ),
        AppUiValidationWindowShutdown::IncompleteHostFallback { host } => (
            None,
            Some(format!(
                "Window validation used incomplete Host fallback shutdown: {host:?}"
            )),
        ),
    };
    if let Some(gpu) = shutdown.as_ref().and_then(AppUiWindowOuterShutdownEvidence::final_gpu) {
        generation_history.borrow_mut().push(
            super::super::window_generation_history::WindowGenerationEvent::Final {
                shutdown: gpu.clone(),
            },
        );
    }
    let generation_history = generation_history.borrow().clone();
    let outer_failure = outer_failure.or_else(|| {
        shutdown.as_ref().and_then(|evidence| {
            (!evidence.all_owned_authority_released())
                .then(|| format!("Window validation owner shutdown did not qualify: {evidence:?}"))
        })
    });
    let published = match result.lock() {
        Ok(mut receipt) => receipt.take(),
        Err(_) => Some(Err("Surface/device reopen result lock poisoned".to_owned())),
    };
    let operation_result = merge_window_operation_result(
        published,
        ui_result.map_err(|error| error.to_string()),
        outer_failure,
    );
    let operation_result = operation_result.and_then(|recovery| {
        let evidence = shutdown
            .clone()
            .ok_or_else(|| "Window validation returned no complete outer evidence".to_owned())?;
        AppUiWindowRunReceipt::seal_active(recovery, evidence, generation_history.clone())
            .map_err(|error| format!("could not seal Window run receipt: {error}"))
    });
    AppUiSurfaceDeviceReopenRun {
        app_state,
        result: operation_result,
        shutdown: shutdown
            .map(|evidence| AppUiWindowClosedEvidence::new(evidence, generation_history)),
        recovery_pump,
    }
}
