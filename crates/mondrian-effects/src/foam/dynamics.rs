//! Integrate in display space, at a fixed 30 simulation units per second.
//! A contact reads the previous velocities of *both* particles before any
//! impulse is applied. The pair order therefore survives arbitrary seeks.
use super::*;
use crate::simulation_clock::SimulationClock;
use mondrian_core::TimelineTimeError;
use std::sync::Arc;

const HZ: u32 = 60;
// Limit clock queries even for an animated zero-rate source. Work is also
// charged from the origin, so a warm seek cannot bypass the cold-path limit.
const MAX_TICKS: i64 = HZ as i64 * 60 * 60 * 2;
const MAX_BUBBLES: usize = 8192;
const WORK_LIMIT: u64 = 96_000_000;

#[derive(Clone, Copy)]
struct Bubble {
    p: Vec2,
    v: Vec2,
    key: u32,
    age: f32,
    life: f32,
    mature_radius: f32,
    radius: f32,
    pressure: f32,
}

#[derive(Default, Clone)]
pub(crate) struct Checkpoint {
    live: Vec<Bubble>,
    phase: f64,
    serial: u32,
    work: u64,
}

#[derive(Default)]
struct Contacts {
    cells: Vec<([i32; 2], usize)>,
    delta: Vec<Vec2>,
}

fn random(mut key: u32) -> f32 {
    key ^= key >> 16;
    key = key.wrapping_mul(0x7feb352d);
    key ^= key >> 15;
    key = key.wrapping_mul(0x846ca68b);
    key ^= key >> 16;
    (key >> 8) as f32 * (2. / 16_777_216.) - 1.
}
fn unit(deg: f32) -> Vec2 {
    Vec2::from_angle(deg.rem_euclid(360.).to_radians())
}

impl Checkpoint {
    fn charge(&mut self, count: usize) -> Result<(), FoamError> {
        self.work += count as u64;
        if self.work > WORK_LIMIT {
            return Err(FoamError::Budget);
        }
        Ok(())
    }

    fn spawn(
        &mut self,
        settings: &Controls,
        env: Environment,
        frames: f64,
    ) -> Result<(), FoamError> {
        self.phase += f64::from(settings.rate) * frames;
        let count = self.phase.floor() as usize;
        self.phase -= count as f64;
        if settings.life == 0. || count == 0 {
            return Ok(());
        }
        if self.live.len() + count > MAX_BUBBLES {
            return Err(FoamError::Budget);
        }
        self.live.try_reserve(count).map_err(|_| FoamError::Allocation)?;
        let (bounds, scale) = env.dimensions();
        let rotation = unit(settings.producer_angle);
        let mut center = settings.position * scale - bounds * 0.5;
        let mut axes = Vec2::new(settings.producer_x, settings.producer_y) * bounds;
        if !settings.scale_producer {
            center /= settings.zoom;
            axes /= settings.zoom;
        }
        let v = unit(settings.direction) * settings.speed;
        for _ in 0..count {
            self.serial = self.serial.wrapping_add(1);
            let key = self.serial.wrapping_mul(0x9e3779b9) ^ settings.seed.to_bits();
            let offset = Vec2::from_angle(random(key) * std::f32::consts::PI)
                * ((random(key ^ 1) * 0.5 + 0.5).sqrt())
                * axes;
            let p = center + rotation.rotate(offset);
            if !p.is_finite() || p.abs().max_element() > 1e7 {
                return Err(FoamError::Budget);
            }
            let radius =
                8. * settings.size * (random(key ^ 2) * settings.variation).exp2().clamp(0.1, 3.);
            self.live.push(Bubble {
                p,
                v,
                key,
                age: 0.,
                life: settings.life,
                mature_radius: radius,
                radius: radius * 0.1,
                pressure: 0.,
            });
        }
        Ok(())
    }

    fn step(
        &mut self,
        env: Environment,
        c: &Controls,
        dt: f64,
        tick: i64,
        contacts: &mut Contacts,
        field: Option<&history::Field<'_>>,
    ) -> Result<(), FoamError> {
        self.charge(self.live.len())?;
        self.spawn(c, env, dt)?;
        let dt = dt as f32;
        let wind = unit(c.wind_angle) * c.wind;
        let drag = 1. / (1. + dt * (0.025 + c.viscosity * 0.1));
        for b in &mut self.live {
            b.age += dt;
            let progress = (b.age * c.growth).min(1.);
            b.radius = b.mature_radius * (0.1 + 0.9 * progress * (2. - progress));
            let key =
                b.key ^ (tick as u32).wrapping_mul(0xfa3bc651) ^ c.seed.to_bits().rotate_left(6);
            let noise = Vec2::new(random(key ^ 10), random(key ^ 11)) * c.turbulence;
            let lift = Vec2::new(0., -0.05 * (b.radius + 1.).sqrt());
            let mut acceleration = 0.09 * wind + lift + noise * 0.2;
            if let Some(field) = field {
                acceleration += field.acceleration(b.p);
            }
            b.v = (b.v + dt * acceleration) * drag;
            b.pressure *= 1. / (1. + dt * 0.1);
        }
        self.live.retain(|b| b.age < b.life);
        if self.live.len() > 1 {
            contacts.resolve(self, c, dt)?;
        }
        for b in &mut self.live {
            b.p += dt * b.v.clamp_length_max(40.);
            if !b.p.is_finite() {
                return Err(FoamError::Budget);
            }
        }
        self.live.retain(|b| b.pressure <= 0.25 + c.strength);
        Ok(())
    }

