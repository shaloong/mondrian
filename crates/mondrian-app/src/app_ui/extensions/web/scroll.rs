//! Wheel input is fractional in logical points. Browser engines disagree on
//! how to quantize scrollTo, so only send whole viewport pixels. Preserve the
//! subpixel remainder until the browser moves or resizes independently.
#[derive(Default)]
pub(super) struct Scroll {
    target: f64,
    limit: f64,
    pixels_per_point: f64,
    queued: Option<f64>,
}

impl Scroll {
    pub fn settle(&mut self, top: f64, limit: f64, pixels_per_point: f64) {
        if self.target.round() != top
            || self.limit != limit
            || self.pixels_per_point != pixels_per_point
        {
            self.target = top;
        }
        self.limit = limit;
        self.pixels_per_point = pixels_per_point;
        self.queued = None;
    }

    pub fn advance(&mut self, delta: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        let top = (self.target + f64::from(delta) * self.pixels_per_point).clamp(0., self.limit);
        if top == self.target {
            return false;
        }
        if top.round() != self.target.round() {
            self.queued = Some(top.round());
        }
        self.target = top;
        true
    }

    pub fn pending(&self) -> bool {
        self.queued.is_some()
    }

    pub fn take(&mut self) -> Option<f64> {
        self.queued.take()
    }
}

#[test]
fn fractional_motion_survives_presentation_and_coalesces_before_dispatch() {
    let mut scroll = Scroll::default();
    scroll.settle(0., 200., 0.999);
    assert!(!scroll.advance(f32::NAN));
    assert!(!scroll.advance(-1.));
    assert!(scroll.advance(16.));
    assert_eq!(scroll.take(), Some(16.));
    scroll.settle(16., 200., 0.999);
    assert!(scroll.advance(0.25));
    assert!(scroll.advance(0.25));
    assert!(!scroll.pending());
    assert!(scroll.advance(0.25));
    assert_eq!(scroll.take(), Some(17.));
    scroll.settle(17., 200., 0.999);
    assert!(scroll.advance(0.75));
    assert!(!scroll.pending());
    assert!(scroll.advance(300.));
    assert!(!scroll.advance(1.));
    assert!(scroll.advance(-50.));
    assert_eq!(scroll.take(), Some(150.));
    scroll.settle(10., 10., 1.5);
    assert!(!scroll.advance(1.));
    assert!(scroll.advance(-2.));
    assert_eq!(scroll.take(), Some(7.));
}
