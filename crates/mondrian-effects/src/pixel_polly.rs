//! Full-frame pixel explosion (`builtin.pixel_polly`, SIM-08).
//!
//! The CPU rasterizer and device geometry builder share the exact same
//! kinematics, shape boundaries and source clipping.
//!
//! The simulation is stateless. Every frame is evaluated independently from
//! the effect-owner time, the current authored controls and a fixed nominal
//! frame rate. A tile is a grid cell anchored at the frame's top-left corner;
//! its particle uses four fixed-salt `noise_hash` streams. The closed-form
//! trajectory is sampled by forward-splatting 4x4 coverage samples per
//! candidate destination pixel in stable tile order.
//!
//! # Project-editorial choices
//!
//! * `Force` is emission speed in px/s, `Gravity` is signed acceleration in
//!   px/frame^2 converted with the nominal frame rate, `Spinning` is deg/s and
//!   `Force Center`/`Grid Spacing` are working-grid pixels. The labels carry
//!   the seconds/pixel wording because the schema has no `Seconds` unit.
//! * Direction/Speed Randomness are stored as [0, 1] proportions and use
//!   `Normalized`. They are not divided by 100 during evaluation.
//! * Object codes 1..=5 select rectangle, square, triangle, diamond and circle.

use std::convert::Infallible;
use std::hash::{Hash, Hasher};

/// Default authored force, in pixels per second.
pub const PIXEL_POLLY_DEFAULT_FORCE: f64 = 100.0;
/// Lowest authored force.
pub const PIXEL_POLLY_MIN_FORCE: f64 = -10_000.0;
/// Highest authored force.
pub const PIXEL_POLLY_MAX_FORCE: f64 = 10_000.0;
/// Default authored gravity, in pixels per nominal frame squared.
pub const PIXEL_POLLY_DEFAULT_GRAVITY: f64 = 1.0;
/// Lowest authored gravity.
pub const PIXEL_POLLY_MIN_GRAVITY: f64 = -128.0;
/// Highest authored gravity.
pub const PIXEL_POLLY_MAX_GRAVITY: f64 = 128.0;
/// Default authored spinning, in degrees per second.
pub const PIXEL_POLLY_DEFAULT_SPINNING: f64 = 360.0;
/// Default authored force center, in working-grid pixels.
pub const PIXEL_POLLY_DEFAULT_FORCE_CENTER: [f64; 2] = [128.0, 128.0];
/// Default authored direction-randomness proportion.
pub const PIXEL_POLLY_DEFAULT_DIRECTION_RANDOMNESS: f64 = 0.099_990_844_726_562_5;
/// Lowest authored direction-randomness proportion.
pub const PIXEL_POLLY_MIN_DIRECTION_RANDOMNESS: f64 = 0.0;
/// Highest authored direction-randomness proportion.
pub const PIXEL_POLLY_MAX_DIRECTION_RANDOMNESS: f64 = 1.0;
/// Default authored speed-randomness proportion.
pub const PIXEL_POLLY_DEFAULT_SPEED_RANDOMNESS: f64 = 0.149_993_896_484_375;
/// Lowest authored speed-randomness proportion.
pub const PIXEL_POLLY_MIN_SPEED_RANDOMNESS: f64 = 0.0;
/// Highest authored speed-randomness proportion.
pub const PIXEL_POLLY_MAX_SPEED_RANDOMNESS: f64 = 1.0;
/// Default authored grid spacing, in pixels.
pub const PIXEL_POLLY_DEFAULT_GRID_SPACING: f64 = 25.0;
/// Lowest authored grid spacing, in pixels.
pub const PIXEL_POLLY_MIN_GRID_SPACING: f64 = 1.0;
/// Highest authored grid spacing, in pixels.
pub const PIXEL_POLLY_MAX_GRID_SPACING: f64 = 250.0;
/// Lowest authored object code.
pub const PIXEL_POLLY_MIN_OBJECT: u8 = 1;
/// Highest authored object code.
pub const PIXEL_POLLY_MAX_OBJECT: u8 = 5;
/// Default authored object code (Square).
pub const PIXEL_POLLY_DEFAULT_OBJECT: u8 = 2;
/// Default authored start time, in state-owner seconds.
pub const PIXEL_POLLY_DEFAULT_START_TIME: f64 = 0.0;
/// Lowest authored start time, in seconds.
pub const PIXEL_POLLY_MIN_START_TIME: f64 = -10_000.0;
/// Highest authored start time, in seconds.
pub const PIXEL_POLLY_MAX_START_TIME: f64 = 10_000.0;
/// Nominal frame rate used only by [`PixelPollyGrade::default`].
///
/// The graph builder always uses the frame's `EffectFrameContext`; it never
/// substitutes this value for a missing or non-positive frame rate.
pub const PIXEL_POLLY_STANDALONE_DEFAULT_FRAME_RATE: f64 = 24.0;

/// Fixed salt for the direction-randomness stream.
pub const PIXEL_POLLY_SALT_DIRECTION: u32 = 0x08D1_0001;
/// Fixed salt for the speed-randomness stream.
pub const PIXEL_POLLY_SALT_SPEED: u32 = 0x08D1_0002;
/// Fixed salt for the angular-velocity stream.
pub const PIXEL_POLLY_SALT_SPIN: u32 = 0x08D1_0003;
/// Fixed salt for the zero-ray fallback-angle stream.
pub const PIXEL_POLLY_SALT_FALLBACK: u32 = 0x08D1_0004;