    fn project(
        &self,
        env: Environment,
        c: &Controls,
        appearance: Appearance,
        luminance: [f32; 3],
    ) -> Result<FoamGrade, FoamError> {
        let (domain, _) = env.dimensions();
        let mut discs = Vec::new();
        discs.try_reserve_exact(self.live.len()).map_err(|_| FoamError::Allocation)?;
        for b in &self.live {
            let angle = random(b.key ^ 3) * std::f32::consts::PI;
            let drift = Vec2::from_angle(angle + b.age * 0.31) * b.radius * c.wobble;
            let orientation = match appearance.orientation {
                Orientation::Fixed => Vec2::X,
                Orientation::Random => Vec2::from_angle(angle),
                Orientation::Velocity => b.v.try_normalize().unwrap_or(Vec2::X),
            };
            let fade = ((b.life - b.age) / b.life * 10.).min(1.);
            let radius = b.radius * c.zoom * c.composite_size * (1. + 0.2 * (1. - fade));
            discs.push(Disc {
                center: (b.p + drift) * c.zoom,
                radius,
                orientation,
                opacity: fade,
            });
        }
        Ok(FoamGrade {
            discs: discs.into_boxed_slice(),
            domain,
            appearance,
            reflection: c.reflection,
            reflection_mix: c.reflection_mix,
            flow_contrast: c.contrast,
            history: history::FlowHistory::Procedural,
            luminance,
        })
    }
}

impl Contacts {
    fn resolve(&mut self, s: &mut Checkpoint, c: &Controls, dt: f32) -> Result<(), FoamError> {
        let n = s.live.len();
        self.cells.clear();
        self.delta.clear();
        self.cells.try_reserve(n).map_err(|_| FoamError::Allocation)?;
        self.delta.try_reserve(n).map_err(|_| FoamError::Allocation)?;
        self.delta.resize(n, Vec2::ZERO);
        // Interaction reach is at most 1.25 diameters. A cell plus four
        // forward neighbors enumerates each unordered pair exactly once.
        let cell = 2.5 * s.live.iter().map(|b| b.radius).fold(0.5, f32::max);
        self.cells.extend(
            s.live
                .iter()
                .enumerate()
                .map(|(i, b)| ((b.p / cell).floor().as_ivec2().to_array(), i)),
        );
        self.cells.sort_unstable();
        let mut start = 0;
        while start < n {
            let ([x, y], _) = self.cells[start];
            let end = start + self.cells[start..].partition_point(|(cell, _)| *cell == [x, y]);
            for neighbor in [
                [x, y],
                [x, y + 1],
                [x + 1, y - 1],
                [x + 1, y],
                [x + 1, y + 1],
            ] {
                let same = neighbor == [x, y];
                let first = if same {
                    start
                } else {
                    end + self.cells[end..].partition_point(|(cell, _)| *cell < neighbor)
                };
                let last = if same {
                    end
                } else {
                    first + self.cells[first..].partition_point(|(cell, _)| *cell == neighbor)
                };
                if first == last {
                    continue;
                }
                for a in start..end {
                    let i = self.cells[a].1;
                    let offset = if same { a + 1 } else { first };
                    s.charge(last - offset)?;
                    for &(_, j) in &self.cells[offset..last] {
                        let l = s.live[i];
                        let r = s.live[j];
                        let diff = r.p - l.p;
                        let radius = l.radius + r.radius;
                        let d2 = diff.length_squared();
                        if d2 >= 1.5625 * radius * radius {
                            continue;
                        }
                        let d = d2.sqrt();
                        let normal = if d > 1e-6 {
                            diff / d
                        } else {
                            Vec2::from_angle(random(l.key ^ r.key) * std::f32::consts::PI)
                        };
                        let overlap = (radius - d) / radius;
                        let approach = (l.v - r.v).dot(normal).max(0.);
                        let compression = overlap.max(0.);
                        let attraction = (1. - 4. * overlap.abs()).max(0.) * c.stickiness * 0.06;
                        let rebound = (approach * c.bounce * 0.2).min(5.) * compression;
                        let impulse =
                            dt * (c.repulsion * compression * 1.8 + rebound - attraction) * normal;
                        self.delta[i] -= impulse;
                        self.delta[j] += impulse;
                        let stress = dt * compression * compression * (0.12 + approach * 0.1);
                        s.live[i].pressure += stress;
                        s.live[j].pressure += stress;
                    }
                }
            }
            start = end;
        }
        for (b, delta) in s.live.iter_mut().zip(&self.delta) {
            b.v = (b.v + *delta).clamp_length_max(40.)
        }
        Ok(())
    }
}

