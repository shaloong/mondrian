//! Strict channel groups. Match a complete suffix before interpreting the
//! remaining prefix as the layer, so "N.Z" can never masquerade as depth.
use super::*;

type Names = &'static [&'static str];

fn layouts(kind: PlaneKind) -> &'static [Names] {
    match kind {
        PlaneKind::MultiId { .. } | PlaneKind::Occlusion(_) => &[],
        PlaneKind::Depth | PlaneKind::NamedDepth(_) | PlaneKind::FogDepth => &[&["Z"]],
        PlaneKind::Coverage => &[&["Coverage"]],
        PlaneKind::TextureUv => &[&["U", "V"], &["UV.X", "UV.Y"]],
        PlaneKind::SurfaceNormal => &[&["N.X", "N.Y", "N.Z"], &["NX", "NY", "NZ"]],
        PlaneKind::Velocity => &[&["Velocity.X", "Velocity.Y"]],
        PlaneKind::BackgroundRgb => &[&["Background.R", "Background.G", "Background.B"]],
        PlaneKind::ObjectId { coverage: false } => &[&["ObjectID"], &["Object_ID"]],
        PlaneKind::ObjectId { coverage: true } => {
            &[&["ObjectID", "Coverage"], &["Object_ID", "Coverage"]]
        }
        PlaneKind::MaterialId { coverage: false } => &[&["MaterialID"], &["Material_ID"]],
        PlaneKind::MaterialId { coverage: true } => {
            &[&["MaterialID", "Coverage"], &["Material_ID", "Coverage"]]
        }
    }
}

fn prefix<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let start = name.len().checked_sub(suffix.len())?;
    if !name.get(start..)?.eq_ignore_ascii_case(suffix) {
        return None;
    }
    if start == 0 {
        return Some("");
    }
    name[..start].strip_suffix('.').filter(|p| !p.is_empty())
}

pub(super) fn is_depth(name: &str) -> bool {
    mondrian_effects::data_plane::DepthChannel::is_depth_name(name)
}

fn unique<T>(
    name: &'static str,
    mut matches: impl Iterator<Item = T>,
) -> Result<T, NativePlaneError> {
    let item = matches.next().ok_or(NativePlaneError::Missing(name))?;
    if matches.next().is_some() {
        return Err(NativePlaneError::Ambiguous(name));
    }
    Ok(item)
}

pub(super) fn select(
    catalog: &PlaneCatalog,
    kind: PlaneKind,
    encoded: [u32; 2],
) -> Result<Vec<usize>, NativePlaneError> {
    let groups = layouts(kind);
    if groups.is_empty() {
        return Err(PlaneError::Selection.into());
    }
    let integer = matches!(
        kind,
        PlaneKind::ObjectId { .. } | PlaneKind::MaterialId { .. }
    );
    let channels = catalog.channels();
    let default = catalog.projection(0)?.views.default_name();
    let viewed = catalog.channels_for_view(default)?;
    let first = viewed.iter().filter_map(|ch| {
        if let PlaneKind::NamedDepth(selector) = kind
            && !selector.matches(ch.channel.layer.as_deref(), &ch.name)
        {
            return None;
        }
        if matches!(kind, PlaneKind::Depth | PlaneKind::FogDepth) && !is_depth(&ch.name) {
            return None;
        }
        groups
            .iter()
            .find_map(|names| prefix(&ch.name, names[0]).map(|layer| (ch.index, layer, *names)))
    });
    let (index, layer, names) = unique(groups[0][0], first)?;
    let primary = &channels[index];
    primary.validate_primary_grid(encoded)?;
    if (primary.kind == SampleKind::U32) != integer {
        return Err(NativePlaneError::Precision(groups[0][0]));
    }
    let mut indices = vec![index];
    for &name in &names[1..] {
        let next = unique(
            name,
            viewed.iter().filter_map(|ch| {
                (ch.channel.part == primary.part && prefix(&ch.name, name) == Some(layer))
                    .then_some(ch.index)
            }),
        )?;
        let channel = &channels[next];
        if channel.kind == SampleKind::U32 {
            return Err(NativePlaneError::Precision(name));
        }
        if channel.data_window != primary.data_window
            || channel.display_window != primary.display_window
            || channel.pixel_aspect != primary.pixel_aspect
        {
            return Err(if integer {
                NativePlaneError::CoverageGrid
            } else {
                NativePlaneError::ComponentGrid
            });
        }
        indices.push(next);
    }
    Ok(indices)
}
