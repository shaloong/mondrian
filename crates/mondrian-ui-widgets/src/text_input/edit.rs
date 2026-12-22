use crate::text_metrics::{
    navigate_single_line, single_line_geometry, single_line_selection_geometry,
};
use mondrian_ui_core::widget::{
    AccessibilityText, AccessibilityTextPosition, AccessibilityTextRun,
};
use mondrian_ui_core::{TextCaretAffinity, TextInputCaretPosition};
use mondrian_ui_text::{SingleLineTextCaret, SingleLineTextNavigation};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

// Both editors use whitespace-delimited words and logical grapheme columns.
// Scan forward so contextual clusters (including regional indicators) retain
// their original boundaries. Never restart segmentation for each column.
fn word_starts(line: &str) -> impl Iterator<Item = usize> + '_ {
    let mut after_space = true;
    line.graphemes(true).enumerate().filter_map(move |(index, cluster)| {
        let space = cluster.chars().all(char::is_whitespace);
        let starts_word = after_space && !space;
        after_space = space;
        starts_word.then_some(index)
    })
}

pub(super) fn logical_text_runs(text: &str) -> Vec<Range<usize>> {
    let mut start = 0;
    let mut rows: Vec<_> = text
        .split_inclusive('\n')
        .map(|line| {
            let end = start + line.len();
            let range = start..end;
            start = end;
            range
        })
        .collect();
    if text.is_empty() || text.ends_with('\n') {
        rows.push(start..start);
    }
    rows
}

pub(super) fn exact_grapheme_index(text: &str, byte: usize) -> Option<usize> {
    if byte == text.len() {
        Some(TextEditState::grapheme_count(text))
    } else {
        text.grapheme_indices(true).position(|(start, _)| start == byte)
    }
}

/// Project real editor runs without inventing glyph bounds. AccessKit stores
/// one u8 length per selectable character; an unrepresentable cluster leaves
/// the ordinary semantic value available rather than splitting the cluster.
pub(super) fn accessibility_text(
    text: &str,
    rows: impl IntoIterator<Item = Range<usize>>,
    anchor: usize,
    focus: usize,
) -> Option<AccessibilityText> {
    let mut runs = Vec::new();
    let mut positions = [None, None];
    let mut words = word_starts(text).peekable();
    let mut previous_end = 0;
    let mut offset = 0;
    for row in rows {
        if row.start != previous_end {
            return None;
        }
        let value = text.get(row.clone())?;
        // AccessKit's word offsets use u8. Split a long visual row into
        // linked runs of at most 255 graphemes without changing word or
        // selection boundaries.
        let lengths = value
            .graphemes(true)
            .map(|cluster| u8::try_from(cluster.len()).ok())
            .collect::<Option<Vec<_>>>()?;
        let mut byte_start = row.start;
        let chunks = lengths.len().div_ceil(255).max(1);
        for chunk in 0..chunks {
            let begin = chunk * 255;
            let lengths = &lengths[begin..(begin + 255).min(lengths.len())];
            let run = runs.len();
            let mut byte = byte_start;
            for index in 0..=lengths.len() {
                for (position, wanted) in positions.iter_mut().zip([anchor, focus]) {
                    if byte == wanted {
                        *position = Some(AccessibilityTextPosition { run, character: index });
                    }
                }
                if let Some(&length) = lengths.get(index) {
                    byte += usize::from(length);
                }
            }
            let mut starts = Vec::new();
            while words.peek().is_some_and(|&index| index < offset + lengths.len()) {
                starts.push(u8::try_from(words.next()?.checked_sub(offset)?).ok()?);
            }
            offset += lengths.len();
            runs.push(AccessibilityTextRun {
                text: text.get(byte_start..byte)?.to_owned(),
                character_lengths: lengths.to_vec(),
                word_starts: starts,
                continues_line: chunk + 1 < chunks,
            });
            byte_start = byte;
        }
        if byte_start != row.end {
            return None;
        }
        previous_end = row.end;
    }
    if previous_end != text.len() || runs.is_empty() {
        return None;
    }
    Some(AccessibilityText { runs, anchor: positions[0]?, focus: positions[1]? })
}

pub(super) fn prev_word_boundary_in_line(line: &str, from: usize) -> usize {
    word_starts(line).take_while(|&i| i < from).last().unwrap_or(0)
}

pub(super) fn next_word_boundary_in_line(line: &str, from: usize) -> usize {
    word_starts(line)
        .find(|&i| i > from)
        .unwrap_or_else(|| TextEditState::grapheme_count(line))
}

