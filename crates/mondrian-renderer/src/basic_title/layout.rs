//! Shape once, then admit the final crop before allocating any RGBA plane.
//! A positioned title shares one resolved face and sampling grid across lines.
//! Cache lookups during layout borrow geometry only. The rasterizer is
//! exclusively borrowed until the approved draw finishes and publishes.

use super::{
    admit_raster, basic_title_raster_request_identity, bind_face_fingerprint, color_channels,
    cosmic_align, cosmic_style, paint_coverage, resolve_font_face, title_decoration,
    title_metadata_rect, title_raster_identity, title_rect_origin,
    trim_swash_cache_to_aggregate_budget, validate_canvas, validate_face_binding,
    validate_title_safe_margin, BasicTitleFontQuery, BasicTitleRasterDiagnostics,
    BasicTitleRasterError, BasicTitleRasterFrame, BasicTitleRasterIdentity,
    BasicTitleRasterMetadata, BasicTitleRasterizer, PixelBounds, ResolvedBasicTitleFontFace,
    MAX_RASTER_PIXELS,
};
use crate::CpuColorFrame;

mod vector;
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Weight, Wrap};
use mondrian_core::{
    BasicTitleHorizontalAlign, BasicTitleVerticalAlign, EvaluatedBasicTitle, ImageSampling,
    Resolution, SampleAspectRatio, WorkingColorSpace, WorkingRgbaF32Frame,
};

#[derive(Clone, Copy)]
pub(super) struct TitleCanvas {
    pub(super) author_resolution: Resolution,
    pub(super) title_safe_margin: f32,
    pub(super) sampled_resolution: Resolution,
    pub(super) working_color_space: WorkingColorSpace,
    pub(super) owner_sample_aspect_ratio: SampleAspectRatio,
}

struct ResolvedCanvas {
    canvas: TitleCanvas,
    face: ResolvedBasicTitleFontFace,
    sampling: ImageSampling,
    uniform_scale: f32,
}

impl ResolvedCanvas {
    fn identity(&self, title: &EvaluatedBasicTitle) -> BasicTitleRasterIdentity {
        let request = basic_title_raster_request_identity(
            title,
            self.canvas.author_resolution,
            self.canvas.title_safe_margin,
            self.canvas.sampled_resolution,
            self.canvas.working_color_space,
            self.canvas.owner_sample_aspect_ratio,
        );
        title_raster_identity(request, self.face.fingerprint)
    }

    fn metadata(
        &self,
        identity: BasicTitleRasterIdentity,
        sampled_origin: [i32; 2],
        width: u32,
        height: u32,
    ) -> BasicTitleRasterMetadata {
        BasicTitleRasterMetadata {
            extent: mondrian_effects::EffectFrameExtent::new(width, height),
            sampled_origin,
            sampled_scale: self.uniform_scale,
            sampling: self.sampling,
            working_color_space: self.canvas.working_color_space,
            identity,
            face_fingerprint: self.face.fingerprint,
        }
    }
}

struct ShapedText {
    buffer: ShapedRuns,
    offset: [i32; 2],
    decoration: Option<title_decoration::Plan>,
    bilinear: bool,
    opacity: f32,
    glyphs: u32,
}

struct LineLayout {
    metadata: BasicTitleRasterMetadata,
    // A hit stays in the session cache. Even a cloned pixel Arc must wait
    // for admission. No cache insertion can occur while laying out lines.
    draw: Option<ShapedText>,
}

enum Draw {
    Cached,
    Text(Box<ShapedText>),
    Vector(Box<vector::Group>),
    Positioned(Vec<LineLayout>),
}

struct TitleLayout {
    metadata: BasicTitleRasterMetadata,
    face: ResolvedBasicTitleFontFace,
    draw: Draw,
}

impl TitleLayout {
    fn pixel_count(&self) -> Result<usize, BasicTitleRasterError> {
        let width = self.metadata.extent.width();
        let height = self.metadata.extent.height();
        admit_raster(width, height)?;
        let count = u64::from(width) * u64::from(height);
        if let Draw::Positioned(lines) = &self.draw {
            let mut total = count;
            for line in lines {
                let extent = line.metadata.extent;
                total =
                    total.saturating_add(u64::from(extent.width()) * u64::from(extent.height()));
                if total > MAX_RASTER_PIXELS {
                    return Err(BasicTitleRasterError::RasterBudgetExceeded {
                        width,
                        height,
                        max_pixels: MAX_RASTER_PIXELS,
                    });
                }
            }
        }
        usize::try_from(count).map_err(|_| BasicTitleRasterError::RasterSizeOverflow)
    }
}

