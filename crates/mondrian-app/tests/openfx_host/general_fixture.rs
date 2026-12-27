//! Actual General plugin, current normal Product worker and the original Core bank.
//! These explicit host bindings do not qualify arbitrary NLE source authoring.
use super::app_host;
use super::app_host::openfx_adapter::{OpenFxBinaryInspection, OpenFxPluginDescriptor};
use super::app_host::openfx_effect::{general_processor_factory, OpenFxGraphParameters};
use super::app_host::openfx_host::{
    OpenFxContext, OpenFxFilterDescription, OpenFxInputRange, OpenFxParameterBinding,
    OpenFxParameterValue, OpenFxRenderTiming,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTime};
use mondrian_effects::*;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Mutex,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[path = "general_preparation.rs"]
mod prepared;

const WIDTH: u32 = 4;
const HEIGHT: u32 = 3;
pub(super) const RATE: Rational = Rational::new(24, 1);
// Compiler order deliberately differs from the plugin's declaration order.
pub(super) const PORTS: [&str; 3] = ["Detail", "Backdrop", "Foreground"];

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}

fn at(frame: f64) -> TimelineTime {
    assert_eq!((frame * 4.).fract(), 0.);
    TimelineTime::new((frame * 4.) as i64 * RATE.den, 4 * RATE.num).unwrap()
}

pub(super) fn parameters(current: f64, count: usize) -> OpenFxGraphParameters {
    OpenFxGraphParameters {
        author_frame_rate: RATE,
        author_time: None,
        timing: OpenFxRenderTiming {
            frame: current,
            frame_rate: RATE.to_f64(),
            first_frame: 0.,
            last_frame: 8.,
        },
        values: BTreeMap::from([(
            "Transition".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(0.25)),
        )]),
        // Nominal metadata is deliberately outside the real requests. The
        // original source owner, rather than FrameRange, decides availability.
        binary_parameters: BTreeMap::new(),
        input_ranges: Some(vec![OpenFxInputRange { first: 0., last: 1. }; count].into()),
    }
}

pub(super) type Describe = fn(
    &Path,
    &OpenFxBinaryInspection,
    &OpenFxPluginDescriptor,
    OpenFxContext,
) -> OpenFxFilterDescription;

pub(super) fn selected(
    describe: Describe,
) -> (
    PathBuf,
    OpenFxBinaryInspection,
    OpenFxPluginDescriptor,
    OpenFxFilterDescription,
) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_BINARY").unwrap());
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = OpenFxPluginDescriptor {
        identifier: "org.mondrian.fixture.general".into(),
        api_version: 1,
        version_major: 1,
        version_minor: 0,
    };
    assert_eq!(
        inspection.plugins.iter().filter(|found| **found == plugin).count(),
        1
    );
    let description = describe(&helper, &inspection, &plugin, OpenFxContext::General);
    assert_eq!(description.identifier, plugin.identifier);
    assert_eq!(
        description.parameters.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Transition"]
    );
    (helper, inspection, plugin, description)
}

#[derive(Default)]
struct Facts {
    current: AtomicU64,
    changed: AtomicBool,
    fail: AtomicBool,
    cancel: AtomicBool,
    stopped: AtomicBool,
    requests: Mutex<Vec<(u16, TimelineTime, bool)>>,
    deliveries: AtomicUsize,
}

fn image(port: &str, time: TimelineTime, changed: bool) -> EffectProcessorInputImage {
    let (width, height, origin, par, alpha) = match port {
        "Backdrop" => (
            6,
            6,
            [-1, -1],
            SampleAspectRatio::SQUARE,
            ColorFrameAlpha::StraightFloat,
        ),
        "Foreground" => (
            4,
            5,
            [-1, -1],
            SampleAspectRatio::new(2, 1).unwrap(),
            ColorFrameAlpha::PremultipliedFloat,
        ),
        "Source" | "Mask" | "A" | "B" => (
            WIDTH,
            HEIGHT,
            [0, 0],
            SampleAspectRatio::SQUARE,
            ColorFrameAlpha::StraightFloat,
        ),
        "OptionalMask" | "RequiredMask" => (
            WIDTH + 2,
            HEIGHT + 2,
            [-1, -1],
            SampleAspectRatio::SQUARE,
            ColorFrameAlpha::StraightFloat,
        ),
        "RgbSource" => (
            WIDTH + 2,
            HEIGHT + 2,
            [-1, -1],
            SampleAspectRatio::SQUARE,
            if time < at(4.0) {
                ColorFrameAlpha::PremultipliedFloat
            } else {
                ColorFrameAlpha::StraightFloat
            },
        ),
        "Detail" if changed => (
            12,
            5,
            [-3, -1],
            SampleAspectRatio::new(1, 2).unwrap(),
            ColorFrameAlpha::Opaque,
        ),
        "Detail" => (
            10,
            5,
            [-2, -1],
            SampleAspectRatio::new(1, 2).unwrap(),
            ColorFrameAlpha::Opaque,
        ),
        _ => unreachable!(),
    };
    let extent = EffectFrameExtent::new(width, height);
    EffectProcessorInputImage {
        support: mondrian_effects::EffectProcessorInputSupport::Raster,
        time,
        extent,
        origin,
        sampling: ImageSampling::new(par, [Rational::new(1, 1); 2]).unwrap(),
        format: format(alpha),
        roi: extent.full_frame_roi(),
    }
}

