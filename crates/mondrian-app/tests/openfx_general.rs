//! Focused actual General/Core-bank qualification through the normal public library.
//! The full libtest wrappers additionally inject a private parent allocation fault;
//! this target keeps their real processing/source-failure/cancel assertions.
use mondrian_app as app_host;

#[path = "openfx_host/general_fixture.rs"]
mod fixture;

#[path = "openfx_host/general_source_free.rs"]
mod source_free;

#[path = "openfx_host/output_domain.rs"]
mod output_domain;

#[path = "openfx_host/output_image.rs"]
mod output_image;

#[path = "openfx_host/processor_layout.rs"]
mod processor_layout;

#[path = "openfx_host/producer_source.rs"]
mod producer_source;

#[path = "openfx_host/producer_shared.rs"]
mod producer_shared;

#[path = "openfx_host/current_source.rs"]
mod current_source;

#[path = "openfx_host/prefix_layout.rs"]
mod prefix_layout;

#[path = "openfx_host/image_publication.rs"]
mod image_publication;

#[test]
#[ignore = "requires GeneralProbe domain-query and same-source normal Product"]
fn complete_native_clip_image_survives_original_renderer_publication() {
    enter(
        "complete_native_clip_image_survives_original_renderer_publication",
        "domain-query",
    );
    image_publication::run();
}

#[test]
#[ignore = "requires GeneralProbe, SessionProbe normal and same-source normal Product"]
fn whole_prefix_layout_restores_source_loan_before_upstream_processing() {
    enter(
        "whole_prefix_layout_restores_source_loan_before_upstream_processing",
        "domain-query",
    );
    prefix_layout::run();
}

#[test]
#[ignore = "requires SessionProbe normal and same-source normal Product under supervision"]
fn metadata_current_source_allows_legal_user_edited_image_callbacks() {
    enter(
        "metadata_current_source_allows_legal_user_edited_image_callbacks",
        "domain-query",
    );
    current_source::callback_queries();
}

#[test]
#[ignore = "requires official Basic, GeneralProbe and same-source normal Product under supervision"]
fn complete_current_source_uses_original_bank_and_filter_owner() {
    enter(
        "complete_current_source_uses_original_bank_and_filter_owner",
        "domain-query",
    );
    current_source::run();
}

#[test]
#[ignore = "requires GeneralProbe/SharedSourceProbe and same-source normal Product; real producer shared by cold named inputs"]
fn complete_producer_is_shared_by_cold_regional_native_inputs() {
    enter(
        "complete_producer_is_shared_by_cold_regional_native_inputs",
        "domain-query",
    );
    producer_shared::run();
}

#[test]
#[ignore = "requires GeneralProbe/SourceDeliveryProbe and same-source normal Product; actual original-bank producer to deferred Source"]
fn complete_producer_image_enters_original_deferred_source_and_native_consumer() {
    enter(
        "complete_producer_image_enters_original_deferred_source_and_native_consumer",
        "domain-query",
    );
    producer_source::run();
}

#[test]
#[ignore = "requires owned GeneralProbe and same-source normal Product under supervision"]
fn core_bank_layout_queries_preserve_owner_and_variable_allocation() {
    enter(
        "core_bank_layout_queries_preserve_owner_and_variable_allocation",
        "domain-query",
    );
    processor_layout::repeated();
}

#[test]
#[ignore = "requires owned GeneralProbe and same-source normal Product under supervision"]
fn core_bank_layout_cancellation_retires_the_original_owner() {
    enter(
        "core_bank_layout_cancellation_retires_the_original_owner",
        "domain-query",
    );
    processor_layout::cancel(false);
}

#[test]
#[ignore = "requires owned GeneralProbe and same-source normal Product under supervision"]
fn core_bank_complete_image_cancellation_retires_original_owner() {
    enter(
        "core_bank_complete_image_cancellation_retires_original_owner",
        "domain-query",
    );
    processor_layout::cancel(true);
}

#[test]
#[ignore = "requires owned GeneralProbe and matching normal Product under supervision"]
fn full_output_layout_cancellation_uses_original_owner() {
    enter(
        "full_output_layout_cancellation_uses_original_owner",
        "domain-query",
    );
    output_image::cancel_layout();
}

