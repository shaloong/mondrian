//! Geometry stays on the author grid until its complete group transform and
//! render density are known. There is no bitmap intermediary to enlarge.
mod path;
mod scan;
mod shadow;
#[cfg(test)]
mod tests;

use super::{
    decoration_style, shape_runs, title_decoration, BasicTitleRasterError as Error,
    BasicTitleRasterizer, ResolvedCanvas,
};
use cosmic_text::{CacheKey, CacheKeyFlags, Command};
use mondrian_core::{EvaluatedBasicTitle, VectorGroupTransform};
use std::collections::HashMap;
use title_decoration::{Rect, Style};

type Result<T> = std::result::Result<T, Error>;
type Point = [f64; 2];
type Pixel = [f32; 4];

const MAX_EDGES: usize = 1 << 18;
const MAX_CROSSINGS: usize = 1 << 24;
const MAX_LINES: usize = 1024;
// Positioned displays can legitimately contain several independent labels.
// Bound their combined shaping and copy cost before cloning any text.
const MAX_GROUP_TEXT_BYTES: usize = 1 << 20;
const MAX_AXIS: usize = 65536;
const MAX_OUTLINE_BYTES: usize = 4 << 20;
const MAX_COORDINATE: f64 = (1u32 << 24) as f64;

fn budget(resource: &'static str, limit: usize) -> Error {
    Error::VectorBudgetExceeded { resource, limit }
}
fn storage<T>(n: usize) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Error::DecorationAllocationFailed)?;
    Ok(v)
}

#[derive(Clone, Copy)]
struct Projection([f64; 6]);
impl Projection {
    fn new(group: VectorGroupTransform, density: f32) -> Self {
        Self(group.coefficients().map(|v| v * f64::from(density)))
    }
    fn point(self, [x, y]: Point) -> Result<Point> {
        let [a, b, tx, c, d, ty] = self.0;
        let p = [a * x + b * y + tx, c * x + d * y + ty];
        if p.iter().any(|v| !v.is_finite() || v.abs() > MAX_COORDINATE) {
            return Err(Error::RasterSizeOverflow);
        }
        Ok(p)
    }
    fn direction(self, [x, y]: Point) -> Point {
        let [a, b, _, c, d, _] = self.0;
        [a * x + b * y, c * x + d * y]
    }
}

#[derive(Default)]
struct Work {
    edges: usize,
    crossings: usize,
    pixels: u64,
    glyphs: u32,
}

struct Line {
    edges: Vec<scan::Edge>,
    bounds: Rect,
    shadow: Option<shadow::Shadow>,
}

pub(super) struct Group {
    pub(super) bounds: Rect,
    pub(super) glyphs: u32,
    lines: Vec<Line>,
    style: Style,
}

/// Request-local outlines avoid both repeated glyph extraction and retaining
/// large hinted images in the session cache. Skip caching beyond the cap.
#[derive(Default)]
struct Outlines {
    commands: HashMap<CacheKey, Box<[Command]>>,
    bytes: usize,
}

