//! Project-scoped operations for a scene-linear effects graph.
//! Native construction takes place under the same configuration lease as
//! ordinary color-space conversion. No per-pixel path performs resource I/O.

use super::{
    with_ocio_config_for_engine, ColorEngine, Config, CustomOcioExternalFile, OcioRsInterpolation,
    Processor, TransformDirection, OCIO_STATE,
};
use ocio_rs::{
    transform::{CDLTransform, FileTransform, LookTransform},
    CDLStyle,
};

/// Creative operations preserve the working RGB contract of the effect graph.
/// Only the display *input* transform is inverse. Program Output owns the
/// forward rendering transform.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OcioEffectOperation {
    /// Interpret samples in the named input encoding and convert to the destination.
    Convert,
    /// Decode already display-rendered input through the specified inverse view.
    DisplayInput {
        /// Active display in the project's exact configuration.
        display: String,
        /// Active view on this display.
        view: String,
    },
    /// A single canonical Look in its declared process space.
    Look(String),
    /// An exact manifest entry, never a user-provided file system location.
    PinnedLut(String),
    /// Scene-linear, unclamped ASC slope, offset, power, and saturation.
    Cdl(OcioSceneCdl),
}

/// Validated static ASC controls with a canonical bitwise cache identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OcioSceneCdl([u32; 10]);

impl OcioSceneCdl {
    /// Inclusive ranges in RGB slope, RGB offset, RGB power, saturation order.
    pub const LIMITS: [(f32, f32); 10] = [
        (0.0, 8.0),
        (0.0, 8.0),
        (0.0, 8.0),
        (-4.0, 4.0),
        (-4.0, 4.0),
        (-4.0, 4.0),
        (0.01, 8.0),
        (0.01, 8.0),
        (0.01, 8.0),
        (0.0, 8.0),
    ];
    /// Identity grade in the same control order.
    pub const IDENTITY: [f32; 10] = [1., 1., 1., 0., 0., 0., 1., 1., 1., 1.];

    /// Validate scene-linear controls before constructing any native handle.
    pub fn new(values: [f32; 10]) -> Result<Self, String> {
        for (i, (value, (lo, hi))) in values.into_iter().zip(Self::LIMITS).enumerate() {
            if !(lo..=hi).contains(&value) {
                return Err(format!("OCIO CDL control {i} must be in [{lo}, {hi}]"));
            }
        }
        Ok(Self(values.map(|v| if v == 0.0 { 0 } else { v.to_bits() })))
    }
}

/// Canonical, active project choices for an authored OCIO operation.
#[derive(Clone, Debug, Default)]
pub struct OcioEffectCatalog {
    /// Named source and destination encodings.
    pub color_spaces: Vec<String>,
    /// Active displays and their associated, non-data views.
    pub displays: Vec<(String, Vec<String>)>,
    /// Single, canonical Look names.
    pub looks: Vec<String>,
    /// Frozen project LUT references, with no arbitrary paths.
    pub files: Vec<String>,
}

impl OcioEffectCatalog {
    /// Enumerate once per inspector projection. Custom LUT choices are taken
    /// from the last validated project snapshot, without touching the files.
    pub fn for_engine(engine: &ColorEngine) -> Result<Self, String> {
        with_ocio_config_for_engine(engine, |config, _| {
            let files = if let ColorEngine::CustomOcio { identity } = engine {
                let state = OCIO_STATE
                    .lock()
                    .map_err(|_| "OCIO global state lock is poisoned".to_owned())?;
                if state.validated_custom_identity.as_ref()
                    != Some(&identity.static_processor_identity())
                {
                    return Err("OCIO effect catalog requires a validated project".to_owned());
                }
                state
                    .validated_custom_files
                    .iter()
                    .filter(|file| admissible_lut(file))
                    .map(|file| file.reference.clone())
                    .collect()
            } else {
                Vec::new()
            };
            Ok(Self {
                color_spaces: (0..config.num_color_spaces())
                    .filter_map(|i| config.color_space_name_by_index(i))
                    .collect(),
                displays: (0..config.num_displays())
                    .filter_map(|i| config.display(i))
                    .filter_map(|display| {
                        let views: Vec<_> = (0..config.num_views(&display))
                            .filter_map(|i| config.view(&display, i))
                            .filter(|view| {
                                super::validate_engine_display_view_selection(
                                    engine, &display, view,
                                )
                                .is_ok()
                                    && color_view(config, &display, view)
                            })
                            .collect();
                        (!views.is_empty()).then_some((display, views))
                    })
                    .collect(),
                looks: (0..config.num_looks())
                    .filter_map(|i| config.look_name_by_index(i))
                    .filter(|name| single_look_name(name))
                    .collect(),
                files,
            })
        })
    }
}

fn color_view(config: &Config, display: &str, view: &str) -> bool {
    let Some(space) = config.display_view_color_space_name(display, view) else {
        return false;
    };
    let endpoint = if space == "<USE_DISPLAY_NAME>" {
        display
    } else {
        space.as_str()
    };
    config.color_space(endpoint).is_some_and(|space| !space.is_data())
}

// OCIO's set_looks parses a list with alternatives and direction markers.
// Expose one explicit Look only, without implicit fallback to another one.
fn single_look_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.trim() == name
        && !name.starts_with(['+', '-'])
        && !name.contains([':', ',', '|', '\0'])
}

