//! CPU compositor benchmarks using criterion.
//!
//! Measures typed color-frame compositor performance
//! at common resolutions with varying layer counts.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use mondrian_core::types::{BlendMode, ColorEngine, ColorSpace};
use mondrian_core::WorkingColorSpace;
use mondrian_renderer::{
    color::{ProgramOutputBoundary, ProgramOutputModule, SourceColorModule},
    composite_timeline_elements_color_frame, CpuColorFrame, CpuEncodedColorFrame,
    CpuSourceColorFrame, RenderCpuColorExecutionSession, RenderInputTransform,
    TimelineCompositeElement, TimelineCompositeOptions, TimelineCompositeScratch,
    TimelineEffectColorRuntime, TimelineMediaLayer,
};
use std::sync::Arc;

const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

fn solid_rgba(w: u32, h: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    std::iter::repeat_n([r, g, b, 255u8], w as usize * h as usize)
        .flatten()
        .collect()
}

fn identity_graph() -> Arc<mondrian_effects::CompiledEffectGraph> {
    mondrian_effects::compile_reference_render_graph(
        mondrian_effects::EffectRenderGraph::identity(),
    )
    .expect("compile identity graph")
}

fn working_frame(w: u32, h: u32, rgba: Vec<u8>) -> CpuColorFrame {
    let source = CpuEncodedColorFrame::source_rgba8(w, h, ColorSpace::Rec709, rgba);
    let mut session = RenderCpuColorExecutionSession::default();
    SourceColorModule::execute_cpu_with_intent(
        &CpuSourceColorFrame::from(source),
        &RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &mut session,
    )
    .expect("benchmark input transform")
    .into_frame()
}

fn bench_layers(c: &mut Criterion, name: &str, w: u32, h: u32, n: usize) {
    let layers: Vec<(CpuColorFrame, f32)> = (0..n)
        .map(|i| {
            let r = ((i * 67) % 256) as u8;
            let g = ((i * 133) % 256) as u8;
            let b = ((i * 197) % 256) as u8;
            (
                working_frame(w, h, solid_rgba(w, h, r, g, b)),
                0.5 + (i as f32 * 0.1).min(0.5),
            )
        })
        .collect();

    let elements: Vec<TimelineCompositeElement> = layers
        .iter()
        .map(|(frame, opacity)| {
            TimelineCompositeElement::Media(TimelineMediaLayer {
                frame,
                opacity: *opacity,
                blend_mode: BlendMode::Normal,
                transform: IDENTITY,
                effect_graph: identity_graph(),
                frame_seed: 0,

                processor_input_plan: None,
            })
        })
        .collect();

    let mut scratch = TimelineCompositeScratch::default();
    let color_engine = ColorEngine::mondrian_standard();
    c.bench_function(name, |b| {
        b.iter(|| {
            let frame = composite_timeline_elements_color_frame(
                black_box(w),
                black_box(h),
                black_box(&elements),
                TimelineCompositeOptions::default(),
                TimelineEffectColorRuntime::new(
                    &color_engine,
                    WorkingColorSpace::LinearRec709,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                ),
                &mut scratch,
                &mut mondrian_effects::EffectProcessorControl::uncancelled(),
            )
            .expect("benchmark timeline composite");
            ProgramOutputModule::execute_cpu_rgba8(
                &frame,
                &ProgramOutputBoundary::display(
                    ColorSpace::Rec709,
                    false,
                    ColorEngine::mondrian_standard(),
                ),
                scratch.color_execution_mut(),
            )
            .expect("benchmark color transform")
            .rgba
        })
    });
}