/// One bilingual object-shape option label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelPollyOption {
    /// The stable numeric schema code.
    pub code: u8,
    /// Chinese label shown in localized UI/schema metadata.
    pub zh: &'static str,
    /// English label shown in localized UI/schema metadata.
    pub en: &'static str,
}

/// The five clean-room shape options in authoritative code order.
pub const PIXEL_POLLY_OBJECT_OPTIONS: [PixelPollyOption; 5] = [
    PixelPollyOption { code: 1, zh: "矩形片", en: "Rectangle" },
    PixelPollyOption { code: 2, zh: "方形片", en: "Square" },
    PixelPollyOption { code: 3, zh: "三角形", en: "Triangle" },
    PixelPollyOption { code: 4, zh: "菱形", en: "Diamond" },
    PixelPollyOption { code: 5, zh: "圆形", en: "Circle" },
];

/// A validated object-shape code (1..=5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PixelPollyObject {
    /// A centered rectangle, `4s/5` wide by `s/2` high.
    Rectangle = 1,
    /// The full source cell, `s` by `s`.
    Square = 2,
    /// A downward-pointing triangle with a flat bottom edge.
    Triangle = 3,
    /// A centered diamond with half diagonals `2s/5`.
    Diamond = 4,
    /// A centered circle of radius `2s/5`.
    Circle = 5,
}

impl PixelPollyObject {
    /// Resolves a numeric schema code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Rectangle),
            2 => Some(Self::Square),
            3 => Some(Self::Triangle),
            4 => Some(Self::Diamond),
            5 => Some(Self::Circle),
            _ => None,
        }
    }

    /// Resolves a persisted enum key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_code(key.parse::<u8>().ok()?)
    }

    /// The stable numeric schema code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable persisted enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Rectangle => "1",
            Self::Square => "2",
            Self::Triangle => "3",
            Self::Diamond => "4",
            Self::Circle => "5",
        }
    }

    /// The bilingual option label record for this object.
    #[must_use]
    pub fn option(self) -> &'static PixelPollyOption {
        &PIXEL_POLLY_OBJECT_OPTIONS[(self.code() - 1) as usize]
    }
}

/// Resolves a persisted object enum key to its validated shape.
#[must_use]
pub fn pixel_polly_object_from_key(key: &str) -> Option<PixelPollyObject> {
    PixelPollyObject::from_key(key)
}

/// Why a [`PixelPollyGrade`] or its execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PixelPollyError {
    /// A named authored field is not finite.
    #[error("pixel polly {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("pixel polly {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// A numeric option code is outside the codes offered by the schema.
    #[error("pixel polly {field} code {code} is not offered by the schema")]
    InvalidOption {
        /// The parameter whose code was rejected.
        field: &'static str,
        /// The rejected numeric code.
        code: u8,
    },
    /// The nominal frame rate is not positive.
    #[error("pixel polly frame_rate must be positive")]
    InvalidFrameRate,
    /// A pixel slice does not have exactly `width * height` samples.
    #[error("pixel polly pixel buffer does not match the frame extent")]
    InvalidPixelBuffer,
    /// The frame extent's linear pixel count does not fit the addressable pixel count.
    #[error("pixel polly frame extent overflows the addressable pixel count")]
    ExtentOverflow,
}

/// Authorable parameters of one `builtin.pixel_polly` node plus its frame time.
///
/// Fields stay private so only a fully validated value can enter the kernel.
/// Validation never clamps authored state; the stored doubles are bit-exact
/// copies of the validated values (negative zero is canonicalized to zero).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelPollyGrade {
    force: f64,
    gravity: f64,
    spinning: f64,
    force_center: [f64; 2],
    direction_randomness: f64,
    speed_randomness: f64,
    grid_spacing: f64,
    object: PixelPollyObject,
    start_time: f64,
    time_seconds: f64,
    frame_rate: f64,
}

fn validate_finite(value: f64, field: &'static str) -> Result<f64, PixelPollyError> {
    if !value.is_finite() {
        return Err(PixelPollyError::NonFinite(field));
    }
    // Make +0 and -0 one content identity as well as one physical value.
    Ok(if value == 0.0 { 0.0 } else { value })
}

fn validate_field(
    value: f64,
    field: &'static str,
    min: f64,
    max: f64,
) -> Result<f64, PixelPollyError> {
    let value = validate_finite(value, field)?;
    if !(min..=max).contains(&value) {
        return Err(PixelPollyError::OutOfRange(field));
    }
    Ok(value)
}