/// Plain text uses sampled glyph metrics. Vector groups transform the
/// shaped author-grid outlines at their final density.
struct ShapedRuns {
    buffer: Buffer,
    // The first hidden cluster, in logical order. A byte offset alone is
    // ambiguous because shaping restarts its offsets on each paragraph.
    cutoff: Option<(usize, usize)>,
}

impl ShapedRuns {
    fn new(buffer: Buffer, reveal: f32) -> Self {
        let cutoff = if reveal == 1.0 {
            None
        } else if reveal == 0.0 {
            Some((0, 0))
        } else {
            let mut clusters: Vec<_> = buffer
                .layout_runs()
                .flat_map(|run| run.glyphs.iter().map(move |glyph| (run.line_i, glyph.start)))
                .collect();
            cluster_cutoff(&mut clusters, reveal)
        };
        Self { buffer, cutoff }
    }

    fn visible(&self, line: usize, start: usize) -> bool {
        self.cutoff.is_none_or(|cut| (line, start) < cut)
    }

    fn draw(
        &self,
        font_system: &mut FontSystem,
        cache: &mut cosmic_text::SwashCache,
        color: cosmic_text::Color,
        callback: impl FnMut(i32, i32, u32, u32, cosmic_text::Color),
    ) {
        use cosmic_text::Renderer;
        let mut renderer = cosmic_text::LegacyRenderer { font_system, cache, callback };
        for run in self.buffer.layout_runs() {
            for glyph in run.glyphs {
                if self.visible(run.line_i, glyph.start) {
                    renderer.glyph(
                        glyph.physical((0., run.line_y), 1.),
                        glyph.color_opt.unwrap_or(color),
                    );
                }
            }
        }
    }
}

fn cluster_cutoff(clusters: &mut Vec<(usize, usize)>, reveal: f32) -> Option<(usize, usize)> {
    // Visual order can be reversed or mixed. Combining marks and ligatures
    // share one source cluster and must not advance the counter twice.
    clusters.sort_unstable();
    clusters.dedup();
    clusters
        .get((f64::from(reveal) * clusters.len() as f64).floor() as usize)
        .copied()
}

#[test]
fn reveal_counts_clusters_in_logical_order_across_lines_and_direction_changes() {
    let mut clusters = vec![(0, 0), (0, 0), (0, 6), (0, 2), (1, 0)];
    assert_eq!(cluster_cutoff(&mut clusters, 0.), Some((0, 0)));
    assert_eq!(cluster_cutoff(&mut clusters, 0.5), Some((0, 6)));
    assert_eq!(cluster_cutoff(&mut clusters, 0.75), Some((1, 0)));
    assert_eq!(cluster_cutoff(&mut clusters, 1.), None);
}

