//! Map public fields to the fixed batch ABI. Never pass object identity or
//! undeclared properties across the process boundary.
use super::super::query::{Query, Timing};
use super::{Components, Field, Proposal, Request, Setting};
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::{
    batch::{self, Clip, WIDTH},
    Layout,
};

fn bit(field: Field) -> u8 {
    match field {
        Field::Position => batch::POSITION,
        Field::Scale => batch::SCALE,
        Field::Anchor => batch::ANCHOR,
        Field::RotationDegrees => batch::ROTATION,
        Field::Opacity => batch::OPACITY,
    }
}

fn write_mask(request: &Request) -> u8 {
    request.writes.iter().fold(0, |mask, w| mask | bit(w.field()))
}

pub(super) fn read_time(
    row: &mut batch::Timing,
    field: Timing,
    clip: &mondrian_timeline::Clip,
) -> Result<()> {
    let value = field.value(clip).context("invalid clip time")?;
    let time =
        batch::Time::new(value.numerator(), value.denominator()).context("invalid time base")?;
    match field {
        Timing::TimelineStart => row.timeline_start = Some(time),
        Timing::TimelineEnd => row.timeline_end = Some(time),
        Timing::Duration => row.duration = Some(time),
    }
    Ok(())
}

pub(super) fn encode(request: &Request, reads: &[Query]) -> Result<Components> {
    let reads = reads.iter().fold(0, |mask, field| {
        mask | match *field {
            Query::Transform(field) => bit(field),
            Query::Timing(Timing::TimelineStart) => batch::START,
            Query::Timing(Timing::TimelineEnd) => batch::END,
            Query::Timing(Timing::Duration) => batch::DURATION,
        }
    });
    let mut timing = if reads & batch::TIMES != 0 {
        Vec::with_capacity(request.selections.len())
    } else {
        Vec::new()
    };
    let mut values = Vec::with_capacity(request.selections.len() * WIDTH);
    for input in &request.selections {
        let mut clip = Clip { timing: input.timing, ..Default::default() };
        for setting in &input.values {
            match *setting {
                Setting::Position(value) => clip.position = Some(value),
                Setting::Scale(value) => clip.scale = Some(value),
                Setting::Anchor(value) => clip.anchor = Some(value),
                Setting::RotationDegrees(value) => clip.rotation_degrees = Some(value),
                Setting::Opacity(value) => clip.opacity = Some(value),
            }
        }
        ensure!(clip.mask() == reads, "unexpected batch input");
        values.extend(clip.pack());
        if reads & batch::TIMES != 0 {
            timing.push(input.timing);
        }
    }
    Ok(Components {
        layout: Layout::BatchV1 { reads, writes: write_mask(request) },
        values,
        timing,
    })
}

pub(super) fn decode(request: &Request, values: &[f32]) -> Result<Vec<Proposal>> {
    let (rows, tail) = values.as_chunks::<WIDTH>();
    ensure!(
        tail.is_empty() && rows.len() == request.selections.len(),
        "invalid batch response"
    );
    let mask = write_mask(request);
    let mut proposals = Vec::with_capacity(rows.len());
    for row in rows {
        let clip = Clip::checked(*row, mask).context("invalid or undeclared batch output")?;
        let mut writes = Vec::with_capacity(request.writes.len());
        for rule in &request.writes {
            let setting = match rule.field() {
                Field::Position => clip.position.map(Setting::Position),
                Field::Scale => clip.scale.map(Setting::Scale),
                Field::Anchor => clip.anchor.map(Setting::Anchor),
                Field::RotationDegrees => clip.rotation_degrees.map(Setting::RotationDegrees),
                Field::Opacity => clip.opacity.map(Setting::Opacity),
            }
            .context("missing batch output")?;
            ensure!(setting.valid(), "invalid batch output");
            writes.push(setting);
        }
        proposals.push(Proposal { api: 1, writes });
    }
    Ok(proposals)
}
