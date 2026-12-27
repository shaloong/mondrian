//! Real CLAP GUIs and PCM through the public Runtime/Graph and normal Product.

#[path = "support/native_gui_runtime.rs"]
mod gui;
#[path = "support/portable_native_runtime.rs"]
mod support;

use mondrian_audio::{
    probe_clap_plugin_registration, AudioProcessingMode, AudioRenderContract,
    DiscoveredClapAudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
};
use mondrian_core::AudioChannelLayout;
use std::{path::PathBuf, sync::Arc};

#[test]
#[ignore = "requires matching normal Product, official Ring Out CLAP and actual -6dB state; Linux requires authenticated X11/GLX"]
fn ring_out_gui_retains_installed_object_state_and_pcm_through_resize_and_close() {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("normal Product"));
    let plugin =
        PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_PLUGIN").expect("official Ring Out"));
    let state =
        std::fs::read(std::env::var_os("MONDRIAN_CLAP_TEST_STATE").expect("actual -6dB state"))
            .unwrap();
    assert!(!state.is_empty());
    const ID: &str = "com.duskaudio.ring-out";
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
        probe_clap_plugin_registration(&helper, &plugin, ID, render, Some(&state)).unwrap();
    assert!(registration.auxiliary_inputs.buses.is_empty());
    assert!(registration.auxiliary_outputs.buses.is_empty());
    // Actual state getters, not parameter defaults. Empty filters and bypass off
    // make the saved output gain an independent full-signal PCM oracle.
    for (id, value) in [(7, -6.0), (8, 0.0)] {
        assert_eq!(
            registration.parameters.iter().find(|p| p.id == id).unwrap().current_value,
            value
        );
    }
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin]).unwrap());
    let author = catalog.create_instance(ID, render, Some(state.clone())).unwrap();
    assert_eq!(
        author.opaque_state.as_deref().map(Vec::as_slice),
        Some(state.as_slice())
    );
    assert!(author.parameters.values().all(|parameter| parameter.automation.is_none()));
    let (sequence, asset, locator) = gui::effect_sequence(author, render);
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    // Ring Out declares a resizable editor; verify the negotiated native size.
    gui::exercise_gui_runtime(
        &sequence,
        asset,
        &resolver,
        render,
        locator,
        gui::GuiExpectations {
            gain: 10_f32.powf(-6.0 / 20.0),
            settling_frames: 0,
            resizable: true,
            accept_value_rescans: false,
        },
    );
}

#[test]
#[ignore = "requires matching normal Product and unmodified free-audio GainPlugin; Linux requires authenticated X11/GLX"]
fn gain_plugin_gui_paints_with_nonidentity_pcm_and_repeated_native_lifecycle() {
    exercise_gain_plugin_editor(false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires matching normal Product, unmodified official GainPlugin and private authenticated X11/GLX/XTEST with a real WM"]
fn gain_plugin_keyboard_edit_updates_canonical_author_and_pcm_in_the_same_native_owner() {
    exercise_gain_plugin_editor(true);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires explicitly recorded GainPlugin global-address control build, matching normal Product and private X11/GLX/XTEST; not unmodified plugin compatibility"]
fn gain_plugin_global_address_control_keyboard_edit_preserves_author_and_pcm_owner() {
    exercise_gain_plugin_editor(true);
}

fn exercise_gain_plugin_editor(edit: bool) {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("normal Product"));
    let plugin = PathBuf::from(
        std::env::var_os("MONDRIAN_CLAP_GAIN_TEST_PLUGIN").expect("official GainPlugin"),
    );
    const ID: &str = "org.free-audio.GainPlugin";
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 64,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    };
    let registration = probe_clap_plugin_registration(&helper, &plugin, ID, render, None).unwrap();
    assert!(registration.auxiliary_inputs.buses.is_empty());
    assert!(registration.auxiliary_outputs.buses.is_empty());
    let parameter = registration.parameters.iter().find(|p| p.name == "Gain").unwrap();
    assert!(parameter.automatable && !parameter.read_only);
    // Upstream's ordinary wrapper configuration exposes normalized CLAP units;
    // the Gain example maps them linearly to its explicit [-30, 30] dB range.
    assert_eq!((parameter.min_value, parameter.max_value), (0.0, 1.0));
    let gain_db = -6.0_f32;
    let normalized = (f64::from(gain_db) - (-30.0)) / (30.0 - (-30.0));
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin]).unwrap());
    let mut author = catalog.create_instance(ID, render, None).unwrap();
    author
        .set_parameter_automation(
            mondrian_core::ExactAutomationCurve::new(parameter.parameter_id().unwrap(), normalized)
                .unwrap(),
        )
        .unwrap();
    let (sequence, asset, locator) = gui::effect_sequence(author, render);
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let expected = gui::GuiExpectations {
        gain: 10_f32.powf(gain_db / 20.0),
        // The unmodified example deliberately ramps gain for 50 ms. This
        // case qualifies bounded startup and exact steady PCM, not the
        // plugin's sample-by-sample smoothing implementation.
        settling_frames: (f64::from(render.sample_rate) * 0.05) as usize,
        resizable: true,
        accept_value_rescans: false,
    };
    #[cfg(target_os = "linux")]
    if edit {
        let edited_db = -12.0_f32;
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
                native_value: (f64::from(edited_db) - (-30.0)) / (30.0 - (-30.0)),
                gain: 10_f32.powf(edited_db / 20.0),
                settling_frames: (f64::from(render.sample_rate) * 0.05) as usize,
                selection: gui::GuiTextSelection::ControlA,
                // Upstream centres a 200px slider with a 20px bottom text box.
                // Locate its field from actual opened bounds, not host defaults.
                field_point: |width, height| {
                    (
                        (width / 2).try_into().unwrap(),
                        (height / 2 + (200 - 20) / 2).try_into().unwrap(),
                    )
                },
            }),
        );
        return;
    }
    assert!(!edit, "X11 input gate requires its Linux native server");
    gui::exercise_gui_runtime(&sequence, asset, &resolver, render, locator, expected);
}