impl PixelPollyGrade {
    /// Builds a grade from the nine authored controls and the current frame.
    ///
    /// The argument order is the schema order
    /// `force, gravity, spinning, force_center, direction_randomness,
    /// speed_randomness, grid_spacing, object, start_time`, followed by the
    /// effect-owner absolute time and nominal frame rate in frames per second.
    ///
    /// # Errors
    ///
    /// Returns [`PixelPollyError`] describing the first invalid field.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        force: f64,
        gravity: f64,
        spinning: f64,
        force_center: [f64; 2],
        direction_randomness: f64,
        speed_randomness: f64,
        grid_spacing: f64,
        object: u8,
        start_time: f64,
        time_seconds: f64,
        frame_rate: f64,
    ) -> Result<Self, PixelPollyError> {
        let force = validate_field(force, "force", PIXEL_POLLY_MIN_FORCE, PIXEL_POLLY_MAX_FORCE)?;
        let gravity = validate_field(
            gravity,
            "gravity",
            PIXEL_POLLY_MIN_GRAVITY,
            PIXEL_POLLY_MAX_GRAVITY,
        )?;
        let spinning = validate_finite(spinning, "spinning")?;
        let force_center = [
            validate_finite(force_center[0], "force_center")?,
            validate_finite(force_center[1], "force_center")?,
        ];
        let direction_randomness = validate_field(
            direction_randomness,
            "direction_randomness",
            PIXEL_POLLY_MIN_DIRECTION_RANDOMNESS,
            PIXEL_POLLY_MAX_DIRECTION_RANDOMNESS,
        )?;
        let speed_randomness = validate_field(
            speed_randomness,
            "speed_randomness",
            PIXEL_POLLY_MIN_SPEED_RANDOMNESS,
            PIXEL_POLLY_MAX_SPEED_RANDOMNESS,
        )?;
        let grid_spacing = validate_field(
            grid_spacing,
            "grid_spacing",
            PIXEL_POLLY_MIN_GRID_SPACING,
            PIXEL_POLLY_MAX_GRID_SPACING,
        )?;
        let object = PixelPollyObject::from_code(object)
            .ok_or(PixelPollyError::InvalidOption { field: "object", code: object })?;
        let start_time = validate_field(
            start_time,
            "start_time",
            PIXEL_POLLY_MIN_START_TIME,
            PIXEL_POLLY_MAX_START_TIME,
        )?;
        let time_seconds = validate_finite(time_seconds, "time_seconds")?;
        let frame_rate = validate_finite(frame_rate, "frame_rate")?;
        if frame_rate <= 0.0 {
            return Err(PixelPollyError::InvalidFrameRate);
        }
        // The closed-form kernel needs the elapsed owner time to be a finite
        // f64. Reject the unrepresentable difference here instead of letting
        // an infinite tau disable every tile later.
        if !(time_seconds - start_time).is_finite() {
            return Err(PixelPollyError::NonFinite("time_seconds"));
        }
        Ok(Self {
            force,
            gravity,
            spinning,
            force_center,
            direction_randomness,
            speed_randomness,
            grid_spacing,
            object,
            start_time,
            time_seconds,
            frame_rate,
        })
    }

    /// The authored radial emission speed in pixels per second.
    #[must_use]
    pub const fn force(self) -> f64 {
        self.force
    }

    /// The signed authored acceleration in pixels per nominal frame squared.
    #[must_use]
    pub const fn gravity(self) -> f64 {
        self.gravity
    }

    /// The authored angular-speed magnitude in degrees per second.
    #[must_use]
    pub const fn spinning(self) -> f64 {
        self.spinning
    }

    /// The authored force center in absolute working-grid pixels.
    #[must_use]
    pub const fn force_center(self) -> [f64; 2] {
        self.force_center
    }

    /// The direction-randomness proportion in [0, 1].
    #[must_use]
    pub const fn direction_randomness(self) -> f64 {
        self.direction_randomness
    }

    /// The speed-randomness proportion in [0, 1].
    #[must_use]
    pub const fn speed_randomness(self) -> f64 {
        self.speed_randomness
    }

    /// The authored grid spacing in pixels.
    #[must_use]
    pub const fn grid_spacing(self) -> f64 {
        self.grid_spacing
    }

    /// The authored object shape.
    #[must_use]
    pub const fn object(self) -> PixelPollyObject {
        self.object
    }

    /// The authored start time in seconds.
    #[must_use]
    pub const fn start_time(self) -> f64 {
        self.start_time
    }

    /// The effect-owner absolute clip time of this grade in seconds.
    #[must_use]
    pub const fn time_seconds(self) -> f64 {
        self.time_seconds
    }

    /// The nominal frame rate of this grade in frames per second.
    #[must_use]
    pub const fn frame_rate(self) -> f64 {
        self.frame_rate
    }

    /// Hashes the full authored grade identity and frame-time identity.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.force.to_bits().hash(state);
        self.gravity.to_bits().hash(state);
        self.spinning.to_bits().hash(state);
        self.force_center[0].to_bits().hash(state);
        self.force_center[1].to_bits().hash(state);
        self.direction_randomness.to_bits().hash(state);
        self.speed_randomness.to_bits().hash(state);
        self.grid_spacing.to_bits().hash(state);
        self.object.code().hash(state);
        self.start_time.to_bits().hash(state);
        self.time_seconds.to_bits().hash(state);
        self.frame_rate.to_bits().hash(state);
    }
}

impl Default for PixelPollyGrade {
    fn default() -> Self {
        Self {
            force: PIXEL_POLLY_DEFAULT_FORCE,
            gravity: PIXEL_POLLY_DEFAULT_GRAVITY,
            spinning: PIXEL_POLLY_DEFAULT_SPINNING,
            force_center: PIXEL_POLLY_DEFAULT_FORCE_CENTER,
            direction_randomness: PIXEL_POLLY_DEFAULT_DIRECTION_RANDOMNESS,
            speed_randomness: PIXEL_POLLY_DEFAULT_SPEED_RANDOMNESS,
            grid_spacing: PIXEL_POLLY_DEFAULT_GRID_SPACING,
            object: PixelPollyObject::Square,
            start_time: PIXEL_POLLY_DEFAULT_START_TIME,
            time_seconds: 0.0,
            frame_rate: PIXEL_POLLY_STANDALONE_DEFAULT_FRAME_RATE,
        }
    }
}