/// A word includes its trailing spaces. Clicking whitespace selects only
/// that whitespace run, even at the start of a line.
pub(super) fn word_range_in_line(line: &str, column: usize) -> std::ops::Range<usize> {
    let mut start = 0;
    let mut end = 0;
    let mut previous_space = false;
    for (index, cluster) in line.graphemes(true).enumerate() {
        let space = cluster.chars().all(char::is_whitespace);
        if index <= column {
            if space != previous_space {
                start = index;
            }
        } else if previous_space && !space {
            break;
        }
        previous_space = space;
        end += 1;
    }
    if column >= end {
        end..end
    } else {
        start..end
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TextEditState {
    pub(super) text: String,
    pub(super) cursor: TextInputCaretPosition,
    pub(super) selection_start: Option<TextInputCaretPosition>,
}

impl TextEditState {
    pub(super) fn with_text(text: String) -> Self {
        // Programmatic source is authoritative model content. Single-line
        // display projection must never apply the user input/paste edit policy.
        let cursor = TextInputCaretPosition::at_logical_boundary(Self::grapheme_count(&text));
        Self { text, cursor, selection_start: None }
    }
    pub(super) fn text(&self) -> &str {
        &self.text
    }
    pub(super) fn set_text(&mut self, text: String) {
        *self = Self::with_text(text);
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn select_all(&mut self) {
        self.cursor = TextInputCaretPosition::at_logical_boundary(self.len_graphemes());
        self.selection_start = Some(TextInputCaretPosition::default());
    }
    pub(super) fn grapheme_count(s: &str) -> usize {
        // CRLF is the only multi-byte extended grapheme made of ASCII.
        if s.is_ascii() && !s.as_bytes().contains(&b'\r') {
            s.len()
        } else {
            s.graphemes(true).count()
        }
    }
    pub(super) fn grapheme_byte_idx(&self, index: usize) -> usize {
        if index >= self.text.len() {
            return self.text.len();
        }
        self.text
            .grapheme_indices(true)
            .nth(index)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len())
    }
    fn byte_caret(&self) -> SingleLineTextCaret {
        SingleLineTextCaret {
            byte_index: self.grapheme_byte_idx(self.cursor.grapheme_index),
            affinity: self.cursor.affinity,
        }
    }
    pub(super) fn position_admitted(position: TextInputCaretPosition, count: usize) -> bool {
        position.grapheme_index <= count
            && (position.grapheme_index != 0 || position.affinity == TextCaretAffinity::BeforeNext)
            && (position.grapheme_index != count
                || count == 0
                || position.affinity == TextCaretAffinity::AfterPrevious)
    }
    pub(super) fn len_graphemes(&self) -> usize {
        Self::grapheme_count(&self.text)
    }
    pub(super) fn clear_selection(&mut self) {
        self.selection_start = None;
    }
    pub(super) fn has_selection(&self) -> bool {
        self.selection_start
            .is_some_and(|anchor| anchor.grapheme_index != self.cursor.grapheme_index)
    }
    pub(super) fn selection_byte_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_start?.grapheme_index;
        let cursor = self.cursor.grapheme_index;
        (anchor != cursor).then(|| {
            (
                self.grapheme_byte_idx(anchor.min(cursor)),
                self.grapheme_byte_idx(anchor.max(cursor)),
            )
        })
    }
    pub(super) fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_byte_range() else {
            return false;
        };
        let association = self
            .selection_start
            .filter(|anchor| anchor.grapheme_index < self.cursor.grapheme_index)
            .map_or(self.cursor.affinity, |anchor| anchor.affinity);
        self.text.replace_range(start..end, "");
        self.set_forward_byte_endpoint(start, association);
        self.clear_selection();
        true
    }
    pub(super) fn line_geometry(
        &self,
        font_size: f32,
        pointer_x: Option<f32>,
    ) -> Option<mondrian_ui_text::SingleLineTextGeometry> {
        single_line_geometry(&self.text, font_size, self.byte_caret(), pointer_x)
    }
    pub(super) fn selection_geometry(
        &self,
        font_size: f32,
    ) -> Option<mondrian_ui_text::SingleLineTextSelectionGeometry> {
        single_line_selection_geometry(
            &self.text,
            font_size,
            self.byte_caret(),
            self.selection_byte_range().map(|(start, end)| start..end),
        )
    }
    fn set_byte_caret(&mut self, caret: SingleLineTextCaret) {
        if !caret.is_valid_for(&self.text) {
            return;
        }
        self.cursor = TextInputCaretPosition {
            grapheme_index: Self::grapheme_count(&self.text[..caret.byte_index]),
            affinity: caret.affinity,
        };
    }
    pub(super) fn set_cursor_from_text_x(&mut self, x: f32, font_size: f32) {
        if let Some(caret) = self.line_geometry(font_size, Some(x)).and_then(|line| line.hit_caret)
        {
            self.set_byte_caret(caret);
        }
    }
    pub(super) fn cursor_text_x(&self, font_size: f32) -> f32 {
        self.line_geometry(font_size, None).map_or(0.0, |line| line.caret_x)
    }
    pub(super) fn navigate(
        &mut self,
        font_size: f32,
        navigation: SingleLineTextNavigation,
        extend: bool,
    ) {
        let collapse = if extend {
            None
        } else {
            self.selection_byte_range().map(|(start, end)| start..end)
        };
        if let Some(caret) = navigate_single_line(
            &self.text,
            font_size,
            self.byte_caret(),
            navigation,
            collapse,
        ) {
            if extend {
                self.selection_start.get_or_insert(self.cursor);
            } else {
                self.clear_selection();
            }
            self.set_byte_caret(caret);
        }
    }
    pub(super) fn delete_grapheme_before(&mut self) -> bool {
        let cursor = self.cursor.grapheme_index;
        if cursor == 0 {
            return false;
        }
        let start = self.grapheme_byte_idx(cursor - 1);
        let end = self.grapheme_byte_idx(cursor);
        self.text.replace_range(start..end, "");
        self.set_forward_byte_endpoint(start, self.cursor.affinity);
        true
    }
    pub(super) fn delete_grapheme_at(&mut self) -> bool {
        let cursor = self.cursor.grapheme_index;
        if cursor >= self.len_graphemes() {
            return false;
        }
        let start = self.grapheme_byte_idx(cursor);
        let end = self.grapheme_byte_idx(cursor + 1);
        self.text.replace_range(start..end, "");
        self.set_forward_byte_endpoint(start, self.cursor.affinity);
        true
    }
    pub(super) fn insert_normalized_at_cursor(&mut self, text: &str) {
        let byte = self.byte_caret().byte_index;
        self.text.insert_str(byte, text);
        self.set_forward_byte_endpoint(byte + text.len(), TextCaretAffinity::AfterPrevious);
    }
    fn set_forward_byte_endpoint(&mut self, byte: usize, association: TextCaretAffinity) {
        if byte == self.text.len() {
            self.cursor = TextInputCaretPosition::at_logical_boundary(self.len_graphemes());
            return;
        }
        // Complete-text segmentation is essential: a combining mark or ZWJ
        // can join graphemes on either side of the inserted byte interval.
        let mut next = 0;
        let mut boundary = self.text.len();
        for (start, _) in self.text.grapheme_indices(true) {
            if start >= byte {
                boundary = start;
                break;
            }
            next += 1;
        }
        self.cursor = TextInputCaretPosition::at_logical_boundary(next);
        // Preserve a surviving side of a BiDi seam only at an unchanged
        // interior boundary. A joined EGC's forward endpoint belongs to it.
        if boundary == byte && byte != 0 && byte != self.text.len() {
            self.cursor.affinity = association;
        }
    }
    pub(super) fn move_cursor_to(&mut self, position: usize) {
        self.cursor =
            TextInputCaretPosition::at_logical_boundary(position.min(self.len_graphemes()));
    }
    pub(super) fn move_cursor_with_selection(&mut self, position: usize, extend: bool) {
        if extend {
            self.selection_start.get_or_insert(self.cursor);
        } else {
            self.clear_selection();
        }
        self.move_cursor_to(position);
    }
    pub(super) fn next_word_boundary(&self, from: usize) -> usize {
        next_word_boundary_in_line(&self.text, from)
    }

    pub(super) fn prev_word_boundary(&self, from: usize) -> usize {
        prev_word_boundary_in_line(&self.text, from)
    }
}

