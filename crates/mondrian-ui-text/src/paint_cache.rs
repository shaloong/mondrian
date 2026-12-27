//! Short workbench labels are repainted at the playback rate. Keep only the
//! positioned glyphs, never an atlas address, clip, tint or screen coordinate.
use std::hash::{BuildHasher, RandomState};

use cosmic_text::{Attrs, Family, FontSystem, LayoutGlyph, Weight};

use crate::layout::TextLayout;

const BUCKETS: usize = 64;
const LABELS_PER_BUCKET: usize = 8;
const MAX_LABEL_BYTES: usize = 128;
const MAX_GLYPHS: usize = 128;

type Glyphs = Box<[(f32, LayoutGlyph)]>;

struct Label {
    text: Box<str>,
    size: u32,
    width: Option<u32>,
    glyphs: Glyphs,
}

#[derive(Default)]
pub(crate) struct PaintCache {
    hash: RandomState,
    buckets: Vec<Vec<Label>>,
}

impl PaintCache {
    pub(crate) fn layout(
        &mut self,
        fonts: &mut FontSystem,
        text: &str,
        font_size: f32,
        max_width: Option<f32>,
    ) -> PaintLayout<'_> {
        if text.len() > MAX_LABEL_BYTES
            || !font_size.is_finite()
            || max_width.is_some_and(|w| !w.is_finite())
        {
            return PaintLayout::Uncached(Box::new(shape(fonts, text, font_size, max_width)));
        }
        let size = font_size.to_bits();
        let width = max_width.map(f32::to_bits);
        if self.buckets.is_empty() {
            self.buckets.resize_with(BUCKETS, Vec::new);
        }
        // A hash selects a small LRU bucket. Always check every shaping input.
        let index = self.hash.hash_one((text, size, width)) as usize % BUCKETS;
        let bucket = &mut self.buckets[index];
        if let Some(hit) = bucket
            .iter()
            .position(|l| l.size == size && l.width == width && &*l.text == text)
        {
            bucket[..=hit].rotate_right(1);
        } else {
            let layout = shape(fonts, text, font_size, max_width);
            let glyphs: Glyphs =
                drawable(&layout).take(MAX_GLYPHS + 1).map(|(y, g)| (y, g.clone())).collect();
            if glyphs.len() > MAX_GLYPHS {
                return PaintLayout::Uncached(Box::new(layout));
            }
            if bucket.len() == LABELS_PER_BUCKET {
                bucket.pop();
            }
            bucket.insert(0, Label { text: text.into(), size, width, glyphs });
        }
        PaintLayout::Cached(&bucket[0].glyphs)
    }
}

pub(crate) enum PaintLayout<'a> {
    Cached(&'a [(f32, LayoutGlyph)]),
    Uncached(Box<TextLayout>),
}

impl PaintLayout<'_> {
    pub(crate) fn glyphs(&self) -> impl Iterator<Item = (f32, &LayoutGlyph)> {
        let (cached, layout) = match self {
            Self::Cached(slice) => (*slice, None),
            Self::Uncached(layout) => (&[][..], Some(layout.as_ref())),
        };
        cached.iter().map(|(y, g)| (*y, g)).chain(layout.into_iter().flat_map(drawable))
    }
}

fn shape(fonts: &mut FontSystem, text: &str, font_size: f32, max_width: Option<f32>) -> TextLayout {
    let attrs = Attrs::new().family(Family::SansSerif).weight(Weight::NORMAL);
    if let Some(w) = max_width {
        TextLayout::new_multiline(fonts, text, attrs, font_size, w)
    } else {
        TextLayout::new_single_line(fonts, text, attrs, font_size)
    }
}

// Shape with whitespace and bidi controls intact. Skip only atlas requests
// for invisible spans, using offsets relative to each run's own source line.
fn drawable(layout: &TextLayout) -> impl Iterator<Item = (f32, &LayoutGlyph)> {
    layout.buffer().layout_runs().flat_map(|run| {
        let text = run.text;
        let line_y = run.line_y;
        run.glyphs
            .iter()
            .filter(move |glyph| !text.get(glyph.start..glyph.end).is_some_and(invisible))
            .map(move |glyph| (line_y, glyph))
    })
}

fn invisible(span: &str) -> bool {
    !span.is_empty()
        && span.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_labels_share_only_exact_shaping_inputs_and_stay_bounded() {
        let mut fonts = FontSystem::new();
        let mut cache = PaintCache::default();
        let text = "office \u{2067}שלום\u{2069}\nA B";
        let mut first = None;
        for (size, width) in [
            (16., None),
            (18., None),
            (16., Some(21.)),
            (16., Some(70.)),
            (16., None),
        ] {
            let fresh = shape(&mut fonts, text, size, width);
            let layout = cache.layout(&mut fonts, text, size, width);
            let PaintLayout::Cached(slice) = &layout else {
                panic!("short label not retained")
            };
            assert!(!slice.is_empty());
            if size == 16. && width.is_none() {
                assert_eq!(*first.get_or_insert(slice.as_ptr()), slice.as_ptr());
            }
            let key = |(y, g): (f32, &LayoutGlyph)| {
                (
                    y,
                    g.x,
                    g.y,
                    g.font_size,
                    g.font_id,
                    g.glyph_id,
                    g.start,
                    g.end,
                )
            };
            assert!(layout.glyphs().map(key).eq(drawable(&fresh).map(key)));
        }

        let long = "a".repeat(MAX_LABEL_BYTES + 1);
        let layout = cache.layout(&mut fonts, &long, 16., None);
        assert!(matches!(layout, PaintLayout::Uncached(_)));
        let fresh = shape(&mut fonts, &long, 16., None);
        assert_eq!(layout.glyphs().count(), drawable(&fresh).count());
        for i in 0..=BUCKETS * LABELS_PER_BUCKET {
            let label = format!("Time {i}");
            let _ = cache.layout(&mut fonts, &label, 16., None);
        }
        assert_eq!(cache.buckets.len(), BUCKETS);
        assert!(cache.buckets.iter().all(|b| b.len() <= LABELS_PER_BUCKET));
    }
}
