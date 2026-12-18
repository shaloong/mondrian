//! Official AGain GUI through the public Runtime/Graph and normal Product.
#[path = "support/native_gui_runtime.rs"]
mod gui;
#[path = "support/portable_native_runtime.rs"]
mod support;
use mondrian_audio::{
    probe_vst3_plugin_registration, AudioProcessingMode, AudioRenderContract,
    DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
};
use mondrian_core::{AudioChannelLayout, ExactAutomationCurve};
use std::{path::PathBuf, sync::Arc};

#[test]
#[ignore = "requires matching normal Product and unmodified SDK3.8.0 AGain GUI; Linux requires authenticated X11 display"]
fn again_gui_retains_installed_object_pcm_and_native_parent_through_repeated_close() {
    exercise_again_gui(
        "MONDRIAN_VST3_GUI_TEST_PLUGIN",
        #[cfg(target_os = "linux")]
        None,
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires matching normal Product, recorded unmodified SDK3.8.0 AGain/VSTGUI build and private X11/GLX/XTEST with a real WM"]
fn again_control_a_edit_updates_canonical_author_and_pcm_in_the_same_native_owner() {
    exercise_again_gui(
        "MONDRIAN_VST3_GUI_TEST_PLUGIN",
        Some(gui::GuiTextSelection::ControlA),
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires matching normal Product, recorded unmodified SDK3.8.0 AGain/VSTGUI build and private X11/GLX/XTEST; navigation selection does not qualify Ctrl+A"]
fn again_navigation_edit_updates_canonical_author_and_pcm_in_the_same_native_owner() {
    exercise_again_gui(
        "MONDRIAN_VST3_GUI_TEST_PLUGIN",
        Some(gui::GuiTextSelection::HomeShiftEnd),
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires normal Product and explicitly controlled AGain with only XEMBED_MAPPED corrected; this does not qualify the unmodified GUI backend"]
fn again_xembed_mapping_control_edit_preserves_canonical_author_and_pcm_owner() {
    exercise_again_gui(
        "MONDRIAN_VST3_XEMBED_MAPPING_CONTROL_PLUGIN",
        Some(gui::GuiTextSelection::HomeShiftEnd),
    );
}

fn exercise_again_gui(
    plugin_variable: &str,
    #[cfg(target_os = "linux")] selection: Option<gui::GuiTextSelection>,
) {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("normal Product"));
    let plugin = PathBuf::from(std::env::var_os(plugin_variable).expect("explicit GUI reference"));
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    // Explicit official reference class, independently of discovery ordering or captions.
    let class = &catalog
        .descriptors()
        .iter()
        .find(|d| d.class_id.eq_ignore_ascii_case("84E8DE5F92554F5396FAE4133C935A18"))
        .expect("official non-sidechain AGain class")
        .class_id;
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 64,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    };
    let registration =
        probe_vst3_plugin_registration(&helper, &plugin, class, render, None).unwrap();
    assert!(registration.auxiliary_inputs.buses.is_empty());
    let mut author = catalog.create_instance(class, render, None).unwrap();
    assert!(author.opaque_state.as_ref().is_some_and(|state| !state.is_empty()));
    // Explicit gain and bypass stimuli, not assumptions about plugin defaults.
    let gain = 0.5_f32;
    for (id, value) in [(0, f64::from(gain)), (2, 0.0)] {
        let parameter = registration.parameters.iter().find(|p| p.id == id).unwrap();
        assert!(parameter.can_automate && !parameter.read_only);
        author
            .set_parameter_automation(
                ExactAutomationCurve::new(parameter.parameter_id().unwrap(), value).unwrap(),
            )
            .unwrap();
    }
    let (sequence, asset, locator) = gui::effect_sequence(author, render);
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let expected = gui::GuiExpectations {
        gain,
        settling_frames: 0,
        resizable: false,
        accept_value_rescans: false,
    };
    #[cfg(target_os = "linux")]
    if let Some(selection) = selection {
        let edited_db = -12.0_f32;
        let edited_gain = 10_f32.powf(edited_db / 20.0);
        let parameter = registration.parameters.iter().find(|p| p.id == 0).unwrap();
        gui::exercise_gui_runtime_with_edit(
            &sequence,
            asset,
            &resolver,
            render,
            locator,
            expected,
            Some(gui::GuiValueEdit {
                parameter: parameter.parameter_id().unwrap(),
                text: edited_db.to_string(),
                // GainParameter::fromString maps the displayed dB to linear
                // normalized gain. The independent PCM oracle uses that gain.
                native_value: f64::from(edited_gain),
                gain: edited_gain,
                settling_frames: 0,
                selection,
                // SDK3.8.0 again.uidesc: fixed350x120 view, Gain CTextEdit
                // origin230,90/size90x18. Scale its centre to actual bounds.
                field_point: |width, height| {
                    (
                        (width * (230 + 90 / 2) / 350).try_into().unwrap(),
                        (height * (90 + 18 / 2) / 120).try_into().unwrap(),
                    )
                },
            }),
        );
        return;
    }
    // The official reference declares a fixed editor viewport.
    gui::exercise_gui_runtime(&sequence, asset, &resolver, render, locator, expected);
}