impl Group {
    pub(super) fn prepare(
        owner: &mut BasicTitleRasterizer,
        title: &EvaluatedBasicTitle,
        canvas: &ResolvedCanvas,
    ) -> Result<Self> {
        let style = decoration_style(title);
        let motion = title.vector_transform;
        let empty = Rect { x0: 0, y0: 0, x1: 1, y1: 1 };
        if motion.is_empty() {
            return Ok(Self { bounds: empty, glyphs: 0, lines: Vec::new(), style });
        }
        if title.positioned_lines.len() > MAX_LINES {
            return Err(budget("positioned lines", MAX_LINES));
        }
        let text_bytes = title.positioned_lines.iter().try_fold(title.text.len(), |total, line| {
            total.checked_add(line.text.len())
        });
        if text_bytes.is_none_or(|bytes| bytes > MAX_GROUP_TEXT_BYTES) {
            return Err(budget("group text bytes", MAX_GROUP_TEXT_BYTES));
        }
        let transform = Projection::new(motion, canvas.uniform_scale);
        let mut work = Work::default();
        let mut outlines = Outlines::default();
        let mut lines = storage(title.positioned_lines.len().max(1))?;
        let mut append = |text: &EvaluatedBasicTitle| -> Result<()> {
            let font_system =
                owner.font_system.get_or_insert_with(super::super::discover_title_fonts);
            let (buffer, offset, glyphs) = shape_runs(font_system, text, canvas, 1.)?;
            work.glyphs = work.glyphs.checked_add(glyphs).ok_or(Error::RasterSizeOverflow)?;
            let mut ink = path::Path::new(transform, style, &mut work);
            for run in buffer.buffer.layout_runs() {
                for glyph in run.glyphs {
                    if !buffer.visible(run.line_i, glyph.start) {
                        continue;
                    }
                    let cluster =
                        run.text.get(glyph.start..glyph.end).ok_or(Error::InvalidImageDomain {
                            reason: "invalid shaped glyph cluster",
                        })?;
                    if cluster.chars().all(|ch| {
                        ch.is_whitespace()
                            || ch.is_control()
                            || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
                    }) {
                        continue;
                    }
                    let key = CacheKey::new(
                        glyph.font_id,
                        glyph.glyph_id,
                        glyph.font_size,
                        (0., 0.),
                        glyph.font_weight,
                        glyph.cache_key_flags | CacheKeyFlags::DISABLE_HINTING,
                    )
                    .0;
                    let origin = [
                        f64::from(offset[0])
                            + f64::from(glyph.x)
                            + f64::from(glyph.x_offset) * f64::from(glyph.font_size),
                        f64::from(offset[1]) + f64::from(run.line_y) + f64::from(glyph.y)
                            - f64::from(glyph.y_offset) * f64::from(glyph.font_size),
                    ];
                    if let Some(commands) = outlines.commands.get(&key) {
                        ink.glyph(commands, origin)?;
                    } else {
                        let commands = owner
                            .swash_cache
                            .get_outline_commands_uncached(font_system, key)
                            .filter(|p| !p.is_empty())
                            .ok_or(Error::MissingVectorOutline { glyph_id: glyph.glyph_id })?;
                        ink.glyph(&commands, origin)?;
                        let bytes = size_of_val(&*commands)
                            + size_of::<CacheKey>()
                            + size_of::<Box<[Command]>>();
                        if bytes <= MAX_OUTLINE_BYTES - outlines.bytes {
                            outlines
                                .commands
                                .try_reserve(1)
                                .map_err(|_| Error::DecorationAllocationFailed)?;
                            outlines.commands.insert(key, commands);
                            outlines.bytes += bytes;
                        }
                    }
                }
            }
            if let Some(line) = ink.finish()? {
                let (w, h) = line.bounds.dimensions()?;
                work.pixels = work
                    .pixels
                    .checked_add(u64::from(w) * u64::from(h))
                    .ok_or(Error::RasterSizeOverflow)?;
                lines.push(line);
            }
            Ok(())
        };
        if title.positioned_lines.is_empty() {
            append(title)?;
        } else {
            let mut text = title.clone();
            text.positioned_lines.clear();
            for line in &title.positioned_lines {
                text.text.clone_from(&line.text);
                text.layout_anchor = Some(line.anchor);
                text.font_size = line.font_size;
                append(&text)?;
            }
        }
        let bounds = lines.iter().map(|l| l.bounds).reduce(Rect::union).unwrap_or(empty);
        let (width, height) = bounds.dimensions()?;
        let area = u64::from(width) * u64::from(height);
        let pixels = if title.positioned_lines.is_empty() {
            area
        } else {
            area.saturating_add(work.pixels)
        };
        let limit = if style.geometry_active() {
            title_decoration::MAX_PIXELS
        } else {
            super::MAX_RASTER_PIXELS
        };
        if pixels > limit {
            return Err(Error::RasterBudgetExceeded { width, height, max_pixels: limit });
        }
        if width.max(height) as usize > MAX_AXIS {
            return Err(budget("axis", MAX_AXIS));
        }
        if style.geometry_active() {
            let bytes = area as usize
                * (size_of::<Pixel>()
                    + if style.shadow_active() {
                        2 * size_of::<u16>()
                    } else {
                        0
                    })
                + (width as usize + height as usize + 1) * size_of::<u64>();
            if bytes > title_decoration::MAX_JOB_BYTES {
                return Err(Error::DecorationByteBudgetExceeded {
                    required: bytes,
                    limit: title_decoration::MAX_JOB_BYTES,
                });
            }
        }
        Ok(Self { bounds, glyphs: work.glyphs, lines, style })
    }

    pub(super) fn paint(self, count: usize) -> Result<Vec<Pixel>> {
        let mut pixels = storage(count)?;
        pixels.resize(count, [0.; 4]);
        let style = self.style;
        if style.opacity == 0. {
            return Ok(pixels);
        }
        let stride = self.bounds.dimensions()?.0 as usize;
        for line in self.lines {
            let left = (line.bounds.x0 - self.bounds.x0) as usize;
            let top = (line.bounds.y0 - self.bounds.y0) as usize;
            let width = line.bounds.dimensions()?.0 as usize;
            let shade = line.shadow.map(|shadow| shadow.coverage(&line)).transpose()?;
            scan::render(&line, [0.; 2], |x, y, [ink, stroke, background]| {
                let dst = &mut pixels[(top + y) * stride + left + x];
                if style.background_active() {
                    title_decoration::over(
                        dst,
                        style.background_color,
                        background * style.background_opacity,
                    );
                }
                if let Some(shade) = &shade {
                    title_decoration::over(
                        dst,
                        style.shadow_color,
                        f32::from(shade[y * width + x]) / 65535.,
                    );
                }
                if style.stroke_active() {
                    title_decoration::over(dst, style.stroke_color, stroke);
                }
                title_decoration::over(dst, style.fill, ink);
            })?;
        }
        for pixel in &mut pixels {
            let [r, g, b, a] = *pixel;
            if a > 0. {
                *pixel = [r / a, g / a, b / a, a * style.opacity];
            }
        }
        Ok(pixels)
    }
}
