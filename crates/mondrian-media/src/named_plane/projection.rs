//! Camera evidence belongs to a specific part, never to a guessed layer.
use super::{PlaneCatalog, PlaneError};
use exr::meta::attribute::Text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaneViews<'a> {
    Unspecified,
    Part(&'a str),
    Multi(Vec<&'a str>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaneProjection<'a> {
    pub views: PlaneViews<'a>,
    /// Stored row-major, with world points multiplying on the left.
    pub world_to_camera: Option<[f32; 16]>,
    pub world_to_ndc: Option<[f32; 16]>,
}

fn view_name(value: &Text) -> Result<&str, PlaneError> {
    let bytes = value.bytes();
    if !(1..=255).contains(&bytes.len()) || bytes.contains(&0) || bytes.contains(&b'.') {
        return Err(PlaneError::Invalid("invalid view name"));
    }
    std::str::from_utf8(bytes).map_err(|_| PlaneError::Unsupported("non-UTF-8 view name"))
}

impl PlaneCatalog {
    /// Borrow the optional camera evidence associated with this exact part.
    /// Missing transforms are deliberately left unset.
    pub fn projection(&self, part: usize) -> Result<PlaneProjection<'_>, PlaneError> {
        let headers = &self.0.metadata.headers;
        let attributes = &headers.get(part).ok_or(PlaneError::Selection)?.own_attributes;
        let views = match (&attributes.view_name, &attributes.multi_view_names) {
            (Some(view), None) => PlaneViews::Part(view_name(view)?),
            (None, Some(names)) if headers.len() == 1 && (1..=64).contains(&names.len()) => {
                let mut views = Vec::with_capacity(names.len());
                for text in names {
                    let name = view_name(text)?;
                    if views.contains(&name) {
                        return Err(PlaneError::Invalid("duplicate view name"));
                    }
                    views.push(name);
                }
                PlaneViews::Multi(views)
            }
            (None, None) => PlaneViews::Unspecified,
            _ => {
                return Err(PlaneError::Invalid(
                    "conflicting or invalid view attributes",
                ))
            }
        };
        Ok(PlaneProjection {
            views,
            world_to_camera: attributes.world_to_camera,
            world_to_ndc: attributes.world_to_normalized_device,
        })
    }
}