struct Pixels {
    image: EffectProcessorInputImage,
    pixels: Vec<[f32; 4]>,
    facts: Arc<Facts>,
}

impl EffectProcessorInputWork for Pixels {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        self.pixels.capacity() * std::mem::size_of::<[f32; 4]>()
    }
    fn execute(
        self: Box<Self>,
        _: &mut EffectProcessorResources<'_>,
        _: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        self.facts.deliveries.fetch_add(1, Ordering::SeqCst);
        EffectFrameTileF32::new_with_format(
            self.image.time,
            self.image.extent,
            self.image.sampling,
            self.image.roi,
            0,
            self.image.format,
            self.pixels,
        )
        .map_err(Into::into)
    }
}

struct Source<'a> {
    binding: &'a EffectProcessorNamedInputBinding,
    ports: &'a [&'a str],
    facts: &'a Arc<Facts>,
    thread: std::thread::ThreadId,
}

impl EffectProcessorInputService for Source<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("General named inputs must never acquire a Clip prefix")
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(std::thread::current().id(), self.thread);
        assert!(binding.shares_origin(self.binding));
        assert_eq!(binding.clock(), EffectProcessorInputClock::Clip);
        assert_eq!(request.frame_extent, EffectFrameExtent::new(WIDTH, HEIGHT));
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let metadata = matches!(request.region, EffectProcessorInputRegion::PixelBounds { min, max } if min == max);
        self.facts.requests.lock().unwrap().push((slot, request.time, metadata));
        let current = f64::from_bits(self.facts.current.load(Ordering::SeqCst));
        let port = self.ports[slot as usize];
        if !metadata && port == "Detail" && request.time == at(current - 0.25) {
            if self.facts.cancel.load(Ordering::SeqCst) {
                self.facts.stopped.store(true, Ordering::SeqCst);
                return Err(EffectTemporalExecutionError::Canceled);
            }
            if self.facts.fail.load(Ordering::SeqCst) {
                return Err(EffectExecutionError::InputUnavailable {
                    reason: "selected General upstream failed".into(),
                }
                .into());
            }
        }
        let mut image = image(
            port,
            request.time,
            self.facts.changed.load(Ordering::SeqCst),
        );
        image.roi = request.region.pixel_roi(image.extent, image.origin)?;
        let count = (image.roi.width() * image.roi.height()) as usize;
        admit(count * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<Pixels>())?;
        if !metadata {
            assert_eq!(request.sampling, image.sampling);
            assert_eq!(request.format, image.format);
        }
        let pixels = match port {
            "Backdrop" => vec![[-2., 0.5, 4., 0.25]; count],
            "Foreground" if request.time == at(current + 0.5) => vec![[0.1, 3., -0.5, 0.5]; count],
            "Foreground" => vec![[-2., 0.5, 4., 0.25]; count],
            "Detail" => vec![[7., -1., 0.25, 1.]; count],
            "Source" => vec![[0.5, 0.25, 1.0, 0.5]; count],
            "A" => vec![[0.5, -0.25, 2.0, 0.75]; count],
            "B" => vec![[0.25, -3.0, 4.0, 0.125]; count],
            "RgbSource" => {
                assert!(request.time == at(current) || request.time == at(current - 0.25));
                let historical = request.time != at(current);
                let mut pixels = Vec::with_capacity(count);
                for y in image.roi.y()..image.roi.y() + image.roi.height() {
                    for x in image.roi.x()..image.roi.x() + image.roi.width() {
                        let x = (image.origin[0] + x as i32) as f32;
                        let y = (image.origin[1] + y as i32) as f32;
                        pixels.push([
                            2.0 + x * 0.125,
                            (if historical { -3.0 } else { -1.0 }) - y * 0.25,
                            (x - y) * 0.25,
                            if image.format.alpha().is_premultiplied() {
                                0.0
                            } else {
                                0.25
                            },
                        ]);
                    }
                }
                pixels
            }
            "Mask" | "OptionalMask" | "RequiredMask" => {
                let temporal = port != "Mask";
                assert!(
                    request.time == at(current) || (temporal && request.time == at(current - 0.25))
                );
                let mut pixels = Vec::with_capacity(count);
                for y in image.roi.y()..image.roi.y() + image.roi.height() {
                    for x in image.roi.x()..image.roi.x() + image.roi.width() {
                        let native_offset = i32::from(temporal);
                        let frame_x = image.origin[0] + x as i32 + native_offset;
                        let frame_y = image.origin[1] + y as i32 + native_offset;
                        let history = if request.time == at(current) { 0 } else { 16 };
                        let coverage = (2 * frame_x + 7 * frame_y + history) as f32 / 64.;
                        pixels.push([-4., 3., 2., coverage]);
                    }
                }
                pixels
            }
            _ => unreachable!(),
        };
        PreparedEffectProcessorInput::from_work(
            Pixels { image, pixels, facts: self.facts.clone() },
            admit,
        )
    }
}