#[test]
#[ignore = "requires owned GeneralProbe and matching normal Product under supervision"]
fn full_output_images_retain_support_pixels_and_original_instance() {
    enter(
        "full_output_images_retain_support_pixels_and_original_instance",
        "domain-query",
    );
    output_image::repeated();
}

#[test]
#[ignore = "requires owned GeneralProbe and matching normal Product under supervision"]
fn full_output_image_cancellation_preserves_original_owner_stop() {
    enter(
        "full_output_image_cancellation_preserves_original_owner_stop",
        "domain-query",
    );
    output_image::cancel();
}

#[test]
#[ignore = "requires owned domain-query GeneralProbe and same-source normal Product under supervision"]
fn output_domain_queries_preserve_actual_metadata_and_do_not_render() {
    enter(
        "output_domain_queries_preserve_actual_metadata_and_do_not_render",
        "domain-query",
    );
    output_domain::repeated();
}

#[test]
#[ignore = "requires owned domain-query GeneralProbe and same-source normal Product under supervision"]
fn output_domain_invalid_region_is_a_failure_and_new_owner_recovers() {
    enter(
        "output_domain_invalid_region_is_a_failure_and_new_owner_recovers",
        "domain-query",
    );
    output_domain::invalid_region();
}

#[test]
#[ignore = "requires owned domain-query GeneralProbe and same-source normal Product under supervision"]
fn output_domain_cancellation_uses_actual_plugin_entry_and_original_owner() {
    enter(
        "output_domain_cancellation_uses_actual_plugin_entry_and_original_owner",
        "domain-query",
    );
    output_domain::cancel();
}

fn enter(case: &str, mode: &str) {
    assert_eq!(std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap(), mode);
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_QUALIFICATION_CHILD").unwrap(),
        case
    );
    let entry = std::env::var_os("MONDRIAN_OPENFX_QUALIFICATION_ENTRY")
        .expect("bounded native lab entry receipt");
    std::fs::write(entry, case).expect("actual qualification body entry");
}

#[test]
#[ignore = "requires owned GeneralProbe, same-source normal Product and bounded native lab"]
fn general_three_inputs_use_normal_product_and_original_core_bank() {
    enter(
        "general_three_inputs_use_normal_product_and_original_core_bank",
        "normal",
    );
    fixture::run_three_inputs(None, describe_public);
}

#[test]
#[ignore = "requires owned GeneralProbe, same-source normal Product and bounded native lab"]
fn general_named_inputs_execute_through_compiled_graph() {
    enter(
        "general_named_inputs_execute_through_compiled_graph",
        "normal",
    );
    fixture::run_three_inputs_graph(None, describe_public);
}

#[test]
#[ignore = "requires Alpha-mode GeneralProbe, same-source normal Product and bounded native lab"]
fn general_alpha_mask_reads_current_and_regional_history() {
    enter(
        "general_alpha_mask_reads_current_and_regional_history",
        "alpha-mask",
    );
    fixture::run_alpha_mask(describe_public, false);
}

#[test]
#[ignore = "requires Alpha-mode GeneralProbe, same-source normal Product and bounded native lab"]
fn general_required_alpha_mask_reads_current_and_regional_history() {
    enter(
        "general_required_alpha_mask_reads_current_and_regional_history",
        "required-alpha-mask",
    );
    fixture::run_alpha_mask(describe_public, true);
}

#[test]
#[ignore = "requires RGB-mode GeneralProbe, same-source normal Product and bounded native lab"]
fn general_rgb_reads_current_and_regional_history() {
    enter(
        "general_rgb_reads_current_and_regional_history",
        "rgb-input",
    );
    fixture::run_rgb_input(describe_public);
}

#[test]
#[ignore = "requires GeneralProbe and normal Product under native supervision"]
fn general_remaps_the_same_input_between_user_edits_and_render() {
    enter(
        "general_remaps_the_same_input_between_user_edits_and_render",
        "switch-input-components",
    );
    fixture::run_rgb_input(describe_public);
}

#[test]
#[ignore = "requires GeneralProbe and same-source normal Product under native supervision"]
fn general_short_input_preserves_temporal_tile_and_full_views() {
    enter(
        "general_short_input_preserves_temporal_tile_and_full_views",
        "short-input",
    );
    fixture::run_rgb_input(describe_public);
}

