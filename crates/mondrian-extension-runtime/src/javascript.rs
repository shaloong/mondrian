//! QuickJS runs only inside a disposable confined worker. The source
//! receives a copied, declared selection and returns write proposals.
use crate::Batch;
use mondrian_extension_runtime::{
    batch,
    script::{self, Reply},
};
use rquickjs::{context::EvalOptions, CaughtError, Context, Ctx, Function, Runtime, Value};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

const HEAP_LIMIT: usize = 16 * 1024 * 1024;
const STACK_LIMIT: usize = 256 * 1024;
const EXECUTION_LIMIT: Duration = Duration::from_secs(1);
const MAX_PROPOSAL: usize = 32 * 1024;

pub(super) const MAX_EXEC_SOURCE: usize = 256 * 1024;

pub(super) fn run(
    frame: Batch,
    source: &str,
    map_stack: impl FnOnce(&str) -> String,
) -> Result<Reply, Box<dyn std::error::Error>> {
    if source.len() > MAX_EXEC_SOURCE || source.trim().is_empty() || source.contains('\0') {
        return Err("invalid JavaScript source".into());
    }
    let input = serde_json::to_vec(&selection(&frame)?)?;
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(HEAP_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    let deadline = Instant::now() + EXECUTION_LIMIT;
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)?;
    let output = Rc::new(RefCell::new(String::new()));
    let capture = Rc::clone(&output);
    let result = context.with(|ctx| {
        let json = execute(&ctx, source, input, capture)
            .map_err(|error| diagnostic(CaughtError::from_error(&ctx, error), map_stack))?;
        let json = json.ok_or("transform must return a selection array")?;
        let text = json.to_string().map_err(|error| error.to_string())?;
        if text.len() > MAX_PROPOSAL {
            return Err("script proposal exceeds the output limit".into());
        }
        decode(&text, frame.rows, frame.writes)
    });
    let result = if runtime.is_job_pending() {
        Err("script must finish synchronously".into())
    } else {
        result
    };
    drop(context);
    let output = output.take();
    let reply = match result {
        Ok(values) => Reply::Completed { values, output },
        Err(error) => {
            let mut diagnostic = String::new();
            script::append_text(&mut diagnostic, &error);
            if diagnostic.is_empty() {
                diagnostic.push_str("JavaScript execution failed");
            }
            Reply::Rejected { diagnostic, output }
        }
    };
    Ok(reply)
}

fn diagnostic(error: CaughtError<'_>, map_stack: impl FnOnce(&str) -> String) -> String {
    let CaughtError::Exception(exception) = error else {
        return error.to_string();
    };
    let mut text = "Error:".to_owned();
    if let Some(message) = exception.message() {
        script::append_text(&mut text, " ");
        script::append_text(&mut text, &message);
    }
    if let Some(stack) = exception.stack() {
        let mut bounded = String::new();
        script::append_text(&mut bounded, &stack);
        script::append_text(&mut text, "\n");
        script::append_text(&mut text, &map_stack(&bounded));
    }
    text
}

fn execute<'js>(
    ctx: &Ctx<'js>,
    source: &str,
    input: Vec<u8>,
    output: Rc<RefCell<String>>,
) -> rquickjs::Result<Option<rquickjs::String<'js>>> {
    let print = Function::new(ctx.clone(), move |message: String| {
        let mut log = output.borrow_mut();
        script::append_text(&mut log, &message);
        script::append_text(&mut log, "\n");
    })?;
    ctx.globals().set("print", print)?;
    ctx.eval::<(), _>(
        "globalThis.console=Object.freeze({log:(...args)=>print(args.map(String).join(' '))});",
    )?;
    let mut options = EvalOptions::default();
    options.strict = true;
    options.filename = Some("extension.js".into());
    ctx.eval_with_options::<(), _>(source, options)?;
    let transform: Function = ctx.globals().get("transform")?;
    let selection = ctx.json_parse(input)?;
    let result: Value = transform.call((selection,))?;
    ctx.json_stringify(result)
}