fn bank(
    factory: &dyn EffectFloatProcessorFactory,
    occurrence: EffectProcessorOccurrenceId,
) -> EffectExecutionSession {
    let storage = factory
        .storage(EffectFloatProcessorSizing {
            occurrence_id: occurrence,
            parallelism: std::num::NonZeroUsize::MIN,
            width: WIDTH,
            height: HEIGHT,
            alpha_formats: factory.alpha_contract().source_outputs(),
        })
        .unwrap();
    let working_bytes =
        4 * storage.active_peak_bytes() + 4 * factory.feedback_budget_bytes() + 1024 * 1024;
    EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        // The resident also owns Suite allocations and reusable input storage
        // admitted during execution. Keep them inside the same working grant.
        max_processor_bytes: working_bytes,
        ..EffectExecutionSessionConfig::uncached(working_bytes)
    })
}

pub(super) fn run_three_inputs(refuse_packet: Option<fn()>, describe: Describe) {
    run_three_inputs_impl(refuse_packet, describe, false, false);
}

pub(super) fn run_three_inputs_graph(refuse_packet: Option<fn()>, describe: Describe) {
    run_three_inputs_impl(refuse_packet, describe, true, false);
}

pub(super) fn run_nominal_range_updates(describe: Describe) {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERAL_RANGE_UPDATES").unwrap(),
        "1"
    );
    run_three_inputs_impl(None, describe, true, true);
}

pub(super) fn run_prepared_zero_inputs(describe: Describe) {
    prepared::zero(describe);
}