impl Hash for PixelPollyGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

/// Error from the cancellable Pixel Polly adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum PixelPollyControlledError<E> {
    /// Domain or frame validation failed before any pixel was changed.
    PixelPolly(PixelPollyError),
    /// The caller's cancellation checkpoint returned an error.
    Checkpoint(E),
}

impl<E> From<PixelPollyError> for PixelPollyControlledError<E> {
    fn from(error: PixelPollyError) -> Self {
        Self::PixelPolly(error)
    }
}

const TAU: f64 = std::f64::consts::TAU;
const SAMPLE_OFFSETS: [f64; 4] = [0.125, 0.375, 0.625, 0.875];
const MAX_POLYGON_EDGES: usize = 4;

#[derive(Clone, Copy)]
struct PolygonEdge {
    ax: f64,
    ay: f64,
    nx: f64,
    ny: f64,
    boundary_included: bool,
}

#[derive(Clone, Copy)]
struct ShapeGeometry {
    edges: [PolygonEdge; MAX_POLYGON_EDGES],
    edge_count: usize,
    is_circle: bool,
    circle_radius: f64,
    bbox_min: [f64; 2],
    bbox_max: [f64; 2],
}

impl ShapeGeometry {
    fn new(object: PixelPollyObject, spacing: f64) -> Self {
        let dummy = PolygonEdge {
            ax: 0.0,
            ay: 0.0,
            nx: 0.0,
            ny: 0.0,
            boundary_included: false,
        };
        let mut geometry = Self {
            edges: [dummy; MAX_POLYGON_EDGES],
            edge_count: 0,
            is_circle: false,
            circle_radius: 0.0,
            bbox_min: [0.0; 2],
            bbox_max: [0.0; 2],
        };
        let vertex_count;
        let mut vertices = [(0.0_f64, 0.0_f64); MAX_POLYGON_EDGES];
        match object {
            PixelPollyObject::Rectangle => {
                let half_width = 2.0 * spacing / 5.0;
                let half_height = spacing / 4.0;
                vertices = [
                    (-half_width, -half_height),
                    (half_width, -half_height),
                    (half_width, half_height),
                    (-half_width, half_height),
                ];
                vertex_count = 4;
            }
            PixelPollyObject::Square => {
                let half = spacing / 2.0;
                vertices = [(-half, -half), (half, -half), (half, half), (-half, half)];
                vertex_count = 4;
            }
            PixelPollyObject::Triangle => {
                let half_width = 2.0 * spacing / 5.0;
                let bottom = spacing / 4.0;
                let top = -spacing / 3.0;
                vertices = [
                    (-half_width, bottom),
                    (0.0, top),
                    (half_width, bottom),
                    (0.0, 0.0),
                ];
                vertex_count = 3;
            }
            PixelPollyObject::Diamond => {
                let radius = 2.0 * spacing / 5.0;
                vertices = [(0.0, -radius), (radius, 0.0), (0.0, radius), (-radius, 0.0)];
                vertex_count = 4;
            }
            PixelPollyObject::Circle => {
                let radius = 2.0 * spacing / 5.0;
                geometry.is_circle = true;
                geometry.circle_radius = radius;
                geometry.bbox_min = [-radius, -radius];
                geometry.bbox_max = [radius, radius];
                vertex_count = 0;
            }
        }
        if geometry.is_circle {
            return geometry;
        }
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for &(x, y) in &vertices[..vertex_count] {
            min[0] = min[0].min(x);
            min[1] = min[1].min(y);
            max[0] = max[0].max(x);
            max[1] = max[1].max(y);
        }
        geometry.bbox_min = min;
        geometry.bbox_max = max;
        geometry.edge_count = vertex_count;
        for index in 0..vertex_count {
            let (ax, ay) = vertices[index];
            let (bx, by) = vertices[(index + 1) % vertex_count];
            let ex = bx - ax;
            let ey = by - ay;
            // Vertices are in positive-shoelace order, so (ey, -ex) is the
            // outward normal. The half-open tie-break includes a boundary
            // when its outward normal points left or straight up.
            let nx = ey;
            let ny = -ex;
            geometry.edges[index] = PolygonEdge {
                ax,
                ay,
                nx,
                ny,
                boundary_included: nx < 0.0 || (nx == 0.0 && ny < 0.0),
            };
        }
        geometry
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        if self.is_circle {
            return x * x + y * y <= self.circle_radius * self.circle_radius;
        }
        for edge in &self.edges[..self.edge_count] {
            let value = edge.nx * (x - edge.ax) + edge.ny * (y - edge.ay);
            if !value.is_finite() || value > 0.0 {
                return false;
            }
            if value == 0.0 && !edge.boundary_included {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug)]
struct TileKinematics {
    center: [f64; 2],
    position: [f64; 2],
    cos_phi: f64,
    sin_phi: f64,
    // These three are kept for deterministic trajectory introspection in
    // tests; the renderer itself needs only the transform above.
    #[cfg(test)]
    velocity: [f64; 2],
    #[cfg(test)]
    speed_scale: f64,
    #[cfg(test)]
    angular_velocity_deg_per_second: f64,
}

fn random_unit(x: u32, y: u32, salt: u32) -> f64 {
    (f64::from(crate::noise::noise_hash(x, y, salt)) + 0.5) / 4_294_967_296.0
}

fn tile_kinematics(i: u32, j: u32, grade: &PixelPollyGrade, tau: f64) -> Option<TileKinematics> {
    if !tau.is_finite() {
        return None;
    }
    let spacing = grade.grid_spacing;
    let center = [
        (f64::from(i) + 0.5) * spacing,
        (f64::from(j) + 0.5) * spacing,
    ];
    let ray = [
        center[0] - grade.force_center[0],
        center[1] - grade.force_center[1],
    ];
    let xi_direction = random_unit(i, j, PIXEL_POLLY_SALT_DIRECTION);
    let xi_speed = random_unit(i, j, PIXEL_POLLY_SALT_SPEED);
    let xi_spin = random_unit(i, j, PIXEL_POLLY_SALT_SPIN);
    let xi_fallback = random_unit(i, j, PIXEL_POLLY_SALT_FALLBACK);
    let ray_angle = if ray[0] == 0.0 && ray[1] == 0.0 {
        TAU * xi_fallback
    } else {
        ray[1].atan2(ray[0])
    };
    let angle = ray_angle + TAU * grade.direction_randomness * (xi_direction - 0.5);
    let speed_scale = 1.0 + grade.speed_randomness * (2.0 * xi_speed - 1.0);
    let speed = grade.force * speed_scale;
    let velocity = [speed * angle.cos(), speed * angle.sin()];
    if !velocity[0].is_finite() || !velocity[1].is_finite() {
        return None;
    }
    let angular_velocity = grade.spinning * (2.0 * xi_spin - 1.0);
    if !angular_velocity.is_finite() {
        return None;
    }
    if tau == 0.0 {
        return Some(TileKinematics {
            center,
            position: center,
            cos_phi: 1.0,
            sin_phi: 0.0,
            #[cfg(test)]
            velocity,
            #[cfg(test)]
            speed_scale,
            #[cfg(test)]
            angular_velocity_deg_per_second: angular_velocity,
        });
    }
    // The exact closed form is phi = omega * tau. Keeping the signed product
    // first matters at fractional tau: reducing the speed alone would turn
    // omega = -180 deg/s at tau = 0.25 s from -45 deg into +45 deg. Only when
    // that product is genuinely unrepresentable do we pre-reduce omega so a
    // huge authored spin still degrades to a skipped tile, never NaN/Inf.
    let angle_deg = {
        let product = angular_velocity * tau;
        if product.is_finite() {
            product
        } else {
            angular_velocity.rem_euclid(360.0) * tau
        }
    };
    if !angle_deg.is_finite() {
        return None;
    }
    // rem_euclid keeps sin_cos's argument bounded for any representable angle.
    let phi = angle_deg.rem_euclid(360.0).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let acceleration_y = 0.5 * grade.gravity * grade.frame_rate * grade.frame_rate;
    let displacement_x = velocity[0] * tau;
    let displacement_y = velocity[1] * tau + acceleration_y * tau * tau;
    let position = [center[0] + displacement_x, center[1] + displacement_y];
    if !position[0].is_finite()
        || !position[1].is_finite()
        || !sin_phi.is_finite()
        || !cos_phi.is_finite()
    {
        return None;
    }
    Some(TileKinematics {
        center,
        position,
        cos_phi,
        sin_phi,
        #[cfg(test)]
        velocity,
        #[cfg(test)]
        speed_scale,
        #[cfg(test)]
        angular_velocity_deg_per_second: angular_velocity,
    })
}

fn frame_pixel_count(width: usize, height: usize) -> Result<usize, PixelPollyError> {
    let total_u64 = (width as u64)
        .checked_mul(height as u64)
        .ok_or(PixelPollyError::ExtentOverflow)?;
    if total_u64 > u64::from(u32::MAX) {
        return Err(PixelPollyError::ExtentOverflow);
    }
    Ok(total_u64 as usize)
}

fn cell_pixel_range(index: usize, spacing: f64, limit: usize) -> (usize, usize) {
    let limit_f64 = limit as f64;
    let left = index as f64 * spacing;
    let start = (left - 0.5).ceil().clamp(0.0, limit_f64);
    let end = (left + spacing - 0.5).ceil().clamp(0.0, limit_f64);
    (start as usize, end as usize)
}

fn premultiplied_f64(pixel: [f32; 4]) -> Option<[f64; 4]> {
    let raw_alpha = f64::from(pixel[3]);
    if !raw_alpha.is_finite() {
        return None;
    }
    let alpha = raw_alpha.clamp(0.0, 1.0);
    if alpha == 0.0 {
        // Hidden RGB has no premultiplied contribution and is canonicalized.
        return Some([0.0; 4]);
    }
    let mut premultiplied = [0.0; 4];
    for (channel, sample) in pixel[..3].iter().enumerate() {
        let value = f64::from(*sample);
        if !value.is_finite() {
            return None;
        }
        let value = value * alpha;
        if !value.is_finite() {
            return None;
        }
        premultiplied[channel] = value;
    }
    premultiplied[3] = alpha;
    Some(premultiplied)
}

fn lerp4(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    let mut out = [0.0; 4];
    for channel in 0..4 {
        out[channel] = a[channel] + (b[channel] - a[channel]) * t;
    }
    out
}

fn sample_tile_bilinear(
    input: &[[f32; 4]],
    width: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    ux: f64,
    uy: f64,
) -> Option<[f64; 4]> {
    if x0 >= x1 || y0 >= y1 || !ux.is_finite() || !uy.is_finite() {
        return None;
    }
    // Clamp in the tile's own pixel-index rectangle, never into a neighbor.
    // Texel centre coordinates are index-space; u is an edge coordinate.
    let tx = (ux - 0.5).clamp(x0 as f64, (x1 - 1) as f64);
    let ty = (uy - 0.5).clamp(y0 as f64, (y1 - 1) as f64);
    let ix0 = tx.floor() as usize;
    let iy0 = ty.floor() as usize;
    let fx = tx - ix0 as f64;
    let fy = ty - iy0 as f64;
    let ix1 = if ix0 + 1 < x1 { ix0 + 1 } else { ix0 };
    let iy1 = if iy0 + 1 < y1 { iy0 + 1 } else { iy0 };
    let p00 = premultiplied_f64(input[iy0 * width + ix0])?;
    let p10 = premultiplied_f64(input[iy0 * width + ix1])?;
    let p01 = premultiplied_f64(input[iy1 * width + ix0])?;
    let p11 = premultiplied_f64(input[iy1 * width + ix1])?;
    let top = lerp4(p00, p10, fx);
    let bottom = lerp4(p01, p11, fx);
    Some(lerp4(top, bottom, fy))
}

fn finite_f32(value: f64) -> f32 {
    if value.is_finite() {
        if value == 0.0 {
            0.0
        } else {
            value as f32
        }
    } else if value.is_nan() || value == 0.0 {
        0.0
    } else if value.is_sign_negative() {
        -f32::MAX
    } else {
        f32::MAX
    }
}

fn finite_straight_f32(value: f32) -> f32 {
    if value.is_finite() {
        if value == 0.0 {
            0.0
        } else {
            value
        }
    } else if value.is_nan() {
        0.0
    } else if value.is_sign_negative() {
        -f32::MAX
    } else {
        f32::MAX
    }
}

/// Frame-independent allocation is unnecessary. A frame keeps one shape
/// and reconstructs each rigid transform from its stable source ordinal.
struct Scene<'a> {
    grade: &'a PixelPollyGrade,
    geometry: ShapeGeometry,
    width: usize,
    height: usize,
    columns: usize,
    count: usize,
    tau: f64,
}

struct Piece {
    tile: TileKinematics,
    // Both rectangles are half open, in the corresponding pixel grid.
    source: [usize; 4],
    bounds: [usize; 4],
}

impl<'a> Scene<'a> {
    fn new(width: usize, height: usize, grade: &'a PixelPollyGrade) -> Self {
        let spacing = grade.grid_spacing;
        let columns = (width as f64 / spacing).ceil() as usize;
        let rows = (height as f64 / spacing).ceil() as usize;
        Self {
            grade,
            geometry: ShapeGeometry::new(grade.object, spacing),
            width,
            height,
            columns,
            count: rows * columns,
            tau: (grade.time_seconds - grade.start_time).max(0.0),
        }
    }