/// One complete simulation tick is cacheable. A shutter between ticks
/// projects from a private copy, never from a published fractional state.
pub(super) struct Completed {
    tick: i64,
    state: Arc<Checkpoint>,
}

impl Completed {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Checkpoint>() + self.state.live.capacity() * size_of::<Bubble>()
    }

    pub(super) fn publish<K: Eq>(self, bank: &CheckpointBank<K, Checkpoint>, key: K) {
        let bytes = self.bytes();
        bank.publish(key, self.tick, self.state, bytes);
    }
}

pub(super) struct Simulation {
    pub env: Environment,
    pub now: TimelineTime,
    pub appearance: Appearance,
    pub luminance: [f32; 3],
}

pub(super) trait Driver<E> {
    fn field(&mut self, time: TimelineTime, c: &Controls) -> Result<Option<history::Field<'_>>, E>;
}
struct Procedural;
impl<E> Driver<E> for Procedural {
    fn field(&mut self, _: TimelineTime, _: &Controls) -> Result<Option<history::Field<'_>>, E> {
        Ok(None)
    }
}

impl Simulation {
    /// Include a mutable state, a fractional copy, contact work lists and
    /// the projected discs. The author rate is bounded even when animated.
    pub(super) fn workspace(&self) -> Result<usize, TimelineTimeError> {
        let tick = SimulationClock::new(self.env.origin, self.now, HZ)?.tick();
        // One initial emission plus at most one partial tick.
        let count = ((tick.min(MAX_TICKS) as usize + 3) * 50).min(MAX_BUBBLES);
        Ok(size_of::<[Checkpoint; 2]>()
            + size_of::<Contacts>()
            + size_of::<FoamGrade>()
            + count
                * (4 * size_of::<Bubble>()
                    + 2 * (size_of::<([i32; 2], usize)>() + size_of::<Vec2>())
                    + size_of::<Disc>()))
    }

    pub(super) fn integrate<E: From<FoamError> + From<TimelineTimeError>>(
        &self,
        restore: impl FnOnce(i64) -> Option<(i64, Arc<Checkpoint>)>,
        sample: impl Fn(TimelineTime) -> Result<Controls, E>,
        driver: &mut impl Driver<E>,
    ) -> Result<(FoamGrade, Option<Completed>), E> {
        let env = self.env;
        let clock = SimulationClock::new(env.origin, self.now, HZ)?;
        if clock.tick() > MAX_TICKS {
            return Err(FoamError::Budget.into());
        }
        let steps = match self.appearance.quality {
            Quality::Standard => 1,
            Quality::Fine => 2,
            Quality::Ultra => 4,
        };
        let (start, mut state) = if let Some(saved) = restore(clock.tick()) {
            saved
        } else {
            let mut initial = Checkpoint::default();
            initial.spawn(&sample(env.origin)?, env, 1.)?;
            (0, Arc::new(initial))
        };
        let mut contacts = Contacts::default();
        let mut advance = |state: &mut Checkpoint, tick: i64, fraction: f64| -> Result<(), E> {
            let time = clock.at(tick)?;
            let c = sample(time)?;
            // Read one picture at the clock edge. Quality substeps resample
            // that picture at each bubble's moving position.
            let field = driver.field(time, &c)?;
            let mut left = fraction * f64::from(steps);
            for _ in 0..steps {
                if left <= 0. {
                    break;
                }
                state.step(
                    env,
                    &c,
                    0.5 * left.min(1.) / f64::from(steps),
                    tick,
                    &mut contacts,
                    field.as_ref(),
                )?;
                left -= 1.;
            }
            Ok(())
        };
        if start < clock.tick() {
            let state = Arc::make_mut(&mut state);
            for tick in start..clock.tick() {
                advance(state, tick, 1.)?;
            }
        }
        let current = sample(self.now.max(env.origin))?;
        let grade = if clock.fraction() > 0. {
            let mut copy = (*state).clone();
            advance(&mut copy, clock.tick(), clock.fraction())?;
            copy.project(env, &current, self.appearance, self.luminance)?
        } else {
            state.project(env, &current, self.appearance, self.luminance)?
        };
        Ok((
            grade,
            (start < clock.tick()).then_some(Completed { tick: clock.tick(), state }),
        ))
    }
}

pub(crate) fn simulate<E: From<FoamError> + From<TimelineTimeError>>(
    bank: &Cache,
    env: Environment,
    now: TimelineTime,
    appearance: Appearance,
    luminance: [f32; 3],
    sample: impl Fn(TimelineTime) -> Result<Controls, E>,
) -> Result<FoamGrade, E> {
    let simulation = Simulation { env, now, appearance, luminance };
    let (grade, snapshot) =
        simulation.integrate(|tick| bank.restore(&env, tick), sample, &mut Procedural)?;
    if let Some(snapshot) = snapshot {
        snapshot.publish(bank, env);
    }
    Ok(grade)
}
