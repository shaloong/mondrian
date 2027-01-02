//! Flatten each curve against its projected control hull. The support of
//! the local square outline is swept along the resulting edges *before*
//! projection, so a non-uniform scale also changes the stroke profile.
use super::{
    budget,
    scan::{Edge, Layer},
    shadow::Shadow,
    title_decoration, Command, Error, Line, Point, Projection, Rect, Result, Style, Work,
    MAX_CROSSINGS, MAX_EDGES,
};

const MAX_DEPTH: u8 = 20;
const TOLERANCE: f64 = 1. / 32.;

fn lerp(a: Point, b: Point, t: f64) -> Point {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

#[derive(Clone, Copy)]
struct Bounds {
    lo: Point,
    hi: Point,
}
impl Bounds {
    fn new() -> Self {
        Self { lo: [f64::INFINITY; 2], hi: [f64::NEG_INFINITY; 2] }
    }
    fn extend(&mut self, p: Point) {
        for (i, x) in p.into_iter().enumerate() {
            self.lo[i] = self.lo[i].min(x);
            self.hi[i] = self.hi[i].max(x);
        }
    }
    fn rect(self) -> Rect {
        Rect {
            x0: self.lo[0].floor() as i64,
            y0: self.lo[1].floor() as i64,
            x1: self.hi[0].ceil() as i64,
            y1: self.hi[1].ceil() as i64,
        }
    }
}

pub(super) struct Path<'a> {
    transform: Projection,
    style: Style,
    work: &'a mut Work,
    author: Bounds,
    sampled: Bounds,
    edges: Vec<Edge>,
}

impl<'a> Path<'a> {
    pub(super) fn new(transform: Projection, style: Style, work: &'a mut Work) -> Self {
        Self {
            transform,
            style,
            work,
            author: Bounds::new(),
            sampled: Bounds::new(),
            edges: Vec::new(),
        }
    }

    fn push(&mut self, start: Point, end: Point, layer: Layer) -> Result<()> {
        if start == end {
            return Ok(());
        }
        let a = self.transform.point(start)?;
        let b = self.transform.point(end)?;
        self.sampled.extend(a);
        self.sampled.extend(b);
        self.work.edges += 1;
        if self.work.edges > MAX_EDGES {
            return Err(budget("path segments", MAX_EDGES));
        }
        if let Some(edge) = Edge::new(a, b, layer) {
            self.work.crossings += edge.crossing_bound();
            if self.work.crossings > MAX_CROSSINGS {
                return Err(budget("scan crossings", MAX_CROSSINGS));
            }
            self.edges.try_reserve(1).map_err(|_| Error::DecorationAllocationFailed)?;
            self.edges.push(edge);
        }
        Ok(())
    }

    fn polygon(&mut self, points: &[Point], layer: Layer) -> Result<()> {
        let mut prev = points[points.len() - 1];
        for &p in points {
            self.push(prev, p, layer)?;
            prev = p;
        }
        Ok(())
    }

    fn segment(&mut self, start: Point, end: Point) -> Result<()> {
        if start == end {
            return Ok(());
        }
        self.push(start, end, Layer::Ink)?;
        self.author.extend(start);
        self.author.extend(end);
        if self.style.stroke_active() {
            // The convex hull of two equal axis-aligned squares has at most
            // six corners. All strips have the same winding regardless of
            // the direction of the source contour or a group reflection.
            let ([x, y], [u, v]) = if start[0] <= end[0] {
                (start, end)
            } else {
                (end, start)
            };
            let r = f64::from(self.style.stroke_width);
            let hull = if y <= v {
                [
                    [x - r, y - r],
                    [x + r, y - r],
                    [u + r, v - r],
                    [u + r, v + r],
                    [u - r, v + r],
                    [x - r, y + r],
                ]
            } else {
                [
                    [x - r, y - r],
                    [u - r, v - r],
                    [u + r, v - r],
                    [u + r, v + r],
                    [x + r, y + r],
                    [x - r, y + r],
                ]
            };
            self.polygon(&hull, Layer::Strip)?;
        }
        Ok(())
    }

    fn cubic(&mut self, [a, b, c, d]: [Point; 4], depth: u8) -> Result<()> {
        let close = |p: Point, t: f64| {
            let chord = lerp(a, d, t);
            let [x, y] = self.transform.direction([p[0] - chord[0], p[1] - chord[1]]);
            x * x + y * y <= TOLERANCE * TOLERANCE
        };
        if close(b, 1. / 3.) && close(c, 2. / 3.) {
            return self.segment(a, d);
        }
        if depth >= MAX_DEPTH {
            return Err(budget("curve depth", usize::from(MAX_DEPTH)));
        }
        let ab = lerp(a, b, 0.5);
        let bc = lerp(b, c, 0.5);
        let cd = lerp(c, d, 0.5);
        let abc = lerp(ab, bc, 0.5);
        let bcd = lerp(bc, cd, 0.5);
        let m = lerp(abc, bcd, 0.5);
        self.cubic([a, ab, abc, m], depth + 1)?;
        self.cubic([m, bcd, cd, d], depth + 1)
    }

    pub(super) fn glyph(&mut self, commands: &[Command], origin: Point) -> Result<()> {
        // Outlines use a positive-up baseline. The author canvas is y-down.
        let local = |x: f32, y: f32| [origin[0] + f64::from(x), origin[1] - f64::from(y)];
        let mut pen = origin;
        let mut first = pen;
        for &command in commands {
            match command {
                Command::MoveTo(p) => {
                    self.segment(pen, first)?;
                    pen = local(p.x, p.y);
                    first = pen;
                }
                Command::LineTo(p) => {
                    let end = local(p.x, p.y);
                    self.segment(pen, end)?;
                    pen = end;
                }
                Command::QuadTo(b, p) => {
                    let b = local(b.x, b.y);
                    let end = local(p.x, p.y);
                    self.cubic([pen, lerp(pen, b, 2. / 3.), lerp(end, b, 2. / 3.), end], 0)?;
                    pen = end;
                }
                Command::CurveTo(b, c, p) => {
                    let end = local(p.x, p.y);
                    self.cubic([pen, local(b.x, b.y), local(c.x, c.y), end], 0)?;
                    pen = end;
                }
                Command::Close => {
                    self.segment(pen, first)?;
                    pen = first;
                }
            }
        }
        self.segment(pen, first)
    }

    pub(super) fn finish(mut self) -> Result<Option<Line>> {
        if self.edges.is_empty() {
            return Ok(None);
        }
        let shadow = if self.style.shadow_active() {
            let shade = Shadow::new(self.style, self.transform)?;
            let ink = self.sampled;
            self.sampled.extend(shade.corner(ink.lo, -1.)?);
            self.sampled.extend(shade.corner(ink.hi, 1.)?);
            Some(shade)
        } else {
            None
        };
        if self.style.background_active() {
            let [x, y] = self.author.lo.map(|v| v - title_decoration::BACKGROUND_PAD);
            let [u, v] = self.author.hi.map(|v| v + title_decoration::BACKGROUND_PAD);
            self.polygon(&[[x, y], [u, y], [u, v], [x, v]], Layer::Background)?;
        }
        self.edges.sort_unstable_by(|a, b| a.start_y().total_cmp(&b.start_y()));
        let bounds = self.sampled.rect();
        if bounds.x0 >= bounds.x1 || bounds.y0 >= bounds.y1 {
            return Ok(None);
        }
        Ok(Some(Line { edges: self.edges, bounds, shadow }))
    }
}
