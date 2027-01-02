//! Fixed simulation clock plus exact author keys. A change in the driving
//! maps is a possible event even if all authored force controls are constant.

use super::*;
use crate::{
    shatter::history::{FractureReplay, Step},
    simulation_clock::SimulationClock,
    EffectFrameContext, EffectFrameExtent,
};

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    pattern: Pattern,
    repeats: u32,
    angle: f32,
    origin: [f32; 2],
    fixed_white: bool,
}

impl Layout {
    fn at(frame: &Frame<'_>) -> Result<Self, EffectGraphBuildError> {
        let layout = Self {
            pattern: Pattern::ALL[frame.choose("pattern")?],
            repeats: frame.count("repeats")?,
            angle: frame.number("orientation")?,
            origin: frame.point("origin")?,
            fixed_white: frame.toggle("fixed_white")?,
        };
        if !layout.origin.into_iter().all(f32::is_finite) {
            return Err(frame.invalid("origin"));
        }
        Ok(layout)
    }

    fn mapping(self) -> [f32; 4] {
        let (s, c) = f64::from(self.angle).rem_euclid(360.).to_radians().sin_cos();
        [
            self.origin[0] / 256.,
            self.origin[1] / 256.,
            c as f32,
            s as f32,
        ]
    }
}

pub(super) fn prepare_replay(
    frame: &Frame<'_>,
    queries: &[PreparedPropertyQuery],
    context: EffectFrameContext,
    grade: &ShatterGrade,
    gradient: bool,
) -> Result<FractureReplay, EffectGraphBuildError> {
    let origin = context.available_range().start;
    let now = frame.time.max(origin);
    let invalid = || frame.invalid("impact history exceeds replay budget");
    let clock = SimulationClock::new(origin, now, 60).map_err(|_| invalid())?;
    if clock.tick() >= MAX_EVENTS as i64 {
        return Err(invalid());
    }
    let mut times = Vec::with_capacity(clock.tick() as usize + 1);
    for i in 0..=clock.tick() {
        times.push(clock.at(i).map_err(|_| invalid())?);
    }
    let mut layout_animated = false;
    for name in
        KEYS.into_iter()
            .chain(["pattern", "repeats", "orientation", "origin", "fixed_white"])
    {
        let id = &frame.ids[name].0;
        let property = frame
            .effect
            .properties
            .iter()
            .map(|(_, p)| p)
            .find(|p| p.descriptor.parameter_id() == id)
            .ok_or_else(|| frame.invalid(name))?;
        let keys = property.keyframe_times();
        layout_animated |= !KEYS.contains(&name) && !keys.is_empty();
        for t in keys {
            if (origin..=now).contains(&t) {
                if times.len() >= MAX_EVENTS * 16 {
                    return Err(invalid());
                }
                times.push(t);
            }
        }
    }
    times.sort_unstable();
    times.dedup();
    if times.len() > MAX_EVENTS || times.len().saturating_mul(grade.tiles().len()) > 1 << 26 {
        return Err(invalid());
    }
    let geometry = context.project_geometry();
    let par = geometry.pixel_aspect_ratio();
    let aspect = (f64::from(geometry.width()) / f64::from(geometry.height())
        * f64::from(par.numerator())
        / f64::from(par.denominator())) as f32;
    if !(1e-6..=1e6).contains(&aspect) {
        return Err(frame.invalid("project geometry"));
    }
    let extent = EffectFrameExtent::new(geometry.width(), geometry.height());
    let baseline = Layout::at(frame)?;
    let mut impacts = Vec::with_capacity(times.len());
    let mut steps = Vec::with_capacity(times.len());
    for time in times {
        let at = Frame { ids: frame.ids, effect: frame.effect, time };
        let layout = if layout_animated {
            Layout::at(&at)?
        } else {
            baseline
        };
        // A custom-map transform moves labels over the same aperture grid.
        // Never attach a previously detached body to a different tessellation.
        if layout.pattern != baseline.pattern
            || layout.repeats != baseline.repeats
            || (!grade.custom()
                && (layout.origin != baseline.origin || layout.angle != baseline.angle))
        {
            return Err(frame.invalid("historical release requires a stable fracture tessellation"));
        }
        let age = now.checked_sub(time).map_err(|_| invalid())?.to_f64();
        impacts.push(sample_impact(frame, queries, time.to_f64(), age)?);
        steps.push(Step {
            time,
            mapping: layout.mapping(),
            fixed_white: layout.fixed_white,
            packet: [[0.; 4]; 4],
        });
    }
    grade
        .pack_replay(&impacts, &mut steps)
        .map_err(|e| frame.invalid(&e.to_string()))?;
    Ok(FractureReplay { origin, now, aspect, extent, gradient, steps })
}