fn run_three_inputs_impl(
    refuse_packet: Option<fn()>,
    describe: Describe,
    compiled_graph: bool,
    range_updates: bool,
) {
    let (helper, inspection, plugin, description) = selected(describe);
    assert_eq!(
        description.clips.iter().map(|clip| clip.name.as_str()).collect::<Vec<_>>(),
        ["Output", "Backdrop", "Foreground", "Detail", "OptionalMask"]
    );
    let mask = description.clips.last().unwrap();
    assert!(
        mask.optional
            && mask.is_mask
            && mask.supported_components == [app_host::openfx_host::OpenFxClipComponent::Alpha]
    );
    let factory = general_processor_factory(
        &helper,
        &inspection,
        &plugin,
        &description,
        PORTS.map(String::from).into(),
    )
    .unwrap();
    assert_eq!(
        factory.input_role(),
        EffectFloatProcessorInputRole::NamedImages(
            std::num::NonZeroU16::new(PORTS.len() as u16).unwrap()
        )
    );
    let mut author = if compiled_graph {
        let kind = app_host::openfx_effect::register_selected_openfx_version(
            &helper,
            &inspection,
            &plugin,
            OpenFxContext::General,
        )
        .expect("production registration of the exact General class and parameter schema");
        let mut author = instantiate_effect_node(kind).unwrap();
        assert_eq!(author.properties.iter().count(), 1);
        let path = author.properties.iter().next().unwrap().0.to_owned();
        author
            .properties
            .set_static_value(
                &path,
                mondrian_core::automation::PropertyValue::Double(0.25),
            )
            .unwrap();
        author
    } else {
        EffectNode::new(EffectType::External(format!(
            "fixture.general.named.{}",
            mondrian_core::EffectId::new()
        )))
    };
    author.params = serde_json::json!({"Transition": 0.25});
    let author_before = serde_json::to_value(&author).unwrap();
    let occurrence: EffectProcessorOccurrenceId = author.id.into();
    let binding = CustomEffectProcessorBinding::bind_named_float_factory(
        factory.clone(),
        occurrence,
        EffectProcessorInputClock::Clip,
        Some(EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap()),
    )
    .unwrap();
    assert_eq!(binding.occurrence_id(), Some(author.id));
    let mut ports = if compiled_graph {
        prepared::ports(&PORTS)
    } else {
        vec![]
    };
    let mut program = compiled_graph.then(|| prepared::prepare(&author, &ports, None));
    let mut rebound = false;
    let mut image_owner = None;
    let mut bank = bank(factory.as_ref(), occurrence);
    let facts = Arc::new(Facts::default());
    let mut retained_owner = None;
    let mut retired_owner = None;
    let cases = [
        (2.25, false, 0),
        (4.25, true, 0),
        (2.25, false, 3),
        (2.25, false, 0),
        (2.25, false, 1),
        (2.25, false, 0),
        (6.25, true, 2),
        (2.25, false, 0),
    ];
    // A complete-image owner has no fixed viewport. Run all layout/output
    // pairs together, then switch the same one-slot bank to viewport work.
    // Each transport must survive seeks and rebinding within its own run.
    let images = cases.iter().copied().filter(|&(_, _, failure)| compiled_graph && failure == 0);
    for (image, (current, changed, failure)) in
        images.map(|case| (true, case)).chain(cases.map(|case| (false, case)))
    {
        if failure == 3 && refuse_packet.is_none() {
            continue;
        }
        if range_updates {
            // Detail is an actually unbounded fixture source, not a Timeline
            // placement used as an availability cap. Keep its geometry fixed
            // so temporal metadata changes have their own native notification.
            ports[0].nominal_range = if changed {
                EffectImageInputNominalRange::Unbounded
            } else {
                prepared::ports(&PORTS)[0].nominal_range
            };
        }
        if (range_updates
            || (image && image_owner.is_some())
            || (!rebound && retained_owner.is_some()))
            && let Some(previous) = &program
        {
            let next = prepared::prepare(&author, &ports, Some(previous));
            let old = previous.named_image_input_binding(author.id).unwrap();
            let new = next.named_image_input_binding(author.id).unwrap();
            assert!(!old.shares_origin(new));
            assert!(next.input_for_named_processor(old).is_none());
            assert_eq!(
                previous.image_input_layout(author.id).unwrap().provider_revision(),
                next.image_input_layout(author.id).unwrap().provider_revision()
            );
            program = Some(next);
            rebound = !image;
        }
        facts.current.store(f64::to_bits(current), Ordering::SeqCst);
        facts.changed.store(changed && !range_updates, Ordering::SeqCst);
        facts.fail.store(failure == 1, Ordering::SeqCst);
        facts.cancel.store(failure == 2, Ordering::SeqCst);
        facts.stopped.store(false, Ordering::SeqCst);
        let before = facts.requests.lock().unwrap().len();
        let mut source = Source {
            binding: program
                .as_ref()
                .map(|program| program.named_image_input_binding(author.id).unwrap())
                .unwrap_or_else(|| binding.named_inputs().unwrap()),
            ports: &PORTS,
            facts: &facts,
            thread: std::thread::current().id(),
        };
        let mut checkpoint = || {
            facts
                .stopped
                .load(Ordering::SeqCst)
                .then_some(EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        let params = serde_json::to_value(parameters(current, PORTS.len())).unwrap();
        let graph = program.as_ref().map(|program| {
            let graph = program
                .evaluate_with_session(at(current), &mut bank)
                .expect("real General named source compiles through the original Definition");
            assert!(!graph.requires_source_image());
            assert!(graph.requires_processor_input_service());
            graph
        });
        let staging = (!compiled_graph).then(|| {
            EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(WIDTH, HEIGHT),
                format(ColorFrameAlpha::StraightFloat),
                ImageSampling::UNIT_SQUARE,
                vec![[0.; 4]; (WIDTH * HEIGHT) as usize],
            )
            .unwrap()
        });
        if failure == 3 {
            refuse_packet.expect("allocation fault case admitted")();
        }
        let output = control.with_borrowed_input_service(&mut source, |control| {
            if let Some(graph) = &graph {
                if image {
                    let node = graph
                        .graph()
                        .nodes
                        .iter()
                        .find(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
                        .unwrap()
                        .id;
                    let layout = bank
                        .query_processor_image_layout_f32(
                            graph,
                            node,
                            None,
                            EffectFrameExtent::new(WIDTH, HEIGHT),
                            format(ColorFrameAlpha::StraightFloat),
                            ImageSampling::UNIT_SQUARE,
                            1,
                            control,
                        )
                        .expect("query uses the real compiler's original named input binding");
                    assert!(layout.raster().is_some());
                    assert_eq!(layout.format(), format(ColorFrameAlpha::StraightFloat));
                    assert_eq!(layout.sampling(), ImageSampling::UNIT_SQUARE);
                    let feedback = control.take_feedback().unwrap();
                    assert_eq!(feedback.iter().count(), 1);
                    let receipt = feedback.iter().next().unwrap();
                    assert_eq!(receipt.occurrence_id(), occurrence);
                    let owner = (
                        receipt.feedback.owner,
                        receipt.feedback.snapshot.native_owner(),
                    );
                    assert_eq!(
                        *image_owner.get_or_insert(owner),
                        owner,
                        "layout and complete image keep one owner across seeks and rebinding"
                    );
                    let complete = bank
                        .produce_processor_image_f32(
                            graph,
                            node,
                            None,
                            EffectFrameExtent::new(WIDTH, HEIGHT),
                            format(ColorFrameAlpha::StraightFloat),
                            ImageSampling::UNIT_SQUARE,
                            1,
                            control,
                        )
                        .expect(
                            "complete named image uses the same compiler-bound sources and bank",
                        );
                    assert_eq!(complete.layout(), layout);
                    let (frame, origin) = complete.image().unwrap();
                    let expected = [
                        -2.0_f32 + 2. * 0.1 + 3. * 7.,
                        0.5 + 2. * 3. - 3.,
                        4. + 2. * -0.5 + 3. * 0.25,
                        0.6,
                    ];
                    for y in 0..HEIGHT {
                        for x in 0..WIDTH {
                            let local_x =
                                u32::try_from(i64::from(x) - i64::from(origin[0])).unwrap();
                            let local_y =
                                u32::try_from(i64::from(y) - i64::from(origin[1])).unwrap();
                            assert!(local_x < frame.width() && local_y < frame.height());
                            assert_eq!(
                                frame.pixels()[(local_y * frame.width() + local_x) as usize]
                                    .map(f32::to_bits),
                                expected.map(f32::to_bits)
                            );
                        }
                    }
                    let feedback = control.take_feedback().unwrap();
                    assert_eq!(feedback.iter().count(), 1);
                    let receipt = feedback.iter().next().unwrap();
                    assert_eq!(
                        (
                            receipt.feedback.owner,
                            receipt.feedback.snapshot.native_owner()
                        ),
                        owner
                    );
                    return None;
                }
                Some(bank.generate_compiled_rgba_f32(
                    EffectFrameExtent::new(WIDTH, HEIGHT),
                    format(ColorFrameAlpha::StraightFloat),
                    ImageSampling::UNIT_SQUARE,
                    graph,
                    1,
                    control,
                ))
            } else {
                Some(bank.execute_named_processor_f32_owned(
                    staging.expect("direct-bank control retains its original staging"),
                    &binding,
                    "fixture.general.named",
                    &params,
                    1,
                    0,
                    control,
                ))
            }
        });
        let Some(output) = output else {
            assert!(image);
            let residency = bank.diagnostics();
            assert_eq!(residency.processor_instances, 1);
            assert!(residency.processor_bytes <= residency.max_working_bytes);
            continue;
        };
        if failure == 3 {
            assert!(
                matches!(
                    output,
                    Err(EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::ProcessorHostResourceRefused { .. }
                    ))
                ),
                "parent metadata allocation keeps its resource disposition: {output:?}"
            );
            assert_eq!(
                facts.requests.lock().unwrap().len(),
                before,
                "packet admission must refuse before upstream work or native serial advancement"
            );
            assert_eq!(
                bank.diagnostics().processor_instances,
                1,
                "the original healthy processor remains retained"
            );
            // The next successful invocation must keep retained_owner. It also
            // proves no serial gap or terminated worker was hidden by the bank.
            continue;
        } else if failure == 1 {
            assert!(
                matches!(
                    output,
                    Err(EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::InputUnavailable { .. }
                    ))
                ),
                "original source provenance: {output:?}"
            );
            retired_owner = retained_owner.take();
        } else if failure == 2 {
            assert!(
                matches!(
                    output,
                    Err(EffectFloatExecutionError::Stopped {
                        reason: EffectProcessorStopReason::Canceled
                    })
                ),
                "original sticky stop: {output:?}"
            );
            retired_owner = retained_owner.take();
        } else {
            let output = output.unwrap_or_else(|error| {
                panic!(
                    "actual General: {error:?}; requests={:?}",
                    facts.requests.lock().unwrap()
                )
            });
            assert_eq!(output.format(), format(ColorFrameAlpha::StraightFloat));
            assert_eq!(output.sampling(), ImageSampling::UNIT_SQUARE);
            // Independent arithmetic oracle over raw HDR/association-preserving inputs.
            let expected = [
                -2.0_f32 + 2. * 0.1 + 3. * 7.,
                0.5 + 2. * 3. - 3.,
                4. + 2. * -0.5 + 3. * 0.25,
                0.6,
            ];
            assert_eq!(output.pixels().len(), (WIDTH * HEIGHT) as usize);
            for pixel in output.pixels() {
                assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
            }
            let feedback = control.take_feedback().unwrap();
            assert_eq!(feedback.iter().count(), 1);
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(receipt.occurrence_id(), occurrence);
            let owner = (
                receipt.feedback.owner,
                receipt.feedback.snapshot.native_owner(),
            );
            if let Some(retired) = retired_owner.take() {
                assert_ne!(owner, retired);
            }
            assert_ne!(
                Some(owner),
                image_owner,
                "viewport must replace the image-only owner"
            );
            assert_eq!(
                *retained_owner.get_or_insert(owner),
                owner,
                "one native instance across seek/third-port geometry changes"
            );
            let residency = bank.diagnostics();
            assert_eq!(residency.processor_instances, 1);
            assert!(residency.processor_bytes <= residency.max_working_bytes);
        }
        let requests = facts.requests.lock().unwrap();
        for slot in 0..PORTS.len() as u16 {
            assert!(
                requests[before..].contains(&(slot, at(current), true)),
                "each port starts with original metadata"
            );
        }
        if failure == 0 {
            for (slot, time) in [(1, current), (2, current + 0.5), (0, current - 0.25)] {
                assert_eq!(
                    requests[before..]
                        .iter()
                        .filter(|&&request| request == (slot, at(time), false))
                        .count(),
                    1,
                    "one real source pixel evaluation per port/time"
                );
            }
            if range_updates {
                for time in [-4_294_967_296.25, 4_294_967_296.25] {
                    assert_eq!(requests[before..].iter().filter(|&&request|
                        request == (0, at(time), false)).count(), 1,
                        "finite and unbounded metadata both defer actual availability to the source");
                }
            }
        }
    }
    if compiled_graph {
        assert!(rebound);
    }
    assert!(facts.deliveries.load(Ordering::SeqCst) > 0);
    assert_eq!(bank.diagnostics().processor_instances, 1);
    assert_eq!(serde_json::to_value(&author).unwrap(), author_before);
}

