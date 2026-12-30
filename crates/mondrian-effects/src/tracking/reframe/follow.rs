//! Join adjacent region candidates by measured motion and appearance.
//! Pair evidence is attached to both endpoints, including the reference.
use super::super::{track_points, PointMatch, PointTrackingSettings};
use super::{
    check,
    features::{Image, NONE},
    ReframePreference, ReframeRequest, ReframeSample, TimelineTime, TrackingError,
};
use glam::{IVec2, Vec2, Vec4};

#[derive(Default)]
pub(super) struct Row {
    pub candidates: Vec<Candidate>,
    cut_before: bool,
}

pub(super) struct Candidate {
    center: Vec2,
    extent: Vec2,
    color: Vec4,
    pub prominence: f32,
    area: usize,
    activity: f32,
    // Displacements from this sample towards the previous and next samples.
    prediction: [Vec2; 2],
}

impl Candidate {
    pub fn new(center: Vec2, extent: Vec2, color: Vec4, prominence: f32, area: usize) -> Self {
        Self {
            center,
            extent,
            color,
            prominence,
            area,
            activity: 0.,
            prediction: [Vec2::ZERO; 2],
        }
    }
    fn rank(&self, preference: ReframePreference) -> f32 {
        match preference {
            ReframePreference::Subject => self.prominence + 0.07 * self.activity,
            ReframePreference::Action => 0.45 * self.prominence + 0.86 * self.activity,
        }
    }
    fn observation(&self, time: TimelineTime, cut_before: bool) -> ReframeSample {
        ReframeSample {
            time,
            cut_before,
            center: self.center.to_array(),
            extent: self.extent.to_array(),
            confidence: (self.prominence + 0.2 * self.activity).clamp(0., 1.),
        }
    }
}

/// Stratified gradient probes avoid letting a single detailed foreground
/// region supply all the evidence for a camera movement.
fn probes(image: &Image) -> Vec<[f32; 2]> {
    let (w, h) = (image.width, image.height);
    let mut best = [(0., 0); 10];
    let mut regions = [(0., 0); 2];
    for y in 6..h - 6 {
        for x in 6..w - 6 {
            let i = y * w + x;
            if image.pixels[i].w == 0. {
                continue;
            }
            let dx = image.pixels[i + 1].distance_squared(image.pixels[i - 1]);
            let dy = image.pixels[i + w].distance_squared(image.pixels[i - w]);
            let score = dx.min(dy) + 0.1 * (dx + dy);
            let cell = x * 4 / w + (y * 2 / h) * 4;
            if score > best[cell].0 {
                best[cell] = (score, i)
            }
            if let Some(slot) = regions.get_mut(image.region[i] as usize)
                && score > slot.0
            {
                *slot = (score, i)
            }
        }
    }
    best[8..].copy_from_slice(&regions);
    let mut points = Vec::with_capacity(10);
    for (score, index) in best {
        if score < 1e-5 {
            continue;
        }
        let p = Vec2::new((index % w) as f32 + 0.5, (index / w) as f32 + 0.5);
        if points
            .iter()
            .any(|&q| p.distance_squared(Vec2::from_array(q) * image.size()) < 9.)
        {
            continue;
        }
        points.push((p / image.size()).to_array());
    }
    points
}

#[derive(Clone, Copy)]
struct Link {
    from: Vec2,
    to: Vec2,
}

fn camera(links: &[Link], image: &Image) -> Vec2 {
    let mut best = Vec2::ZERO;
    let mut support = 2;
    for link in links {
        let proposal = link.to - link.from;
        let mut min = Vec2::ONE;
        let mut max = Vec2::ZERO;
        let mut count = 0;
        let mut background = 0;
        let mut sum = Vec2::ZERO;
        for p in links {
            let movement = p.to - p.from;
            if ((movement - proposal) * image.size()).length_squared() > 2.25 {
                continue;
            }
            min = min.min(p.from);
            max = max.max(p.from);
            count += 1;
            background += usize::from(image.region[image.index(p.from)] == NONE);
            sum += movement;
        }
        if count > support
            && (max - min).length() > 0.4
            && (background >= 2 || (max - min).min_element() > 0.45)
        {
            best = sum / count as f32;
            support = count;
        }
    }
    best
}

fn distribution_distance(a: &Image, b: &Image) -> f32 {
    let mut sum = 0.;
    for (i, (&p, &q)) in a.histogram.iter().zip(&b.histogram).enumerate() {
        let weight = match i {
            0..16 => 0.48,
            16..32 => 0.18,
            _ => 0.16,
        };
        sum += (p - q).abs() * weight;
    }
    sum * 0.5
}

fn assign_motion(
    image: &Image,
    row: &mut Row,
    links: &[Link],
    shift: Vec2,
    forward: bool,
    activity: &[f32],
    rate: f32,
) {
    for (index, candidate) in row.candidates.iter_mut().enumerate() {
        let mut sum = Vec2::ZERO;
        let mut count = 0;
        for link in links {
            let (from, to) = if forward {
                (link.from, link.to)
            } else {
                (link.to, link.from)
            };
            if image.region[image.index(from)] as usize == index {
                sum += to - from;
                count += 1;
            }
        }
        let prediction = if count > 0 { sum / count as f32 } else { shift };
        candidate.prediction[usize::from(forward)] = prediction;
        let local_speed = (prediction - shift).length() * rate;
        let measured = local_speed / (local_speed + 0.24);
        let residual = activity[index] / candidate.area as f32;
        candidate.activity = candidate.activity.max(measured.max(residual.sqrt()));
    }
}