impl super::history::TextHistoryState for TextEditState {
    type Position = TextInputCaretPosition;
    fn history_text(&self) -> &str {
        &self.text
    }
    fn history_cursor(&self) -> TextInputCaretPosition {
        self.cursor
    }
    fn history_anchor(&self) -> Option<TextInputCaretPosition> {
        self.selection_start
    }
    fn history_restore(
        text: &str,
        cursor: TextInputCaretPosition,
        anchor: Option<TextInputCaretPosition>,
    ) -> Self {
        Self {
            text: text.to_owned(),
            cursor,
            selection_start: anchor,
        }
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    #[test]
    fn count_and_byte_offsets_agree_with_full_segmentation() {
        for s in ["", "a\tb", "a\r\nb", "\r\r\n", "e\u{301}山", "🇨🇳👩‍💻"] {
            let state = TextEditState::with_text(s.to_owned());
            let mut offsets: Vec<_> = s.grapheme_indices(true).map(|(byte, _)| byte).collect();
            assert_eq!(state.len_graphemes(), offsets.len());
            offsets.push(s.len());
            for (index, byte) in offsets.into_iter().enumerate() {
                assert_eq!(state.grapheme_byte_idx(index), byte);
            }
        }
    }

    #[test]
    fn long_words_and_composite_clusters_use_logical_columns() {
        let word = "e\u{301}".repeat(4096);
        let text = format!("{word}\t  🇨🇳👩‍💻");
        let second = word.graphemes(true).count() + 3;
        assert_eq!(next_word_boundary_in_line(&text, 0), second);
        assert_eq!(prev_word_boundary_in_line(&text, second), 0);
        assert_eq!(prev_word_boundary_in_line(&text, second + 1), second);
        assert_eq!(word_range_in_line(&text, second), second..second + 2);
        assert_eq!(word_range_in_line(&text, second - 1), second - 3..second);
    }
}