fn shape_runs(
    font_system: &mut FontSystem,
    title: &EvaluatedBasicTitle,
    resolved: &ResolvedCanvas,
    uniform_scale: f32,
) -> Result<(ShapedRuns, [f32; 2], u32), BasicTitleRasterError> {
    let primary_id = resolved.face.id;
    let requested_style = cosmic_style(title.font_style);
    let requested_weight = Weight(title.font_weight);
    let TitleCanvas { author_resolution, title_safe_margin, .. } = resolved.canvas;
    let sampled_font_size = title.font_size * uniform_scale;
    let sampled_line_height = sampled_font_size * title.line_height;
    if !(sampled_font_size.is_finite()
        && sampled_font_size > 0.
        && sampled_line_height.is_finite()
        && sampled_line_height > 0.
        && title.tracking_em.is_finite()
        && (0.0..=1.0).contains(&title.reveal))
    {
        return Err(BasicTitleRasterError::InvalidImageDomain {
            reason: "invalid title layout metrics",
        });
    }
    let safe_margin_per_side = title_safe_margin * 0.5;
    let safe_width = author_resolution.width as f32 * (1.0 - title_safe_margin) * uniform_scale;
    let safe_height = author_resolution.height as f32 * (1.0 - title_safe_margin) * uniform_scale;
    let safe_left = author_resolution.width as f32 * safe_margin_per_side * uniform_scale;
    let safe_top = author_resolution.height as f32 * safe_margin_per_side * uniform_scale;

    let mut buffer = Buffer::new(
        font_system,
        Metrics::new(sampled_font_size, sampled_line_height),
    );
    buffer.set_size(Some(safe_width.max(1.0)), None);
    buffer.set_wrap(Wrap::None);
    let attrs = Attrs::new()
        .family(Family::Name(title.font_family.as_str()))
        .weight(requested_weight)
        .style(requested_style)
        .letter_spacing(title.tracking_em);
    buffer.set_text(
        title.text.as_str(),
        &attrs,
        Shaping::Advanced,
        Some(cosmic_align(title.horizontal_align)),
    );
    buffer.shape_until_scroll(font_system, true);

    let mut glyphs = 0u32;
    let mut block_height = 0.0f32;
    for run in buffer.layout_runs() {
        block_height = block_height.max(run.line_top + run.line_height);
        for glyph in run.glyphs {
            glyphs = glyphs.saturating_add(1);
            if glyph.font_id != primary_id {
                let fallback = font_system
                    .db()
                    .face(glyph.font_id)
                    .map(|face| face.post_script_name.clone())
                    .unwrap_or_else(|| format!("{:?}", glyph.font_id));
                return Err(BasicTitleRasterError::UndeclaredFontFallback {
                    requested_family: title.font_family.clone(),
                    fallback_postscript_name: fallback,
                });
            }
        }
    }
    let vertical_offset = match title.vertical_align {
        BasicTitleVerticalAlign::Top => safe_top,
        BasicTitleVerticalAlign::Center => safe_top + ((safe_height - block_height).max(0.0) * 0.5),
        BasicTitleVerticalAlign::Bottom => safe_top + (safe_height - block_height).max(0.0),
    };
    let [left, top] = title.layout_anchor.map_or([safe_left, vertical_offset], |position| {
        let alignment_offset = match title.horizontal_align {
            BasicTitleHorizontalAlign::Left => 0.0,
            BasicTitleHorizontalAlign::Center => safe_width.max(1.0) * 0.5,
            BasicTitleHorizontalAlign::Right => safe_width.max(1.0),
        };
        [
            position[0] * uniform_scale - alignment_offset,
            position[1] * uniform_scale,
        ]
    });
    Ok((ShapedRuns::new(buffer, title.reveal), [left, top], glyphs))
}

fn decoration_style(title: &EvaluatedBasicTitle) -> title_decoration::Style {
    let appearance = title.appearance;
    title_decoration::Style {
        fill: color_channels(title.fill),
        stroke_width: appearance.stroke_width,
        stroke_color: color_channels(appearance.stroke_color),
        shadow_distance: appearance.shadow_distance,
        shadow_angle: appearance.shadow_angle,
        shadow_softness: appearance.shadow_softness,
        shadow_color: color_channels(appearance.shadow_color),
        background_color: color_channels(appearance.background_color),
        background_opacity: appearance.background_opacity,
        opacity: appearance.opacity,
    }
}

impl BasicTitleRasterizer {
    fn layout_title(
        &mut self,
        title: &EvaluatedBasicTitle,
        canvas: TitleCanvas,
    ) -> Result<TitleLayout, BasicTitleRasterError> {
        validate_canvas(canvas.author_resolution, canvas.sampled_resolution)?;
        validate_title_safe_margin(canvas.title_safe_margin)?;
        let font_system = self.font_system.get_or_insert_with(super::discover_title_fonts);
        let query = BasicTitleFontQuery::from_title(title);
        let face = resolve_font_face(font_system, &query)?;
        bind_face_fingerprint(
            &mut self.face_bindings,
            query,
            &face.postscript_name,
            face.fingerprint,
        )?;
        let uniform_scale = (canvas.sampled_resolution.width as f32
            / canvas.author_resolution.width as f32)
            .min(canvas.sampled_resolution.height as f32 / canvas.author_resolution.height as f32);
        let sampling =
            ImageSampling::from_uniform_f32(canvas.owner_sample_aspect_ratio, uniform_scale)?;
        let resolved = ResolvedCanvas { canvas, face, sampling, uniform_scale };
        let identity = resolved.identity(title);
        if let Some(cached) = self.cache.peek(&identity) {
            return Ok(TitleLayout {
                metadata: cached.metadata(),
                face: resolved.face,
                draw: Draw::Cached,
            });
        }
        let (metadata, draw) = if !title.vector_transform.is_identity() {
            let group = vector::Group::prepare(self, title, &resolved)?;
            let origin = title_rect_origin(group.bounds)?;
            let (width, height) = group.bounds.dimensions()?;
            (
                resolved.metadata(identity, origin, width, height),
                Draw::Vector(Box::new(group)),
            )
        } else if title.positioned_lines.is_empty() {
            let (metadata, shaped) = self.shape_text(title, &resolved, identity)?;
            (metadata, Draw::Text(Box::new(shaped)))
        } else {
            self.layout_positioned_lines(title, &resolved, identity)?
        };
        Ok(TitleLayout { metadata, face: resolved.face, draw })
    }