#[allow(
    dead_code,
    reason = "the shared App fixture is also compiled without the integration entry"
)]
pub(super) fn run_alpha_mask(describe: Describe, required: bool) {
    let (helper, inspection, plugin, description) = selected(describe);
    let name = if required {
        "RequiredMask"
    } else {
        "OptionalMask"
    };
    let mask = description.clips.iter().find(|clip| clip.name == name).unwrap();
    assert_eq!(mask.optional, !required);
    assert!(mask.is_mask && mask.temporal_access);
    assert_eq!(
        mask.supported_components,
        [app_host::openfx_host::OpenFxClipComponent::Alpha]
    );
    let disconnected = general_processor_factory(
        &helper,
        &inspection,
        &plugin,
        &description,
        PORTS.map(String::from).into(),
    );
    assert_eq!(
        disconnected.is_err(),
        required,
        "connection must follow Clip optionality"
    );
    let ports = [name, PORTS[0], PORTS[1], PORTS[2]];
    let factory = general_processor_factory(
        &helper,
        &inspection,
        &plugin,
        &description,
        ports.map(String::from).into(),
    )
    .expect("General admits the connected Alpha-only clip");
    run_named_pixel_cases(
        &factory,
        &ports,
        [2.25, 4.25, 2.25],
        true,
        |_| {
            (
                parameters(2.25, ports.len()).values,
                ColorFrameAlpha::StraightFloat,
            )
        },
        |_, x, y| {
            // Pixel (0, 0) begins one row/column inside the negative-origin source.
            let expected = (2 * (x + 1) + 7 * (y + 1)) as f32 / 64.;
            [expected, expected + 0.25, -3., 0.75]
        },
    );
}

