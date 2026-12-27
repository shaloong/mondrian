//! Native editor control data for the same installed processor object.
//! Requests and child acknowledgements are not author or installation grants.

use crate::NativeAudioObjectBindRequest;

/// An owned request to attach the same bound native object's editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAudioEditorOpenRequest {
    binding: NativeAudioObjectBindRequest,
    title: mondrian_core::NativeAudioEditorTitle,
    static_parameter_values: Vec<(u32, u64)>,
}

impl NativeAudioEditorOpenRequest {
    /// Carry a title already admitted by the sole Core control-data boundary.
    /// The Runtime separately validates the actual installed owner lease.
    pub fn new(
        binding: NativeAudioObjectBindRequest,
        title: mondrian_core::NativeAudioEditorTitle,
    ) -> Self {
        Self {
            binding,
            title,
            static_parameter_values: Vec::new(),
        }
    }
    /// One non-RT request owner, moved from the installed Plan's constant Some
    /// lanes, keyed by the original prepared processing lane index (not a native
    /// parameter ID). The adapter alone maps that index to its native identity.
    /// The child separately owns/charges its decoded copy while this Vec
    /// is live. This local frontier excludes Plan/native-private allocations and
    /// allocator bookkeeping; it does not alter the processor B*L budget.
    pub(crate) fn with_static_parameter_values(
        mut self,
        values: Vec<(u32, u64)>,
    ) -> Result<Self, crate::AudioProcessorHostError> {
        if values.len() > NATIVE_EDITOR_STATIC_PARAMETER_VALUES
            || values.iter().enumerate().any(|(index, (lane, bits))| {
                *lane as usize >= NATIVE_EDITOR_STATIC_PARAMETER_VALUES
                    || !f64::from_bits(*bits).is_finite()
                    || values[..index].iter().any(|(previous, _)| previous == lane)
            })
        {
            return Err(crate::AudioProcessorHostError::InvalidContract(
                "invalid native editor static parameter selection".to_owned(),
            ));
        }
        self.static_parameter_values = values;
        self.owned_layout()?;
        Ok(self)
    }
    /// Drop the projected lane storage before transport can accept another body.
    pub(crate) fn into_view_only(mut self) -> Self {
        self.static_parameter_values = Vec::new();
        self
    }

    pub(crate) fn static_parameter_values(&self) -> &[(u32, u64)] {
        &self.static_parameter_values
    }
    pub(crate) fn owned_layout(
        &self,
    ) -> Result<crate::NativeHostBufferLayout, crate::AudioProcessorHostError> {
        static_parameter_value_layout(self.title().len(), self.static_parameter_values.capacity())
    }
    /// Exact Runtime-issued binding and observed native object.
    pub const fn binding(&self) -> NativeAudioObjectBindRequest {
        self.binding
    }
    /// Product title displayed by the real parent window.
    pub fn title(&self) -> &str {
        self.title.as_str()
    }
}

/// Typed refusal keeps a valid retained processor alive without opening a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAudioEditorRefusal {
    /// This adapter has no actual native editor implementation.
    UnsupportedAdapter,
    /// No currently installed Runtime/Hosted lease authorizes this request.
    NotInstalled,
    /// Actual child object/load serial or its acknowledged binding changed.
    OwnerChanged,
    /// This actual component/controller does not supply an editor.
    NoEditor,
    /// Configuration/author state must be coherently completed first.
    ConfigurationPending,
    /// A title exceeded the exact transport extent or contains NUL.
    InvalidTitle,
}

/// Exact incomplete native detach step observed from the sole attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAudioEditorCloseStage {
    /// The still-attached native view refused removal.
    RemoveView,
    /// Removal succeeded but the view still holds its host frame.
    ClearHostFrame,
}

/// One acknowledged same-object editor control result; no author history effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAudioEditorOutcome {
    /// The actual retained controller's view is attached to its real parent.
    Opened {
        /// Exact child binding acknowledged by the request.
        binding: NativeAudioObjectBindRequest,
        /// Actual admitted native view dimensions.
        width: u32,
        /// Actual admitted native view dimensions.
        height: u32,
    },
    /// The same object's view/frame/parent are confirmed closed.
    Closed {
        /// Exact child binding acknowledged by the request.
        binding: NativeAudioObjectBindRequest,
    },
    /// Safe control refusal; the DSP object is not retired.
    Refused(NativeAudioEditorRefusal),
    /// A valid native object retains its actual unfinished attachment step.
    /// Removal failure requires isolated retirement without another removed
    /// callback; frame cleanup alone may retry. No successful close is forged.
    ClosePending {
        /// Exact child binding with the unresolved native attachment.
        binding: NativeAudioObjectBindRequest,
        /// The real failed lifecycle step.
        stage: NativeAudioEditorCloseStage,
    },
}

/// One step of an open on a retained, exact native object.
pub enum NativeAudioEditorOpenStep {
    /// Submit the original authorized request.
    Begin(NativeAudioEditorOpenRequest),
    /// Collect the outstanding reply for the same object and binding.
    Poll(NativeAudioObjectBindRequest),
}

/// Result of a single editor open exchange.
#[derive(Debug, PartialEq, Eq)]
pub enum NativeAudioEditorOpenProgress {
    /// The same child accepted the open and still owns its terminal result.
    Pending(NativeAudioObjectBindRequest),
    /// The original open returned this terminal outcome.
    Settled(NativeAudioEditorOutcome),
}

/// The worker retains one terminal editor reply until its exact owner polls.
pub(crate) type NativeEditorOpenReceipt =
    Option<(NativeAudioObjectBindRequest, NativeAudioEditorOutcome)>;

// An Open request has at most the already admitted native parameter census. This is
// unrelated to selected Fact limits and is not a second parameter directory.
pub(crate) const NATIVE_EDITOR_STATIC_PARAMETER_VALUES: usize = 4096;
pub(crate) fn static_parameter_value_layout(
    title_bytes: usize,
    capacity: usize,
) -> Result<crate::NativeHostBufferLayout, crate::AudioProcessorHostError> {
    use std::alloc::Layout;
    let invalid = || {
        crate::AudioProcessorHostError::InvalidContract(
            "native editor static-parameter request exceeds its local storage frontier".to_owned(),
        )
    };
    let values = Layout::array::<(u32, u64)>(capacity).map_err(|_| invalid())?;
    let maximum = Layout::array::<(u32, u64)>(NATIVE_EDITOR_STATIC_PARAMETER_VALUES)
        .map_err(|_| invalid())?
        .size()
        .checked_add(mondrian_core::NATIVE_AUDIO_EDITOR_TITLE_BYTES)
        .ok_or_else(invalid)?;
    let bytes = values.size().checked_add(title_bytes).ok_or_else(invalid)?;
    if title_bytes > mondrian_core::NATIVE_AUDIO_EDITOR_TITLE_BYTES
        || capacity > NATIVE_EDITOR_STATIC_PARAMETER_VALUES
        || bytes > maximum
    {
        return Err(invalid());
    }
    Ok(crate::NativeHostBufferLayout {
        bytes,
        alignment: if capacity == 0 { 1 } else { values.align() },
    })
}