fn selection(frame: &Batch) -> Result<Vec<Json>, Box<dyn std::error::Error>> {
    let visual_size = usize::from(frame.rows) * batch::WIDTH * 4;
    let (visual, timing) = frame.values.split_at(visual_size);
    let mut clips = Vec::with_capacity(frame.rows.into());
    for (i, bytes) in visual.as_chunks::<{ batch::WIDTH * 4 }>().0.iter().enumerate() {
        let lanes = bytes.as_chunks::<4>().0;
        let values = std::array::from_fn(|j| f32::from_le_bytes(lanes[j]));
        let mut clip = batch::Clip::checked(values, frame.reads & batch::ALL)
            .ok_or("invalid selection row")?;
        if frame.reads & batch::TIMES != 0 {
            let row = timing
                .as_chunks::<{ batch::TIME_WORDS * 8 }>()
                .0
                .get(i)
                .ok_or("missing timing row")?;
            let pairs = row.as_chunks::<8>().0;
            let words = std::array::from_fn(|j| i64::from_le_bytes(pairs[j]));
            clip.timing = batch::Timing::checked(words, frame.reads & batch::TIMES)
                .ok_or("invalid timing row")?;
        }
        clips.push(encode(clip));
    }
    Ok(clips)
}

fn encode(clip: batch::Clip) -> Json {
    let mut row = Map::new();
    let mut field = |key, value: Option<Json>| {
        if let Some(value) = value {
            row.insert(key, value);
        }
    };
    field(
        "position".into(),
        clip.position.map(|v| serde_json::json!(v)),
    );
    field("scale".into(), clip.scale.map(|v| serde_json::json!(v)));
    field("anchor".into(), clip.anchor.map(|v| serde_json::json!(v)));
    field(
        "rotation_degrees".into(),
        clip.rotation_degrees.map(|v| serde_json::json!(v)),
    );
    field("opacity".into(), clip.opacity.map(|v| serde_json::json!(v)));
    for (key, value) in [
        ("timeline_start", clip.timing.timeline_start),
        ("timeline_end", clip.timing.timeline_end),
        ("duration", clip.timing.duration),
    ] {
        field(
            key.into(),
            value.map(|t| {
                serde_json::json!({
                    "numerator":t.numerator().to_string(),
                    "denominator":t.denominator().to_string(),
                })
            }),
        );
    }
    Json::Object(row)
}

fn take<T: DeserializeOwned>(
    row: &mut Map<String, Json>,
    key: &str,
    expected: bool,
) -> Result<Option<T>, String> {
    if !expected {
        return Ok(None);
    }
    let value = row.remove(key).ok_or_else(|| format!("missing write field {key}"))?;
    serde_json::from_value(value)
        .map(Some)
        .map_err(|_| format!("invalid write field {key}"))
}

fn decode(text: &str, rows: u8, writes: u8) -> Result<Vec<f32>, String> {
    let result: Vec<Map<String, Json>> = serde_json::from_str(text)
        .map_err(|_| "transform must return an array of write objects")?;
    if result.len() != usize::from(rows) {
        return Err("one write row is required per selection row".into());
    }
    let mut values = Vec::with_capacity(usize::from(rows) * batch::WIDTH);
    for mut row in result {
        let clip = batch::Clip {
            position: take(&mut row, "position", writes & batch::POSITION != 0)?,
            scale: take(&mut row, "scale", writes & batch::SCALE != 0)?,
            anchor: take(&mut row, "anchor", writes & batch::ANCHOR != 0)?,
            rotation_degrees: take(&mut row, "rotation_degrees", writes & batch::ROTATION != 0)?,
            opacity: take(&mut row, "opacity", writes & batch::OPACITY != 0)?,
            ..Default::default()
        };
        let packed = clip.pack();
        if !row.is_empty() || batch::Clip::checked(packed, writes).is_none() {
            return Err("undeclared or non-finite write field".into());
        }
        values.extend(packed);
    }
    Ok(values)
}