    fn check_layout_face(
        &self,
        face: &ResolvedBasicTitleFontFace,
    ) -> Result<(), BasicTitleRasterError> {
        let system = self.font_system.as_ref().ok_or_else(|| {
            BasicTitleRasterError::FontFaceUnavailable {
                postscript_name: face.postscript_name.clone(),
            }
        })?;
        validate_face_binding(system, face.id, &face.postscript_name, face.fingerprint)
    }

    fn layout_positioned_lines(
        &mut self,
        title: &EvaluatedBasicTitle,
        resolved: &ResolvedCanvas,
        identity: BasicTitleRasterIdentity,
    ) -> Result<(BasicTitleRasterMetadata, Draw), BasicTitleRasterError> {
        let mut styled = title.clone();
        styled.positioned_lines.clear();
        // All lines share the parent's material. Apply opacity only to the union.
        styled.appearance.opacity = 1.0;
        let mut lines = Vec::with_capacity(title.positioned_lines.len());
        for line in &title.positioned_lines {
            styled.text.clone_from(&line.text);
            styled.layout_anchor = Some(line.anchor);
            styled.font_size = line.font_size;
            let key = resolved.identity(&styled);
            let layout = if let Some(cached) = self.cache.peek(&key) {
                LineLayout { metadata: cached.metadata(), draw: None }
            } else {
                let (metadata, draw) = self.shape_text(&styled, resolved, key)?;
                LineLayout { metadata, draw: Some(draw) }
            };
            lines.push(layout);
        }
        let bounds = lines
            .iter()
            .map(|line| title_metadata_rect(line.metadata))
            .reduce(|a, b| a.union(b))
            .ok_or(BasicTitleRasterError::InvalidImageDomain {
                reason: "empty positioned title",
            })?;
        let origin = title_rect_origin(bounds)?;
        let (width, height) = bounds.dimensions()?;
        Ok((
            resolved.metadata(identity, origin, width, height),
            Draw::Positioned(lines),
        ))
    }

    fn shape_text(
        &mut self,
        title: &EvaluatedBasicTitle,
        resolved: &ResolvedCanvas,
        identity: BasicTitleRasterIdentity,
    ) -> Result<(BasicTitleRasterMetadata, ShapedText), BasicTitleRasterError> {
        let font_system = self.font_system.get_or_insert_with(super::discover_title_fonts);
        let uniform_scale = resolved.uniform_scale;
        let (buffer, [left, top], glyphs) =
            shape_runs(font_system, title, resolved, uniform_scale)?;
        let offset_x = left.round() as i32;
        let offset_y = top.round() as i32;

        let appearance = title.appearance;
        let style = decoration_style(title);
        let geometry_active = style.geometry_active();
        let mut bounds = PixelBounds::default();
        let mut ink: Option<title_decoration::Rect> = None;
        buffer.draw(
            font_system,
            &mut self.swash_cache,
            cosmic_text::Color::rgb(255, 255, 255),
            |x, y, width, height, color| {
                if color.a() == 0 || width == 0 || height == 0 {
                    return;
                }
                if geometry_active {
                    let x0 = i64::from(x) + i64::from(offset_x);
                    let y0 = i64::from(y) + i64::from(offset_y);
                    let glyph = title_decoration::Rect {
                        x0,
                        y0,
                        x1: x0 + i64::from(width),
                        y1: y0 + i64::from(height),
                    };
                    ink = Some(ink.map_or(glyph, |current| current.union(glyph)));
                } else {
                    bounds.include(
                        x.saturating_add(offset_x),
                        y.saturating_add(offset_y),
                        width,
                        height,
                    );
                }
            },
        );
        trim_swash_cache_to_aggregate_budget(
            &mut self.swash_cache,
            self.cache_bytes,
            self.max_cache_bytes,
            self.max_glyph_cache_entries,
        );

        let (crop_x, crop_y, width, height, decoration_plan) = match (ink, geometry_active) {
            (Some(ink), true) => {
                let plan = title_decoration::Plan::for_ink(ink, style, uniform_scale)
                    .map_err(BasicTitleRasterError::from)?;
                let crop = plan.crop();
                let [crop_x, crop_y] = title_rect_origin(crop)?;
                let (width, height) = plan.dimensions();
                (crop_x, crop_y, width, height, Some(plan))
            }
            _ => {
                let (crop_x, crop_y, width, height) = bounds.extent()?.unwrap_or((0, 0, 1, 1));
                (crop_x, crop_y, width, height, None)
            }
        };
        let bilinear_composite_projection = geometry_active || title.layout_anchor.is_some();

        let metadata = resolved.metadata(identity, [crop_x, crop_y], width, height);
        Ok((
            metadata,
            ShapedText {
                buffer,
                offset: [offset_x, offset_y],
                decoration: decoration_plan,
                bilinear: bilinear_composite_projection,
                opacity: appearance.opacity,
                glyphs,
            },
        ))
    }