#[allow(
    dead_code,
    reason = "the shared App fixture also compiles without the integration entry"
)]
pub(super) fn run_rgb_input(describe: Describe) {
    use app_host::openfx_host::OpenFxClipComponent;

    let (helper, inspection, plugin, description) = selected(describe);
    let mode = std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap();
    let switching = mode == "switch-input-components";
    let integer = mode == "short-input";
    let ports = ["RgbSource"];
    let source = description.clips.iter().find(|clip| clip.name == ports[0]).unwrap();
    assert!(!source.optional && source.temporal_access && !source.is_mask);
    let required = if switching {
        &[
            OpenFxClipComponent::Rgba,
            OpenFxClipComponent::Rgb,
            OpenFxClipComponent::Alpha,
        ][..]
    } else {
        &[OpenFxClipComponent::Rgb][..]
    };
    assert_eq!(source.supported_components, required);
    let factory = general_processor_factory(
        &helper,
        &inspection,
        &plugin,
        &description,
        ports.map(String::from).into(),
    )
    .unwrap();
    run_named_pixel_cases(
        &factory,
        &ports,
        if switching {
            [4.25; 3]
        } else {
            [2.25, 4.25, 2.25]
        },
        true,
        |case| {
            let mut values = parameters(2.25, ports.len()).values;
            if switching {
                values.get_mut("Transition").unwrap().value =
                    OpenFxParameterValue::Double([0.25, 0.5, 0.75][case]);
            }
            (values, ColorFrameAlpha::StraightFloat)
        },
        |case, x, y| {
            if switching && case == 1 {
                return [0.25, 0.25, -3.0, 0.5];
            }
            let (x, y) = (x as f32, y as f32);
            let blue = (x - y) / 4.0;
            if integer {
                let normalized = (blue.clamp(0.0, 1.0) * 65535.0).round() / 65535.0;
                [1.0, 0.0, normalized, 0.5]
            } else {
                [2.0 + x / 8.0, -3.0 - y / 4.0, blue, 0.5]
            }
        },
    );
}