#[test]
#[ignore = "requires GeneralProbe and same-source normal Product under native supervision"]
fn general_half_input_output_preserves_temporal_tiles_and_hdr() {
    enter(
        "general_half_input_output_preserves_temporal_tiles_and_hdr",
        "half-input-output",
    );
    fixture::run_rgb_input(describe_public);
}

#[test]
#[ignore = "requires official OpenFX Basic, same-source normal Product and bounded native lab"]
fn official_basic_general_applies_connected_alpha_mask() {
    enter(
        "official_basic_general_applies_connected_alpha_mask",
        "basic-mask",
    );
    fixture::run_official_basic_mask(describe_public);
}

#[test]
#[ignore = "requires published Natron Misc bundle and same-source Product under native supervision"]
fn published_shuffle_switches_output_components_in_one_graph_owner() {
    enter(
        "published_shuffle_switches_output_components_in_one_graph_owner",
        "shuffle",
    );
    fixture::run_published_shuffle(describe_public, 2, false);
}

#[test]
#[ignore = "requires published Natron Misc bundle and same-source Product under native supervision"]
fn published_shuffle_switches_output_depth_in_one_graph_owner() {
    enter(
        "published_shuffle_switches_output_depth_in_one_graph_owner",
        "shuffle",
    );
    fixture::run_published_shuffle(describe_public, 2, true);
}

#[test]
#[ignore = "requires published Natron Misc with Shuffle 3.0 and same-source Product"]
fn published_shuffle_v3_preserves_its_native_two_input_channel_mapping() {
    enter(
        "published_shuffle_v3_preserves_its_native_two_input_channel_mapping",
        "shuffle",
    );
    fixture::run_published_shuffle(describe_public, 3, false);
    fixture::run_published_shuffle(describe_public, 3, true);
}

#[test]
#[ignore = "requires owned GeneralProbe, same-source Product and bounded native lab"]
fn general_nominal_input_ranges_update_without_recreating_owner() {
    enter(
        "general_nominal_input_ranges_update_without_recreating_owner",
        "normal",
    );
    fixture::run_nominal_range_updates(describe_public);
}

#[test]
#[ignore = "requires owned Output-only GeneralProbe, same-source Product and bounded native lab"]
fn prepared_empty_layout_keeps_parameter_edits_and_native_owner() {
    enter(
        "prepared_empty_layout_keeps_parameter_edits_and_native_owner",
        "source-free",
    );
    fixture::run_prepared_zero_inputs(describe_public);
}

#[test]
#[ignore = "requires owned zero-input GeneralProbe, same-source normal Product and bounded native lab"]
fn general_zero_input_uses_existing_noimage_graph() {
    enter("general_zero_input_uses_existing_noimage_graph", "zero");
    fixture::run_zero_inputs(describe_public);
}

#[test]
#[ignore = "requires owned Output-only GeneralProbe and same-source normal Product under native supervision"]
fn source_free_general_uses_authored_timeline_history_and_export() {
    enter(
        "source_free_general_uses_authored_timeline_history_and_export",
        "source-free",
    );
    source_free::run();
}

#[test]
#[ignore = "requires owned optional-input GeneralProbe and same-source normal Product under native supervision"]
fn disconnected_general_uses_authored_connections_history_and_export() {
    enter(
        "disconnected_general_uses_authored_connections_history_and_export",
        "disconnected",
    );
    source_free::run_disconnected();
}

#[test]
#[ignore = "requires owned connected GeneralProbe and same-source normal Product under native supervision"]
fn upstream_general_uses_authored_connections_history_and_export() {
    enter(
        "upstream_general_uses_authored_connections_history_and_export",
        "upstream",
    );
    source_free::run_upstream();
}

fn describe_public(
    helper: &std::path::Path,
    inspection: &app_host::openfx_adapter::OpenFxBinaryInspection,
    plugin: &app_host::openfx_adapter::OpenFxPluginDescriptor,
    context: app_host::openfx_host::OpenFxContext,
) -> app_host::openfx_host::OpenFxFilterDescription {
    app_host::openfx_host::describe_openfx_selected(helper, inspection, plugin, context).unwrap()
}
