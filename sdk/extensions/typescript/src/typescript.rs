//! Single-file TypeScript transpilation. Transpilation and execution occur in
//! the same disposable native provider. The author sees original source
//! locations; the host still validates the ordinary MXB1 result.
use crate::{javascript, Batch};
use mondrian_extension_runtime::script::{self, Reply};
use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions};
use oxc_diagnostics::Diagnostics;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_sourcemap::SourceMap;
use oxc_span::SourceType;
use oxc_transformer::{TransformOptions, Transformer};
use std::path::Path;

const SOURCE_FILE: &str = "extension.ts";
const GENERATED_FILE: &str = "extension.js";

fn location(source: &str, offset: u32) -> Option<(usize, usize)> {
    let prefix = source.get(..offset as usize)?;
    let mut line = 1;
    let mut col = 1;
    let mut previous_cr = false;
    for ch in prefix.chars() {
        match ch {
            '\r' => {
                line += 1;
                col = 1;
            }
            '\n' if previous_cr => {}
            '\n' | '\u{2028}' | '\u{2029}' => {
                line += 1;
                col = 1;
            }
            _ => col += ch.len_utf16(),
        }
        previous_cr = ch == '\r';
    }
    Some((line, col))
}

fn rejected(message: &str) -> Reply {
    let mut diagnostic = String::new();
    script::append_text(&mut diagnostic, message);
    if diagnostic.is_empty() {
        diagnostic.push_str("TypeScript rejected the source");
    }
    Reply::Rejected { diagnostic, output: String::new() }
}

fn errors(diagnostics: &Diagnostics, source: &str) -> Reply {
    let mut message = String::new();
    for error in diagnostics.errors() {
        let location = error.labels.first().and_then(|span| location(source, span.offset()));
        let prefix = location.map_or_else(
            || SOURCE_FILE.to_owned(),
            |(line, col)| format!("{SOURCE_FILE}:{line}:{col}"),
        );
        script::append_text(&mut message, &format!("{prefix}: {error}\n"));
        if message.len() == script::MAX_TEXT {
            break;
        }
    }
    rejected(&message)
}

fn remap_stack(diagnostic: &str, map: &SourceMap<'_>) -> String {
    let lookup = map.generate_lookup_table();
    let mut mapped = String::new();
    for line in diagnostic.lines() {
        // The interpreter passes the stack separately from the user message.
        // Unrecognized or unmapped frames retain their generated locations.
        let position = line
            .trim_start()
            .starts_with("at ")
            .then(|| {
                let start = line.rfind(&format!("{GENERATED_FILE}:"))?;
                let tail = &line[start + GENERATED_FILE.len() + 1..];
                let (row, remainder) = tail.split_once(':')?;
                let column_len = remainder.bytes().take_while(u8::is_ascii_digit).count();
                let row: u32 = row.parse().ok()?;
                let col: u32 = remainder[..column_len].parse().ok()?;
                let token = map.lookup_token(&lookup, row.checked_sub(1)?, col.checked_sub(1)?)?;
                token.get_source_id()?;
                Some((
                    start,
                    tail.len() - remainder.len() + column_len,
                    token.get_src_line() + 1,
                    token.get_src_col() + 1,
                ))
            })
            .flatten();
        if let Some((start, consumed, row, col)) = position {
            let end = start + GENERATED_FILE.len() + 1 + consumed;
            script::append_text(
                &mut mapped,
                &format!(
                    "{}{SOURCE_FILE}:{row}:{col}{}",
                    &line[..start],
                    &line[end..]
                ),
            );
        } else {
            script::append_text(&mut mapped, line);
        }
        script::append_text(&mut mapped, "\n");
    }
    mapped
}