    fn stationary(&self) -> bool {
        self.tau == 0.0
            || (self.grade.force == 0.0 && self.grade.spinning == 0.0 && self.grade.gravity == 0.0)
    }

    fn piece(&self, index: usize) -> Option<Piece> {
        let i = index % self.columns;
        let j = index / self.columns;
        let spacing = self.grade.grid_spacing;
        let (tile_x0, tile_x1) = cell_pixel_range(i, spacing, self.width);
        let (tile_y0, tile_y1) = cell_pixel_range(j, spacing, self.height);
        if tile_x0 >= tile_x1 || tile_y0 >= tile_y1 {
            return None;
        }
        // No hashing or trigonometry is required at emission.
        let tile = if self.stationary() {
            let center = [(i as f64 + 0.5) * spacing, (j as f64 + 0.5) * spacing];
            TileKinematics {
                center,
                position: center,
                cos_phi: 1.0,
                sin_phi: 0.0,
                #[cfg(test)]
                velocity: [0.; 2],
                #[cfg(test)]
                speed_scale: 1.,
                #[cfg(test)]
                angular_velocity_deg_per_second: 0.,
            }
        } else {
            tile_kinematics(i as u32, j as u32, self.grade, self.tau)?
        };
        let geometry = &self.geometry;
        let width_f64 = self.width as f64;
        let height_f64 = self.height as f64;
        let corners = [
            (geometry.bbox_min[0], geometry.bbox_min[1]),
            (geometry.bbox_max[0], geometry.bbox_min[1]),
            (geometry.bbox_max[0], geometry.bbox_max[1]),
            (geometry.bbox_min[0], geometry.bbox_max[1]),
        ];
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (local_x, local_y) in corners {
            let transformed_x = tile.position[0] + tile.cos_phi * local_x - tile.sin_phi * local_y;
            let transformed_y = tile.position[1] + tile.sin_phi * local_x + tile.cos_phi * local_y;
            if !transformed_x.is_finite() || !transformed_y.is_finite() {
                return None;
            }
            min_x = min_x.min(transformed_x);
            max_x = max_x.max(transformed_x);
            min_y = min_y.min(transformed_y);
            max_y = max_y.max(transformed_y);
        }
        let x_start = min_x.floor().clamp(0.0, width_f64) as usize;
        let x_end = max_x.ceil().clamp(0.0, width_f64) as usize;
        let y_start = min_y.floor().clamp(0.0, height_f64) as usize;
        let y_end = max_y.ceil().clamp(0.0, height_f64) as usize;
        if x_start >= x_end || y_start >= y_end {
            return None;
        }
        Some(Piece {
            tile,
            source: [tile_x0, tile_y0, tile_x1, tile_y1],
            bounds: [x_start, y_start, x_end, y_end],
        })
    }
}

mod packet;
pub use packet::PixelPollyPacket;

struct Band<'a> {
    start: usize,
    accum: &'a mut [[f64; 4]],
}