    pub(super) fn measure_title(
        &mut self,
        title: &EvaluatedBasicTitle,
        canvas: TitleCanvas,
    ) -> Result<BasicTitleRasterMetadata, BasicTitleRasterError> {
        let layout = self.layout_title(title, canvas)?;
        if !matches!(layout.draw, Draw::Cached) {
            self.check_layout_face(&layout.face)?;
        }
        Ok(layout.metadata)
    }

    /// The only nonzero admission is the exact source crop. Scratch lines
    /// count against the producer limit and cannot be drawn before this grant.
    pub(super) fn paint_title<E: From<BasicTitleRasterError>>(
        &mut self,
        title: &EvaluatedBasicTitle,
        canvas: TitleCanvas,
        mut admit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<BasicTitleRasterFrame, E> {
        let layout = self.layout_title(title, canvas)?;
        let count = layout.pixel_count()?;
        let bytes = count
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        admit(bytes)?;
        let TitleLayout { metadata, face, draw } = layout;
        let mut rasters = Vec::new();
        let frame = match draw {
            Draw::Cached => return Ok(self.borrow_cached(metadata.identity)?),
            Draw::Text(text) => self.paint_text(title, &face, metadata, *text)?,
            Draw::Vector(group) => {
                let glyphs = group.glyphs;
                let pixels = group.paint(count)?;
                metadata.finish(title, &face, glyphs, pixels, true)
            }
            Draw::Positioned(lines) => {
                rasters.reserve_exact(lines.len());
                let mut glyphs = 0u32;
                for line in lines {
                    let raster = match line.draw {
                        None => self.borrow_cached(line.metadata.identity)?,
                        Some(text) => self.paint_text(title, &face, line.metadata, text)?,
                    };
                    glyphs = glyphs.saturating_add(raster.diagnostics().glyphs);
                    rasters.push(raster);
                }
                let pixels = composite_lines(&rasters, metadata, count, title.appearance.opacity);
                metadata.finish(title, &face, glyphs, pixels, true)
            }
        };
        // Do not publish a prefix of a title on failure or evict a line
        // referenced by a later cache hit in this same request.
        self.check_layout_face(&face)?;
        for raster in rasters {
            if !raster.diagnostics().cache_hit {
                self.insert_cache(raster.identity(), raster);
            }
        }
        self.insert_cache(metadata.identity, frame.clone());
        Ok(frame)
    }

    fn borrow_cached(
        &mut self,
        identity: BasicTitleRasterIdentity,
    ) -> Result<BasicTitleRasterFrame, BasicTitleRasterError> {
        let mut frame = self.cache.get(&identity).cloned().ok_or(
            BasicTitleRasterError::InvalidImageDomain {
                reason: "title cache changed during admission",
            },
        )?;
        frame.diagnostics.cache_hit = true;
        Ok(frame)
    }

    fn paint_text(
        &mut self,
        title: &EvaluatedBasicTitle,
        face: &ResolvedBasicTitleFontFace,
        metadata: BasicTitleRasterMetadata,
        text: ShapedText,
    ) -> Result<BasicTitleRasterFrame, BasicTitleRasterError> {
        let ShapedText {
            buffer,
            offset: [offset_x, offset_y],
            decoration: decoration_plan,
            bilinear,
            opacity,
            glyphs,
        } = text;
        let font_system = self.font_system.get_or_insert_with(super::discover_title_fonts);
        let [crop_x, crop_y] = metadata.sampled_origin;
        let width = metadata.extent.width();
        let height = metadata.extent.height();
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BasicTitleRasterError::RasterSizeOverflow)?;
        let mut decoration = decoration_plan
            .map(title_decoration::Raster::prepare_plan)
            .transpose()
            .map_err(BasicTitleRasterError::from)?;
        let mut pixels = if decoration.is_some() {
            Vec::new()
        } else {
            vec![[0.0f32; 4]; pixel_count]
        };
        let mut decoration_result: Result<(), title_decoration::Error> = Ok(());
        buffer.draw(
            font_system,
            &mut self.swash_cache,
            cosmic_text::Color::rgb(255, 255, 255),
            |x, y, draw_width, draw_height, color| {
                if color.a() == 0 {
                    return;
                }
                if let Some(decoration) = &mut decoration {
                    if decoration_result.is_ok() {
                        decoration_result = decoration.add_coverage(
                            i64::from(x) + i64::from(offset_x),
                            i64::from(y) + i64::from(offset_y),
                            draw_width,
                            draw_height,
                            color.a(),
                        );
                    }
                    return;
                }
                paint_coverage(
                    &mut pixels,
                    width,
                    height,
                    x.saturating_add(offset_x).saturating_sub(crop_x),
                    y.saturating_add(offset_y).saturating_sub(crop_y),
                    draw_width,
                    draw_height,
                    color.a() as f32 / 255.0,
                    title.fill,
                );
            },
        );
        trim_swash_cache_to_aggregate_budget(
            &mut self.swash_cache,
            self.cache_bytes,
            self.max_cache_bytes,
            self.max_glyph_cache_entries,
        );
        decoration_result.map_err(BasicTitleRasterError::from)?;
        let pixels = if let Some(decoration) = decoration {
            let output = decoration.finish();
            debug_assert_eq!(
                (output.crop_x, output.crop_y, output.width, output.height),
                (i64::from(crop_x), i64::from(crop_y), width, height)
            );
            output.pixels
        } else {
            if opacity != 1.0 {
                for pixel in &mut pixels {
                    pixel[3] *= opacity;
                    if pixel[3] == 0.0 {
                        *pixel = [0.0; 4];
                    }
                }
            }
            pixels
        };

        Ok(metadata.finish(title, face, glyphs, pixels, bilinear))
    }
}