#[allow(
    dead_code,
    reason = "the shared App fixture is also compiled without the integration entry"
)]
pub(super) fn run_official_basic_mask(describe: Describe) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == "uk.co.thefoundry.BasicGainPlugin")
        .expect("official SDK Basic binary");
    let description = describe(&helper, &inspection, plugin, OpenFxContext::General);
    let mask = description.clips.iter().find(|clip| clip.name == "Mask").unwrap();
    assert!(mask.optional);
    assert_eq!(
        mask.supported_components,
        [app_host::openfx_host::OpenFxClipComponent::Alpha]
    );
    let ports = ["Mask", "Source"];
    let factory = general_processor_factory(
        &helper,
        &inspection,
        plugin,
        &description,
        ports.map(String::from).into(),
    )
    .unwrap();
    run_named_pixel_cases(
        &factory,
        &ports,
        [0.25, 0.5, 0.25],
        false,
        |_| {
            (
                BTreeMap::from([
                    (
                        "scale".into(),
                        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(2.0)),
                    ),
                    (
                        "scaleComponents".into(),
                        OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
                    ),
                ]),
                ColorFrameAlpha::StraightFloat,
            )
        },
        |_, x, y| {
            let coverage = (2 * x + 7 * y) as f32 / 64.;
            [0.5, 0.25, 1., 0.5].map(|component| component * (1. + coverage))
        },
    );
}

#[allow(
    dead_code,
    reason = "the shared App fixture also compiles without the integration entry"
)]
pub(super) fn run_published_shuffle(describe: Describe, version_major: u32, vary_depth: bool) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").expect("published Natron Misc bundle"),
    );
    let inspection = app_host::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let selected = OpenFxPluginDescriptor {
        identifier: "net.sf.openfx.ShufflePlugin".into(),
        api_version: 1,
        version_major,
        version_minor: 0,
    };
    assert!(inspection.plugins.contains(&selected));
    let description = describe(&helper, &inspection, &selected, OpenFxContext::General);
    // Shuffle 3.0 intentionally preserves its historical A/B exchange in
    // native Render. Distinct connected inputs make that behavior observable.
    let (ports, channel_port): (&[&str], _) = if version_major == 3 {
        (&["A", "B"], "B")
    } else {
        (&["A"], "A")
    };
    let factory = general_processor_factory(
        &helper,
        &inspection,
        &selected,
        &description,
        ports.iter().map(|&port| String::from(port)).collect(),
    )
    .unwrap();
    let choice = |name: &str, label: &str| {
        let parameter = description
            .parameters
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("Shuffle does not expose parameter {name}"));
        let option = parameter
            .choices
            .iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("Shuffle does not expose {label} in {name}"));
        OpenFxParameterBinding::constant(OpenFxParameterValue::Choice(option.key.parse().unwrap()))
    };
    let depth = ["Byte (8 bits)", "Short (16 bits)", "Float (32 bits)"];
    let signal = if vary_depth {
        [
            (
                "RGBA",
                ColorFrameAlpha::StraightFloat,
                [128.0 / 255.0, 1.0, 0.0, 128.0 / 255.0],
            ),
            (
                "RGBA",
                ColorFrameAlpha::StraightFloat,
                [32768.0 / 65535.0, 1.0, 0.0, 32768.0 / 65535.0],
            ),
            (
                "RGBA",
                ColorFrameAlpha::StraightFloat,
                [0.5, 2.0, -0.25, 0.5],
            ),
        ]
    } else {
        [
            ("RGB", ColorFrameAlpha::Opaque, [0.5, 2.0, -0.25, 1.0]),
            (
                "Alpha",
                ColorFrameAlpha::StraightFloat,
                [0.0, 0.0, 0.0, 0.5],
            ),
            (
                "RGBA",
                ColorFrameAlpha::StraightFloat,
                [0.5, 2.0, -0.25, 0.5],
            ),
        ]
    };
    run_named_pixel_cases(
        &factory,
        ports,
        [2.25, 4.25, 2.25],
        false,
        |case| {
            let (components, alpha, _) = signal[case];
            let mut values = BTreeMap::from([
                (
                    "outputComponents".into(),
                    choice("outputComponents", components),
                ),
                (
                    "outputPremult".into(),
                    choice("outputPremult", "Unpremultiplied"),
                ),
                (
                    "outputR".into(),
                    choice("outputR", &format!("{channel_port}.Color.R")),
                ),
                (
                    "outputG".into(),
                    choice("outputG", &format!("{channel_port}.Color.B")),
                ),
                (
                    "outputB".into(),
                    choice("outputB", &format!("{channel_port}.Color.G")),
                ),
                (
                    "outputA".into(),
                    choice("outputA", &format!("{channel_port}.Color.R")),
                ),
                (
                    "setGBAFromR".into(),
                    OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
                ),
            ]);
            if vary_depth {
                values.insert(
                    "outputBitDepth".into(),
                    choice("outputBitDepth", depth[case]),
                );
            }
            (values, alpha)
        },
        |case, _, _| signal[case].2,
    );
}

