//! Camera evidence belongs to a specific part, never to a guessed layer.
use super::{PlaneCatalog, PlaneChannel, PlaneError};
use exr::meta::attribute::Text;
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaneViews<'a> {
    Unspecified,
    Part(&'a str),
    Multi(Vec<&'a str>),
}

/// One channel selected for a particular view. Its name omits the declared
/// view component, while the original index is kept for decoding.
pub struct PlaneViewChannel<'a> {
    pub index: usize,
    pub channel: &'a PlaneChannel,
    pub name: Cow<'a, str>,
}

impl<'a> PlaneViews<'a> {
    pub fn default_name(&self) -> Option<&'a str> {
        match self {
            Self::Unspecified => None,
            Self::Part(name) => Some(*name),
            Self::Multi(names) => names.first().copied(),
        }
    }

    /// A multi-view channel's penultimate component identifies the view.
    /// Only undotted names may omit the default view. In a single-view part
    /// dotted prefixes are layer names, even if they resemble view names.
    pub fn channel_for_view<'c>(
        &self,
        name: &'c str,
        requested: Option<&str>,
    ) -> Option<Cow<'c, str>> {
        let Self::Multi(names) = self else {
            return (requested == self.default_name()).then_some(Cow::Borrowed(name));
        };
        let eye = requested?;
        let Some((prefix, leaf)) = name.rsplit_once('.') else {
            return (Some(eye) == self.default_name()).then_some(Cow::Borrowed(name));
        };
        let (layer, token) = match prefix.rsplit_once('.') {
            Some((layer, token)) if !layer.is_empty() => (Some(layer), token),
            Some(_) => return None,
            None => (None, prefix),
        };
        if token != eye || !names.contains(&eye) || leaf.is_empty() {
            return None;
        }
        Some(match layer {
            Some(layer) => Cow::Owned(format!("{layer}.{leaf}")),
            None => Cow::Borrowed(leaf),
        })
    }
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
    /// Bind the view before matching sample semantics. For the primary
    /// picture use the default view of part zero for every part.
    pub fn channels_for_view(
        &self,
        requested: Option<&str>,
    ) -> Result<Vec<PlaneViewChannel<'_>>, PlaneError> {
        let mut selected = Vec::new();
        let mut part = None;
        let mut views = PlaneViews::Unspecified;
        for (index, channel) in self.channels().iter().enumerate() {
            if part != Some(channel.part) {
                part = Some(channel.part);
                views = self.projection(channel.part)?.views;
            }
            if let Some(name) = views.channel_for_view(&channel.name, requested) {
                selected.push(PlaneViewChannel { index, channel, name });
            }
        }
        Ok(selected)
    }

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
