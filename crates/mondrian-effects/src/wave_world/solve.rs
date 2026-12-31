//! Staggered velocity and surface elevation in normalized author space.
use super::WaveError;
use crate::simulation_clock::{CheckpointBank, SimulationClock};
use mondrian_core::TimelineTime;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Basin {
    pub origin: TimelineTime,
    pub dimensions: [u32; 2],
    pub side: usize,
    pub preroll: i64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Driver {
    pub line: bool,
    pub center: [f32; 2],
    pub scale: [f32; 2],
    pub angle: f32,
    pub amplitude: f32,
    pub frequency: f32,
    pub phase: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Forces {
    pub speed: f32,
    pub damping: f32,
    pub absorbing: u8,
    pub drivers: [Driver; 2],
}

pub(crate) const HZ: u32 = 120;
const MAX_UPDATES: u64 = 128 * 1024 * 1024;
const MAX_TICKS: i64 = 120 * 3600;

#[derive(Debug, Clone)]
struct State {
    height: Vec<f32>,
    velocity: Vec<f32>,
    cycles: [f64; 2],
}

#[derive(Debug)]
pub(crate) struct SurfaceModel {
    checkpoints: CheckpointBank<Basin, State>,
}

impl SurfaceModel {
    pub fn new() -> Self {
        Self { checkpoints: CheckpointBank::new(2 * 1024 * 1024) }
    }
    pub fn retained_bytes(&self) -> usize {
        self.checkpoints.capacity_bytes()
    }

    pub fn surface(
        &self,
        basin: Basin,
        now: TimelineTime,
        mut forces: impl FnMut(TimelineTime) -> Result<Forces, WaveError>,
    ) -> Result<Vec<f32>, WaveError> {
        let clock = SimulationClock::new(basin.origin, now, HZ)?;
        let target = clock.tick();
        let count = target
            .checked_add(basin.preroll)
            .and_then(|n| n.checked_add(i64::from(clock.fraction() > 0.)))
            .ok_or(WaveError::Budget)?;
        if !(2..=1000).contains(&basin.side)
            || !(0..=MAX_TICKS).contains(&count)
            || basin.preroll < 0
            || count as u64 * (basin.side * basin.side) as u64 > MAX_UPDATES
        {
            return Err(WaveError::Budget);
        }
        let first = forces(basin.origin)?;
        let (mut tick, mut state) = self.checkpoints.restore(&basin, target).map_or_else(
            || {
                let n = basin.side * basin.side;
                (
                    -basin.preroll,
                    State {
                        height: vec![0.; n],
                        velocity: vec![0.; n],
                        cycles: first.drivers.map(|d| {
                            -basin.preroll as f64 * f64::from(d.frequency) / f64::from(HZ)
                        }),
                    },
                )
            },
            |(at, s)| (at, (*s).clone()),
        );
        while tick < target {
            let control = if tick <= 0 {
                first
            } else {
                forces(clock.at(tick)?)?
            };
            state.advance(basin.side, control);
            tick += 1;
        }
        if !state.height.iter().chain(&state.velocity).all(|v| v.is_finite()) {
            return Err(WaveError::Unstable);
        }
        let mut result = state.height.clone();
        let bytes = size_of::<State>() + 2 * size_of_val(state.height.as_slice());
        let state = Arc::new(state);
        if clock.fraction() > 0. {
            let mut next = (*state).clone();
            next.advance(basin.side, forces(clock.at(tick)?)?);
            for (h, b) in result.iter_mut().zip(next.height) {
                *h += (b - *h) * clock.fraction() as f32;
                if !h.is_finite() {
                    return Err(WaveError::Unstable);
                }
            }
        }
        self.checkpoints.publish(basin, tick, state, bytes);
        Ok(result)
    }
}

impl State {
    fn advance(&mut self, n: usize, forces: Forces) {
        // CFL <= 0.5 on a five-point stencil (limit 1/sqrt(2)).
        let courant = forces.speed * 0.05;
        let loss = 1. - forces.damping;
        for y in 0..n {
            for x in 0..n {
                let i = y * n + x;
                let h = &self.height;
                let neighbors = h[y * n + x.saturating_sub(1)]
                    + h[y * n + (x + 1).min(n - 1)]
                    + h[y.saturating_sub(1) * n + x]
                    + h[(y + 1).min(n - 1) * n + x];
                let edge = (u8::from(x == 0)
                    | (u8::from(x == n - 1) << 1)
                    | (u8::from(y == 0) << 2)
                    | (u8::from(y == n - 1) << 3))
                    & forces.absorbing;
                let v = self.velocity[i] + courant * (neighbors - 4. * h[i]);
                self.velocity[i] = if edge != 0 {
                    v * loss * (1. - courant)
                } else {
                    v * loss
                };
            }
        }
        for (driver, cycle) in forces.drivers.into_iter().zip(&mut self.cycles) {
            *cycle = (*cycle + f64::from(driver.frequency) / f64::from(HZ)).rem_euclid(1.);
            if driver.amplitude > 0. {
                driver.excite(n, *cycle, &mut self.velocity);
            }
        }
        for (h, v) in self.height.iter_mut().zip(&self.velocity) {
            *h += courant * *v;
        }
    }
}

impl Driver {
    fn excite(self, n: usize, cycle: f64, velocity: &mut [f32]) {
        let (s, c) = self.angle.to_radians().sin_cos();
        let gain = self.amplitude
            * ((cycle + f64::from(self.phase) / 360.) * std::f64::consts::TAU).sin() as f32
            / HZ as f32;
        let [rx, ry] = self.scale.map(|a| (a * n as f32 * 0.5).max(0.7));
        let [cx, cy] = self.center.map(|a| a * n as f32 - 0.5);
        let radius = 4. * rx.max(ry);
        let bounds =
            |a: f32| ((a - radius).floor() as usize).min(n)..((a + radius).ceil() as usize).min(n);
        for y in bounds(cy) {
            for x in bounds(cx) {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let u = (dx * c + dy * s) / rx;
                let axis = (dy * c - dx * s).abs();
                let v = if self.line {
                    (axis - ry).max(0.) / rx
                } else {
                    axis / ry
                };
                let d = u * u + v * v;
                if d < 9. {
                    velocity[y * n + x] += gain * (-d).exp();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basin() -> Basin {
        Basin {
            origin: TimelineTime::ZERO,
            dimensions: [256, 256],
            side: 41,
            preroll: 11,
        }
    }
    fn control(at: TimelineTime) -> Result<Forces, WaveError> {
        let d = Driver {
            line: false,
            center: [0.5; 2],
            scale: [0.1; 2],
            angle: 0.,
            amplitude: 0.5,
            frequency: 1. + at.to_f64() as f32,
            phase: 0.,
        };
        Ok(Forces {
            speed: 10.,
            damping: 0.01,
            absorbing: 0,
            drivers: [d, Driver { amplitude: 0., ..d }],
        })
    }

    #[test]
    fn surface_seeking_and_fractional_shutter_do_not_change_future_checkpoints() {
        let model = SurfaceModel::new();
        assert_eq!(model.retained_bytes(), 2 * 1024 * 1024);
        for n in [20, 41, 119, 239, 109, 104, 240] {
            let at = TimelineTime::new(n, 240).unwrap();
            let actual = model.surface(basin(), at, control).unwrap();
            assert_eq!(
                actual,
                SurfaceModel::new().surface(basin(), at, control).unwrap()
            );
            assert!(actual.iter().any(|h| h.abs() > 1.0e-4));
            assert!(actual.iter().all(|h| h.is_finite()));
        }
    }

    #[test]
    fn a_partial_failed_solve_cannot_publish_or_bypass_the_cold_work_limit() {
        let model = SurfaceModel::new();
        let fail = |at| {
            if at > TimelineTime::ZERO {
                Err(WaveError::Budget)
            } else {
                control(at)
            }
        };
        assert!(model.surface(basin(), TimelineTime::ONE, fail).is_err());
        assert!(model.checkpoints.restore(&basin(), 120).is_none());
        assert!(model
            .surface(Basin { side: 1000, ..basin() }, TimelineTime::ONE, control)
            .is_ok());
        assert!(model
            .surface(
                Basin { side: 1000, ..basin() },
                TimelineTime::new(2, 1).unwrap(),
                control
            )
            .is_err());
    }
}