fn bench_associated_normal_over(c: &mut Criterion) {
    use mondrian_core::color::WorkingRgbaF32Frame;
    use mondrian_core::{ColorFrameAlpha, ImageSampling};

    let mut group = c.benchmark_group("associated_normal_over");
    group.sample_size(12);
    group.warm_up_time(std::time::Duration::from_secs(2));
    group.measurement_time(std::time::Duration::from_secs(7));
    let working = WorkingColorSpace::LinearRec709;
    let engine = ColorEngine::mondrian_standard();
    let pixel = [0.5, -0.25, 0.125, 0.0];
    for (width, height) in [(1280_u32, 720_u32), (1920, 1080)] {
        for factor in [1, 2] {
            let input_width = width / factor;
            let input_height = height / factor;
            let source = CpuColorFrame::working(WorkingRgbaF32Frame {
                width: input_width,
                height: input_height,
                alpha: ColorFrameAlpha::PremultipliedFloat,
                data: vec![pixel; input_width as usize * input_height as usize],
                color_space: working,
                sampling: ImageSampling::UNIT_SQUARE,
            });
            let scale = factor as f32;
            let elements = [TimelineCompositeElement::Media(TimelineMediaLayer {
                frame: &source,
                opacity: 0.75,
                blend_mode: BlendMode::Normal,
                transform: [scale, 0.0, 0.0, 0.0, scale, 0.0],
                effect_graph: identity_graph(),
                frame_seed: 0,
                processor_input_plan: None,
            })];
            let mut scratch = TimelineCompositeScratch::default();
            let mut run = || {
                composite_timeline_elements_color_frame(
                    width,
                    height,
                    &elements,
                    TimelineCompositeOptions::opaque_black(),
                    TimelineEffectColorRuntime::new(&engine, working, ImageSampling::UNIT_SQUARE),
                    &mut scratch,
                    &mut mondrian_effects::EffectProcessorControl::uncancelled(),
                )
                .expect("resident associated source renders at the selected scale")
            };
            let oracle = [pixel[0] * 0.75, pixel[1] * 0.75, pixel[2] * 0.75, 1.0];
            assert!(run().rgba_f32().data.iter().all(|sample| *sample == oracle));
            let label = format!("{width}x{height}/input_{input_width}x{input_height}");
            group.bench_function(label, |b| b.iter(|| black_box(run())));
        }
    }
    group.finish();
}

fn bench_encoded_float_input(c: &mut Criterion) {
    use mondrian_renderer::{CpuColorTransformExecutor, CpuEncodedFloatColorFrame};

    let mut group = c.benchmark_group("encoded_float_input");
    group.sample_size(12);
    let transform = RenderInputTransform::to_working(
        WorkingColorSpace::LinearRec709,
        false,
        ColorEngine::mondrian_standard(),
    );
    for (width, height) in [(160, 90), (320, 180), (640, 360), (1280, 720)] {
        let pixels = (0..width * height)
            .flat_map(|i| {
                let v = (i % 4096) as f32 / 4095.0;
                [v, 1.1 - v, v - 0.1, v]
            })
            .collect();
        let source = CpuEncodedFloatColorFrame::source_flat_rgba_f32(
            width,
            height,
            ColorSpace::Rec709,
            pixels,
        );
        let run = |session: &mut RenderCpuColorExecutionSession| {
            CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                &source,
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                session,
            )
            .expect("encoded float input")
        };
        let mut serial = RenderCpuColorExecutionSession::default();
        let mut scratch = TimelineCompositeScratch::default();
        let owner = scratch.color_execution_mut();
        let expected = run(&mut serial);
        let actual = run(owner);
        assert_eq!(expected.frame.descriptor(), actual.frame.descriptor());
        assert!(expected
            .frame
            .rgba_f32()
            .data
            .as_flattened()
            .iter()
            .map(|value| value.to_bits())
            .eq(actual.frame.rgba_f32().data.as_flattened().iter().map(|value| value.to_bits())));
        for (mode, session) in [("serial", &mut serial), ("owner", owner)] {
            group.bench_function(format!("{width}x{height}/{mode}"), |b| {
                b.iter(|| black_box(run(session)))
            });
        }
    }
    group.finish();
}

fn benchmarks(c: &mut Criterion) {
    bench_encoded_float_input(c);
    bench_associated_normal_over(c);
    bench_layers(c, "composite/1080p_1_layer", 1920, 1080, 1);
    bench_layers(c, "composite/1080p_4_layers", 1920, 1080, 4);
    bench_layers(c, "composite/1080p_8_layers", 1920, 1080, 8);
    bench_layers(c, "composite/4k_1_layer", 3840, 2160, 1);
    bench_layers(c, "composite/4k_8_layers", 3840, 2160, 8);
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