impl Band<'_> {
    fn draw<E>(
        &mut self,
        input: &[[f32; 4]],
        scene: &Scene<'_>,
        piece: Piece,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), PixelPollyControlledError<E>> {
        let width = scene.width;
        let height_f64 = scene.height as f64;
        let width_f64 = width as f64;
        let geometry = &scene.geometry;
        let Piece {
            tile,
            source: [tile_x0, tile_y0, tile_x1, tile_y1],
            bounds: [x_start, y_start, x_end, y_end],
        } = piece;
        // The source geometry is the shape intersected with the tile's
        // source frame. The frame is [0, W) x [0, H) in source pixels, so
        // in tile-local coordinates it is a half-open rectangle clipped
        // by this tile's cell extent. Without this, a right/bottom edge
        // tile would carry the part of its shape that lay outside the
        // source frame and sample its clamped border texel after motion.
        let clip_min_x = -tile.center[0];
        let clip_min_y = -tile.center[1];
        let clip_max_x = width_f64 - tile.center[0];
        let clip_max_y = height_f64 - tile.center[1];
        let y_start = y_start.max(self.start);
        let y_end = y_end.min(self.start + self.accum.len() / width);
        for y in y_start..y_end {
            checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
            let sample_y_base = y as f64;
            for x in x_start..x_end {
                let mut sum = [0.0_f64; 4];
                let sample_x_base = x as f64;
                for offset_y in SAMPLE_OFFSETS {
                    let sample_y = sample_y_base + offset_y;
                    for offset_x in SAMPLE_OFFSETS {
                        let sample_x = sample_x_base + offset_x;
                        let dx = sample_x - tile.position[0];
                        let dy = sample_y - tile.position[1];
                        let local_x = tile.cos_phi * dx + tile.sin_phi * dy;
                        let local_y = -tile.sin_phi * dx + tile.cos_phi * dy;
                        if local_x < clip_min_x
                            || local_x >= clip_max_x
                            || local_y < clip_min_y
                            || local_y >= clip_max_y
                        {
                            continue;
                        }
                        if !geometry.contains(local_x, local_y) {
                            continue;
                        }
                        let ux = tile.center[0] + local_x;
                        let uy = tile.center[1] + local_y;
                        let Some(sample) = sample_tile_bilinear(
                            input, width, tile_x0, tile_x1, tile_y0, tile_y1, ux, uy,
                        ) else {
                            continue;
                        };
                        for channel in 0..4 {
                            sum[channel] += sample[channel];
                        }
                    }
                }
                // Every sample contributes one sixteenth whether it hit
                // the shape or not. No colour is divided by coverage.
                let mut source = [0.0_f64; 4];
                for channel in 0..4 {
                    source[channel] = sum[channel] / 16.0;
                }
                if source.iter().all(|&value| value == 0.0) {
                    continue;
                }
                if !source.iter().all(|value| value.is_finite()) {
                    continue;
                }
                let source_alpha = source[3].clamp(0.0, 1.0);
                let destination = &mut self.accum[(y - self.start) * width + x];
                let inverse_alpha = 1.0 - source_alpha;
                let next = [
                    source[0] + inverse_alpha * destination[0],
                    source[1] + inverse_alpha * destination[1],
                    source[2] + inverse_alpha * destination[2],
                    source_alpha + inverse_alpha * destination[3],
                ];
                if next.iter().all(|value| value.is_finite()) {
                    *destination = next;
                }
            }
        }
        Ok(())
    }

    fn publish<E>(
        &self,
        input: &[[f32; 4]],
        output: &mut [[f32; 4]],
        width: usize,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, PixelPollyControlledError<E>> {
        let mut changed = false;
        for (y, row) in self.accum.chunks_exact(width).enumerate() {
            checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
            for (x, acc) in row.iter().enumerate() {
                let index = (self.start + y) * width + x;
                let premultiplied = [
                    finite_f32(acc[0]),
                    finite_f32(acc[1]),
                    finite_f32(acc[2]),
                    finite_f32(acc[3].clamp(0.0, 1.0)),
                ];
                let rounded = crate::coverage::straight_rgba_from_premultiplied(premultiplied);
                let mut straight = [0.0_f32; 4];
                for channel in 0..4 {
                    straight[channel] = finite_straight_f32(rounded[channel]);
                }
                straight[3] = straight[3].clamp(0.0, 1.0);
                output[index] = straight;
                if !changed {
                    let original = input[index];
                    changed = straight[0].to_bits() != original[0].to_bits()
                        || straight[1].to_bits() != original[1].to_bits()
                        || straight[2].to_bits() != original[2].to_bits()
                        || straight[3].to_bits() != original[3].to_bits();
                }
            }
        }
        Ok(changed)
    }
}