fn run_named_pixel_cases(
    factory: &Arc<dyn EffectFloatProcessorFactory>,
    ports: &[&str],
    times: [f64; 3],
    expect_history: bool,
    case_parameters: impl Fn(usize) -> (BTreeMap<String, OpenFxParameterBinding>, ColorFrameAlpha),
    pixel_oracle: impl Fn(usize, usize, usize) -> [f32; 4],
) {
    let occurrence = mondrian_core::EffectId::new().into();
    let binding = CustomEffectProcessorBinding::bind_named_float_factory(
        factory.clone(),
        occurrence,
        EffectProcessorInputClock::Clip,
        Some(EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap()),
    )
    .unwrap();
    let mut session = bank(factory.as_ref(), occurrence);
    let facts = Arc::new(Facts::default());
    let mut owner = None;
    let extent = EffectFrameExtent::new(WIDTH, HEIGHT);
    for (case, current) in times.into_iter().enumerate() {
        facts.current.store(current.to_bits(), Ordering::SeqCst);
        let mut source = Source {
            binding: binding.named_inputs().unwrap(),
            ports,
            facts: &facts,
            thread: std::thread::current().id(),
        };
        let mut stop = || None;
        let mut control = EffectProcessorControl::new(&mut stop);
        let mut params = parameters(current, ports.len());
        let (values, output_alpha) = case_parameters(case);
        params.values = values;
        let params = serde_json::to_value(params).unwrap();
        let staging = EffectFloatFrame::from_pixels(
            extent,
            format(ColorFrameAlpha::StraightFloat),
            ImageSampling::UNIT_SQUARE,
            vec![[0.; 4]; (WIDTH * HEIGHT) as usize],
        )
        .unwrap();
        let output = control
            .with_borrowed_input_service(&mut source, |control| {
                session.execute_named_processor_f32_owned(
                    staging,
                    &binding,
                    "fixture.general.named-pixels",
                    &params,
                    1,
                    0,
                    control,
                )
            })
            .expect("actual Product worker renders through the named-input graph owner");
        assert_eq!(output.format(), format(output_alpha));
        assert_eq!(output.extent(), extent);
        for (y, row) in output.pixels().chunks_exact(WIDTH as usize).enumerate() {
            for (x, pixel) in row.iter().enumerate() {
                assert_eq!(
                    *pixel,
                    pixel_oracle(case, x, y),
                    "case {case}, pixel ({x}, {y})"
                );
            }
        }
        let feedback = control.take_feedback().unwrap();
        assert_eq!(feedback.iter().count(), 1);
        let receipt = feedback.iter().next().unwrap();
        let current_owner = (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner(),
        );
        assert_eq!(*owner.get_or_insert(current_owner), current_owner);
        let mut requests = facts.requests.lock().unwrap();
        assert!(requests.contains(&(0, at(current), false)));
        assert_eq!(
            requests.contains(&(0, at(current - 0.25), false)),
            expect_history
        );
        requests.clear();
    }
    assert_eq!(session.diagnostics().processor_instances, 1);
}

pub(super) fn run_zero_inputs(describe: Describe) {
    let (helper, inspection, plugin, description) = selected(describe);
    assert_eq!(
        description.clips.iter().map(|clip| clip.name.as_str()).collect::<Vec<_>>(),
        ["Output", "Source"]
    );
    assert!(description.clips[1].optional);
    let factory =
        general_processor_factory(&helper, &inspection, &plugin, &description, Vec::new()).unwrap();
    assert_eq!(factory.input_role(), EffectFloatProcessorInputRole::NoImage);
    assert!(!factory.requires_input_service());
    let key = format!("fixture.general.zero.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "General zero fixture",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, context| {
                Ok(Some(
                    serde_json::to_value(parameters(context.time.to_f64() * RATE.to_f64(), 0))
                        .unwrap(),
                ))
            }),
            None,
            EffectCachePolicy::Uncacheable,
            factory.clone(),
        ),
    )
    .unwrap();
    let author = instantiate_effect_node(EffectType::External(key)).unwrap();
    let author_before = serde_json::to_value(&author).unwrap();
    let geometry = EffectProjectGeometry::new(WIDTH, HEIGHT, SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        RATE,
        geometry,
        mondrian_core::TimelineTimeRange::new(at(0.), at(9.)).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(&author),
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let mut bank = bank(factory.as_ref(), author.id.into());
    let mut retained_owner = None;
    for current in [2.25, 6.25, 2.25] {
        let graph = program.evaluate(at(current)).unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = bank
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(WIDTH, HEIGHT),
                format(ColorFrameAlpha::StraightFloat),
                ImageSampling::UNIT_SQUARE,
                &graph,
                1,
                &mut control,
            )
            .unwrap();
        assert_eq!(
            output.pixels(),
            &[[2., -1., 3., 0.4]; (WIDTH * HEIGHT) as usize]
        );
        let feedback = control.take_feedback().unwrap();
        assert_eq!(feedback.iter().count(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), author.id.into());
        let owner = (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner(),
        );
        assert_eq!(
            *retained_owner.get_or_insert(owner),
            owner,
            "General zero retains its own native instance"
        );
    }
    assert_eq!(bank.diagnostics().processor_instances, 1);
    assert_eq!(serde_json::to_value(&author).unwrap(), author_before);
}