pub(super) fn run(frame: Batch, source: &str) -> Result<Reply, Box<dyn std::error::Error>> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::ts().with_script(true)).parse();
    if parsed.diagnostics.has_errors() {
        return Ok(errors(&parsed.diagnostics, source));
    }
    let mut program = parsed.program;
    let semantic = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .with_enum_eval(true)
        .with_excess_capacity(2.0)
        .build(&program);
    if semantic.diagnostics.has_errors() {
        return Ok(errors(&semantic.diagnostics, source));
    }
    let scope = semantic.semantic.into_scoping();
    let source_path = Path::new(SOURCE_FILE);
    let transformed = Transformer::new(&allocator, source_path, &TransformOptions::default())
        .build_with_scoping(scope, &mut program);
    if transformed.diagnostics.has_errors() {
        return Ok(errors(&transformed.diagnostics, source));
    }
    let generated = Codegen::new()
        .with_options(CodegenOptions {
            source_map_path: Some(source_path.to_path_buf()),
            ..CodegenOptions::default()
        })
        .build(&program);
    if generated.code.trim().is_empty() {
        return Ok(rejected("define transform(clips)"));
    }
    if generated.code.len() > javascript::MAX_EXEC_SOURCE {
        return Ok(rejected(
            "TypeScript output exceeds the JavaScript execution limit",
        ));
    }
    javascript::run(frame, &generated.code, |stack| {
        generated
            .map
            .as_ref()
            .map_or_else(|| stack.to_owned(), |map| remap_stack(stack, map))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame() -> Batch {
        let values = [0.0f32, 0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 0.0];
        let bytes = values.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<_>>();
        Batch::read(&mut Cursor::new(bytes), 1, 2, 2).unwrap()
    }

    #[test]
    fn typed_transform_uses_the_shared_javascript_execution() {
        let source = "interface Clip { scale: [number, number] }\nenum Factor { Half = 2 }\nfunction transform(clips: Clip[]) { return clips.map(c => ({scale:c.scale.map(v => v / Factor.Half)})); }";
        let Reply::Completed { values, .. } = run(frame(), source).unwrap() else {
            panic!("TypeScript rejected");
        };
        assert_eq!(values, vec![0., 0., 1., 2., 0., 0., 0., 0.]);
    }

    #[test]
    fn typed_exact_time_uses_integer_pairs() {
        let rows = [
            [0., 0., 6., 8., 0., 0., 0., 0.],
            [0., 0., 2., 4., 0., 0., 0., 0.],
        ];
        let mut wire = rows.into_iter().flatten().flat_map(f32::to_le_bytes).collect::<Vec<_>>();
        let first = [9_007_199_254_740_993_i64, 1, 0, 0, 0, 0];
        let second = [9_007_199_254_740_992_i64, 1, 0, 0, 0, 0];
        wire.extend(first.into_iter().chain(second).flat_map(i64::to_le_bytes));
        let frame = Batch::read(&mut Cursor::new(wire), 2, 2 | 32, 2).unwrap();
        let source = "type Time = { numerator: string; denominator: string }; interface Clip { scale: number[]; timeline_start: Time }\nfunction transform(clips: Clip[]) { const first = clips.reduce((a,b)=>BigInt(a.timeline_start.numerator)*BigInt(b.timeline_start.denominator) < BigInt(b.timeline_start.numerator)*BigInt(a.timeline_start.denominator) ? a : b); return clips.map(()=>({scale:first.scale})); }";
        let Reply::Completed { values, .. } = run(frame, source).unwrap() else {
            panic!("typed time rejected")
        };
        assert_eq!(
            values,
            vec![0., 0., 2., 4., 0., 0., 0., 0., 0., 0., 2., 4., 0., 0., 0., 0.]
        );
    }

    #[test]
    fn diagnostics_use_the_original_source_locations() {
        let Reply::Rejected { diagnostic, .. } = run(
            frame(),
            "interface Clip {}\nconst invalid: = 1;\nfunction transform() {}",
        )
        .unwrap() else {
            panic!("invalid TypeScript accepted")
        };
        assert!(diagnostic.contains("extension.ts:2:"), "{diagnostic}");
        let source = "interface Clip { scale: [number, number] }\n\nfunction fail(): never {\n    throw new Error('source map fixture');\n}\nfunction transform(clips: Clip[]) { return clips.map(() => fail()); }";
        let Reply::Rejected { diagnostic, .. } = run(frame(), source).unwrap() else {
            panic!("runtime trap accepted")
        };
        assert!(
            diagnostic.contains("extension.ts:4:") && diagnostic.contains("source map fixture"),
            "{diagnostic}"
        );
        assert_eq!(
            location("a\r\n中文😀\rZ", "a\r\n中文😀".len() as u32),
            Some((2, 5))
        );
    }
}
