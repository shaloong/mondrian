use clack_extensions::state::{PluginState, StateError};
use clack_extensions::state_context::{PluginStateContext, StateContextType};
use clack_host::prelude::PluginMainThreadHandle;
use std::io::{Read, Write};

/// CLAP state for a project occurrence, including a replacement of its native instance.
/// Select the extension before passing the stream to the plugin. A failed native
/// call may have partially consumed the stream or altered the instance.
pub(super) enum ClapProjectState {
    Basic(PluginState),
    Contextual(PluginStateContext),
}

impl ClapProjectState {
    pub(super) fn query(plugin: &PluginMainThreadHandle) -> Option<Self> {
        // CLAP requires the base extension alongside the contextual extension.
        let base = plugin.get_extension::<PluginState>()?;
        Some(match plugin.get_extension::<PluginStateContext>() {
            Some(contextual) => Self::Contextual(contextual),
            None => Self::Basic(base),
        })
    }

    pub(super) fn load(
        &self,
        plugin: &PluginMainThreadHandle,
        reader: &mut impl Read,
    ) -> Result<(), StateError> {
        match self {
            Self::Basic(state) => state.load(plugin, reader),
            Self::Contextual(state) => state.load(plugin, reader, StateContextType::ForProject),
        }
    }

    pub(super) fn save(
        &self,
        plugin: &PluginMainThreadHandle,
        writer: &mut impl Write,
    ) -> Result<(), StateError> {
        match self {
            Self::Basic(state) => state.save(plugin, writer),
            Self::Contextual(state) => state.save(plugin, writer, StateContextType::ForProject),
        }
    }
}