pub(super) fn connect(
    a: &Image,
    b: &Image,
    left: &mut Row,
    right: &mut Row,
    dt: f64,
    canceled: &mut impl FnMut() -> bool,
) -> Result<(), TrackingError> {
    let seeds = probes(a);
    let mut links = Vec::new();
    if !seeds.is_empty() {
        let settings = PointTrackingSettings { search_radius: 18, ..Default::default() };
        let results = track_points(&a.proxy, &b.proxy, &seeds, settings, &mut *canceled)?;
        for (from, result) in seeds.into_iter().zip(results) {
            if let PointMatch::Tracked { position, confidence, .. } = result
                && confidence >= 0.35
            {
                links.push(Link {
                    from: Vec2::from_array(from),
                    to: Vec2::from_array(position),
                });
            }
        }
    }
    let shift = camera(&links, a);
    let pixels = (shift * a.size()).round().as_ivec2();
    let mut changed = 0;
    let mut compared = 0;
    let mut departure = vec![0.; left.candidates.len()];
    let mut arrival = vec![0.; right.candidates.len()];
    for y in 0..a.height {
        check(canceled)?;
        for x in 0..a.width {
            let q = IVec2::new(x as i32, y as i32) + pixels;
            if q.min_element() < 0 || q.x >= a.width as i32 || q.y >= a.height as i32 {
                continue;
            }
            let i = y * a.width + x;
            let j = q.y as usize * a.width + q.x as usize;
            let delta = a.pixels[i].distance(b.pixels[j]);
            changed += usize::from(delta > 0.15);
            compared += 1;
            let motion = ((delta - 0.035) * 4.).clamp(0., 1.);
            if let Some(v) = departure.get_mut(a.region[i] as usize) {
                *v += motion
            }
            if let Some(v) = arrival.get_mut(b.region[j] as usize) {
                *v += motion
            }
        }
    }
    let fraction = changed as f32 / compared.max(1) as f32;
    let distance = distribution_distance(a, b);
    // A hard cut changes most registered samples and breaks the feature
    // association or replaces the shot's color distribution.
    if (fraction > 0.58 && distance > 0.27) || (fraction > 0.78 && links.len() < 2) {
        right.cut_before = true;
        return Ok(());
    }
    let rate = (1. / dt).clamp(1., 240.) as f32;
    assign_motion(a, left, &links, shift, true, &departure, rate);
    assign_motion(b, right, &links, -shift, false, &arrival, rate);
    Ok(())
}

/// A reference anchors each shot independently. Follow outwards from the
/// reference, comparing candidates with a feature-guided location prediction
/// and the subject's appearance. Never carry an identity over a cut.
fn choose<'a>(
    row: &'a Row,
    prior: Option<&Candidate>,
    forward: bool,
    request: ReframeRequest,
) -> Option<&'a Candidate> {
    let responsiveness = request.sensitivity * 0.01;
    let score = |candidate: &Candidate| {
        let value = candidate.rank(request.preference);
        let Some(prior) = prior else { return value };
        let prediction = prior.center + prior.prediction[usize::from(forward)];
        let radius = 0.045 + 0.28 * prior.extent.length();
        let spatial = 1. / (1. + candidate.center.distance_squared(prediction) / (radius * radius));
        let appearance = 1. / (1. + 4. * prior.color.distance_squared(candidate.color));
        let shape = 1. / (1. + 16. * prior.extent.distance_squared(candidate.extent));
        let persistence = 0.16 + 0.74 * (1. - responsiveness);
        value + persistence * spatial * (0.65 * appearance + 0.35 * shape)
    };
    row.candidates.iter().max_by(|a, b| score(a).total_cmp(&score(b)))
}

pub(super) fn path(
    rows: &[Row],
    times: &[TimelineTime],
    request: ReframeRequest,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Box<[ReframeSample]>, TrackingError> {
    let mut samples: Vec<_> = times
        .iter()
        .zip(rows)
        .map(|(&time, row)| ReframeSample {
            time,
            cut_before: row.cut_before,
            center: [0.5; 2],
            extent: [1.; 2],
            confidence: 0.,
        })
        .collect();
    let mut first = 0;
    while first < rows.len() {
        check(canceled)?;
        let end = (first + 1..rows.len()).find(|&i| rows[i].cut_before).unwrap_or(rows.len());
        let anchor = request.reference.clamp(first, end - 1);
        let origin = choose(&rows[anchor], None, true, request);
        if let Some(c) = origin {
            samples[anchor] = c.observation(times[anchor], rows[anchor].cut_before)
        }
        for forward in [false, true] {
            let mut prior = origin;
            let length = if forward {
                end - 1 - anchor
            } else {
                anchor - first
            };
            for distance in 1..=length {
                check(canceled)?;
                let i = if forward {
                    anchor + distance
                } else {
                    anchor - distance
                };
                let current = choose(&rows[i], prior, forward, request);
                if let Some(c) = current {
                    samples[i] = c.observation(times[i], rows[i].cut_before);
                } else if let Some(c) = prior {
                    samples[i] = c.observation(times[i], rows[i].cut_before);
                    samples[i].confidence = 0.;
                }
                prior = current.or(prior);
            }
        }
        first = end;
    }
    Ok(samples.into_boxed_slice())
}