fn admissible_lut(file: &CustomOcioExternalFile) -> bool {
    // Only leaf LUT formats, never container formats with external references.
    file.resolved_path.is_absolute()
        && file
            .resolved_path
            .extension()
            .and_then(|part| part.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "cube" | "3dl" | "spi1d" | "spi3d"
                )
            })
}

// A Look may contain nested recipes. Check its source spelling against the
// manifest before invoking OCIO, and reject implicit look or display chains.
// Processor metadata is verified again against resolved paths after build.
fn validate_look_recipe(
    transform: super::Transform,
    pinned: &[CustomOcioExternalFile],
    depth: u32,
) -> Result<(), String> {
    use super::Transform;
    if depth > 32 {
        return Err("OCIO Look nesting limit exceeded".to_owned());
    }
    match transform {
        Transform::Group(group) => {
            for i in 0..group.num_transforms() {
                let nested = group
                    .transform(i)
                    .ok_or_else(|| "OCIO Look contains an unavailable transform".to_owned())?;
                validate_look_recipe(nested, pinned, depth + 1)?;
            }
        }
        Transform::File(file) => {
            let reference =
                file.src().ok_or_else(|| "OCIO Look requires a file source".to_owned())?;
            if !pinned.iter().any(|entry| entry.reference == reference && admissible_lut(entry)) {
                return Err(
                    "OCIO Look references a file outside the pinned LUT manifest".to_owned(),
                );
            }
        }
        Transform::Look(_) | Transform::DisplayView(_) => {
            return Err("nested OCIO Look and display recipes are not single Looks".to_owned())
        }
        _ => {}
    }
    Ok(())
}

impl OcioEffectOperation {
    pub(super) fn build(
        &self,
        config: &Config,
        src: &str,
        dst: &str,
        pinned: &[CustomOcioExternalFile],
    ) -> Result<Processor, String> {
        if src.is_empty() || src.contains('\0') || dst.is_empty() || dst.contains('\0') {
            return Err("OCIO color-space names must be nonempty and contain no NUL".to_owned());
        }
        for name in [src, dst] {
            let canonical = config.color_space(name).and_then(|space| space.name());
            if canonical.as_deref() != Some(name) {
                return Err(format!(
                    "OCIO config has no color space with canonical name '{name}'"
                ));
            }
        }
        let forward = TransformDirection::Forward;
        let native_error =
            |error: ocio_rs::OcioError| format!("OCIO effect {self:?} '{src}' -> '{dst}': {error}");
        match self {
            Self::Convert => config.processor(src, dst).map_err(native_error),
            Self::DisplayInput { display, view } => {
                if !(0..config.num_displays()).any(|i| config.display(i).as_ref() == Some(display))
                    || !(0..config.num_views(display))
                        .any(|i| config.view(display, i).as_ref() == Some(view))
                    || !color_view(config, display, view)
                {
                    return Err(format!(
                        "OCIO has no active display color view '{display}/{view}'"
                    ));
                }
                config
                    .processor_display(dst, display, view, TransformDirection::Inverse)
                    .map_err(native_error)
            }
            Self::Look(name) => {
                if !single_look_name(name)
                    || !(0..config.num_looks())
                        .any(|i| config.look_name_by_index(i).as_ref() == Some(name))
                {
                    return Err(format!("OCIO has no canonical single Look '{name}'"));
                }
                let definition = config
                    .look(name)
                    .ok_or_else(|| format!("OCIO Look '{name}' is unavailable"))?;
                let recipe = definition
                    .transform()
                    .or_else(|| definition.inverse_transform())
                    .ok_or_else(|| format!("OCIO Look '{name}' has no recipe"))?;
                validate_look_recipe(recipe, pinned, 0)?;
                let look = LookTransform::create().map_err(native_error)?;
                look.set_src(src).map_err(native_error)?;
                look.set_dst(dst).map_err(native_error)?;
                look.set_looks(name).map_err(native_error)?;
                config.processor_from_transform(&look, forward).map_err(native_error)
            }
            Self::PinnedLut(reference) => {
                let mut matches = pinned
                    .iter()
                    .filter(|entry| entry.reference == *reference && admissible_lut(entry));
                let file =
                    matches.next().filter(|_| matches.next().is_none()).ok_or_else(|| {
                        format!("OCIO LUT '{reference}' is not a unique pinned manifest entry")
                    })?;
                let path = file
                    .resolved_path
                    .to_str()
                    .ok_or_else(|| "OCIO LUT location is not UTF-8".to_owned())?;
                let lut = FileTransform::create().map_err(native_error)?;
                lut.set_src(path).map_err(native_error)?;
                lut.try_set_interpolation(OcioRsInterpolation::Linear).map_err(native_error)?;
                config.processor_from_transform(&lut, forward).map_err(native_error)
            }
            Self::Cdl(values) => {
                let [sr, sg, sb, or, og, ob, pr, pg, pb, sat] =
                    values.0.map(|v| f64::from(f32::from_bits(v)));
                let cdl = CDLTransform::create().map_err(native_error)?;
                cdl.try_set_style(CDLStyle::NoClamp).map_err(native_error)?;
                cdl.try_set_slope(&[sr, sg, sb]).map_err(native_error)?;
                cdl.try_set_offset(&[or, og, ob]).map_err(native_error)?;
                cdl.try_set_power(&[pr, pg, pb]).map_err(native_error)?;
                cdl.try_set_sat(sat).map_err(native_error)?;
                config.processor_from_transform(&cdl, forward).map_err(native_error)
            }
        }
    }
}