impl BasicTitleRasterMetadata {
    fn finish(
        self,
        title: &EvaluatedBasicTitle,
        face: &ResolvedBasicTitleFontFace,
        glyphs: u32,
        pixels: Vec<[f32; 4]>,
        bilinear: bool,
    ) -> BasicTitleRasterFrame {
        BasicTitleRasterFrame {
            frame: CpuColorFrame::working_with_composite_projection(
                WorkingRgbaF32Frame {
                    sampling: self.sampling,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width: self.extent.width(),
                    height: self.extent.height(),
                    data: pixels,
                    color_space: self.working_color_space,
                },
                bilinear,
            ),
            sampled_origin: self.sampled_origin,
            sampled_scale: self.sampled_scale,
            identity: self.identity,
            diagnostics: BasicTitleRasterDiagnostics {
                requested_family: title.font_family.clone(),
                resolved_postscript_name: face.postscript_name.clone(),
                resolved_weight: face.resolved_weight,
                face_fingerprint: self.face_fingerprint,
                glyphs,
                cache_hit: false,
            },
        }
    }
}

fn composite_lines(
    rasters: &[BasicTitleRasterFrame],
    metadata: BasicTitleRasterMetadata,
    pixel_count: usize,
    opacity: f32,
) -> Vec<[f32; 4]> {
    let bounds = title_metadata_rect(metadata);
    let width = metadata.extent.width();
    let mut pixels = vec![[0.0f32; 4]; pixel_count];
    for raster in rasters {
        let frame = raster.frame().rgba_f32();
        let [raster_x, raster_y] = raster.sampled_origin();
        let dst_x = (i64::from(raster_x) - bounds.x0) as usize;
        let dst_y = (i64::from(raster_y) - bounds.y0) as usize;
        for (row, src) in frame.data.chunks_exact(frame.width as usize).enumerate() {
            let start = (dst_y + row) * width as usize + dst_x;
            for (dst, &src) in pixels[start..start + src.len()].iter_mut().zip(src) {
                title_decoration::over(dst, src, 1.0);
            }
        }
    }
    for pixel in &mut pixels {
        let [r, g, b, a] = *pixel;
        if a > 0.0 && opacity > 0.0 {
            *pixel = [r / a, g / a, b / a, a * opacity];
        } else {
            *pixel = [0.0; 4];
        }
    }

    pixels
}