#[test]
#[ignore = "requires matching normal Product and unmodified CLAP Saw Demo with GUI; Linux requires authenticated X11/GLX"]
fn saw_demo_fd_gui_paints_and_resizes_in_the_installed_zero_input_owner() {
    exercise_silent_instrument_editor(
        "MONDRIAN_CLAP_SAW_TEST_PLUGIN",
        "org.surge-synth-team.clap-saw-demo",
        true,
        (0, 0),
        false,
    );
}

#[test]
#[ignore = "requires matching normal Product and privately built unmodified nakst CLAP tutorial part4; Linux requires authenticated X11"]
fn tutorial_fd_gui_paints_and_keeps_fixed_bounds_in_the_installed_zero_input_owner() {
    exercise_silent_instrument_editor(
        "MONDRIAN_CLAP_TUTORIAL_TEST_PLUGIN",
        "nakst.HelloCLAP",
        false,
        (0, 0),
        false,
    );
}

#[test]
#[ignore = "requires matching normal Product and official Surge XT1.3.4 CLAP; Linux requires authenticated X11/GLX"]
fn surge_xt_gui_retains_installed_owner_and_silent_main_with_unrouted_auxiliary_ports() {
    exercise_silent_instrument_editor(
        "MONDRIAN_CLAP_SURGE_TEST_PLUGIN",
        "org.surge-synth-team.surge-xt",
        true,
        (1, 2),
        true,
    );
}

fn exercise_silent_instrument_editor(
    plugin_variable: &str,
    id: &str,
    resizable: bool,
    auxiliary_ports: (usize, usize),
    accept_value_rescans: bool,
) {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("normal Product"));
    let plugin = PathBuf::from(
        std::env::var_os(plugin_variable).expect("actual unmodified reference instrument"),
    );
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 64,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    };
    let registration = probe_clap_plugin_registration(&helper, &plugin, id, render, None).unwrap();
    assert_eq!(
        registration.main_audio_input,
        mondrian_audio::ClapMainAudioInput::Absent
    );
    assert_eq!(registration.auxiliary_inputs.buses.len(), auxiliary_ports.0);
    assert_eq!(
        registration.auxiliary_outputs.buses.len(),
        auxiliary_ports.1
    );
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin]).unwrap());
    let author = catalog.create_instance(id, render, None).unwrap();
    let (sequence, asset, locator) = gui::effect_sequence(author, render);
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    // These instruments have no main input. Unrouted auxiliary inputs use the
    // existing silence contract. With no authored notes,
    // full output silence is the oracle against the nonzero graph media input.
    // This case tests GUI and silent Main, not note synthesis or UI edits.
    gui::exercise_gui_runtime(
        &sequence,
        asset,
        &resolver,
        render,
        locator,
        gui::GuiExpectations {
            gain: 0.0,
            settling_frames: 0,
            resizable,
            accept_value_rescans,
        },
    );
}