fn render_pixel_polly<E>(
    input: &[[f32; 4]],
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PixelPollyGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PixelPollyControlledError<E>> {
    let total = frame_pixel_count(width, height)?;
    if input.len() != total || output.len() != total {
        return Err(PixelPollyError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
    if total == 0 {
        return Ok(false);
    }
    if grade.time_seconds < grade.start_time {
        for row in 0..height {
            let start = row * width;
            output[start..start + width].copy_from_slice(&input[start..start + width]);
            checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
        }
        return Ok(false);
    }

    let scene = Scene::new(width, height, grade);
    // A rotated shape's projected height is bounded by the diagonal
    // of one source cell. Allow two more rows for rounding outwards.
    // No piece can overlap more than two adjacent bands.
    let rows = 128.max((std::f64::consts::SQRT_2 * grade.grid_spacing).ceil() as usize + 2);
    if height < rows * 3 || scene.count > u32::MAX as usize / 2 {
        let mut band = Band { start: 0, accum: &mut vec![[0.0; 4]; total] };
        for index in 0..scene.count {
            checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
            if let Some(piece) = scene.piece(index) {
                band.draw(input, &scene, piece, checkpoint)?;
            }
        }
        return band.publish(input, output, width, checkpoint);
    }

    // Stable per-band lists avoid both a frame-sized f64 accumulator and
    // sorting or replaying all source cells per band. Each reference uses
    // two u32s (<=16 B/pixel). Headers take <=8 B per 128 rows and the
    // accumulator <=32/3 B/pixel, together below two f32 frame equivalents.
    const NONE: u32 = u32::MAX;
    let mut lists = vec![[NONE; 2]; height.div_ceil(rows)];
    let mut links = Vec::<[u32; 2]>::with_capacity(2 * scene.count);
    for index in 0..scene.count {
        checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
        if let Some(piece) = scene.piece(index) {
            let [_, y0, _, y1] = piece.bounds;
            for [first, last] in &mut lists[y0 / rows..=(y1 - 1) / rows] {
                let next = links.len() as u32;
                if *last == NONE {
                    *first = next;
                } else {
                    links[*last as usize][1] = next;
                }
                links.push([index as u32, NONE]);
                *last = next;
            }
        }
    }
    let mut changed = false;
    let mut accum = vec![[0.0; 4]; width * rows];
    for (i, [mut cursor, _]) in lists.into_iter().enumerate() {
        let start = i * rows;
        let count = width * rows.min(height - start);
        let mut band = Band { start, accum: &mut accum[..count] };
        band.accum.fill([0.0; 4]);
        while cursor != NONE {
            let [index, next] = links[cursor as usize];
            if let Some(piece) = scene.piece(index as usize) {
                band.draw(input, &scene, piece, checkpoint)?;
            }
            cursor = next;
        }
        changed |= band.publish(input, output, width, checkpoint)?;
    }
    Ok(changed)
}

/// Applies Pixel Polly from immutable input into a separately allocated output.
///
/// Both slices must have exactly `width * height` samples. The input is never
/// mutated. `time_seconds < start_time` copies the input bit-for-bit and
/// returns `false`; otherwise the result is the forward-splat frame and the
/// return value says whether any output sample's bits differ from its input.
///
/// # Errors
///
/// Returns [`PixelPollyError::InvalidPixelBuffer`] when a slice does not match
/// the frame extent, [`PixelPollyError::ExtentOverflow`] when the extent's
/// linear pixel count exceeds `u32::MAX`, or an authored-field error from a
/// validated grade (defensive; grades constructed via `new` cannot hold one).
pub fn pixel_polly_frame_f32(
    input: &[[f32; 4]],
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PixelPollyGrade,
) -> Result<bool, PixelPollyError> {
    match render_pixel_polly(input, output, width, height, grade, &mut || {
        Ok::<(), Infallible>(())
    }) {
        Ok(changed) => Ok(changed),
        Err(PixelPollyControlledError::PixelPolly(error)) => Err(error),
        Err(PixelPollyControlledError::Checkpoint(never)) => match never {},
    }
}

/// Cancellable in-place adapter for the full-frame CPU dispatcher.
///
/// Only output is staged, so an error or cancellation never publishes a
/// partial frame. The checkpoint is called at frame/tile/pixel-row boundaries.
pub(crate) fn apply_pixel_polly_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PixelPollyGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PixelPollyControlledError<E>> {
    let total = frame_pixel_count(width, height)?;
    if pixels.len() != total {
        return Err(PixelPollyError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(PixelPollyControlledError::Checkpoint)?;
    if grade.time_seconds < grade.start_time || total == 0 {
        return Ok(false);
    }
    let mut output = vec![[0.0_f32; 4]; total];
    let changed = render_pixel_polly(pixels, &mut output, width, height, grade, checkpoint)?;
    if changed {
        pixels.copy_from_slice(&output);
    }
    Ok(changed)
}

#[cfg(test)]
#[path = "pixel_polly_tests.rs"]
mod tests;
