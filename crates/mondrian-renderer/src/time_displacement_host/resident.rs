//! Move a verified detached prefix picture out of its private table. Parent
//! entries and their frame identifiers never cross the detached lifetime.
use crate::{
    color::GpuColorExecutionSession, ColorFrameDescriptor, GpuColorFrameHandle,
    GpuColorFrameResource, GpuColorFrameTextureFormat, GpuColorFrameWgpuResource,
};
use mondrian_core::{ColorFrameAlpha, WorkingColorSpace};

/// Bytes and texture count that remain live in the outer frame while the
/// inner owner uses a temporary table and the same executor.
pub fn displacement_residency(
    session: &mut GpuColorExecutionSession,
) -> Result<(u64, u64), String> {
    let table = session.runtime_mut().frame_table();
    Ok((
        table.logical_texture_bytes().ok_or("displacement residency overflow")?,
        table.len() as u64,
    ))
}

pub struct DisplacementPicture(GpuColorFrameResource<GpuColorFrameWgpuResource>);

impl DisplacementPicture {
    pub fn take(
        session: &mut GpuColorExecutionSession,
        frame: &GpuColorFrameHandle,
        space: WorkingColorSpace,
    ) -> Result<Self, String> {
        let descriptor = frame.descriptor();
        if frame.texture_format() != GpuColorFrameTextureFormat::Rgba32Float
            || descriptor.color_space.working() != Some(space)
            || !matches!(
                descriptor.alpha,
                ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::Opaque
            )
        {
            return Err("displacement needs a straight working RGBA32F input".to_owned());
        }
        session
            .runtime_mut()
            .take_frame_resource(frame)
            .map(Self)
            .map_err(|e| e.to_string())
    }

    pub fn texture(&self) -> &wgpu::Texture {
        &self.0.resource().texture
    }

    pub fn descriptor(&self) -> ColorFrameDescriptor {
        self.0.handle().descriptor()
    }
}

/// Transfer ownership of the complete scatter target into the caller's table.
/// The detached inputs have already been consumed and can be retired.
pub fn publish_displacement(
    session: &mut GpuColorExecutionSession,
    device: &wgpu::Device,
    texture: wgpu::Texture,
    mut descriptor: ColorFrameDescriptor,
) -> Result<GpuColorFrameHandle, String> {
    if texture.width() != descriptor.width
        || texture.height() != descriptor.height
        || texture.depth_or_array_layers() != 1
        || texture.dimension() != wgpu::TextureDimension::D2
        || texture.sample_count() != 1
        || texture.mip_level_count() != 1
        || texture.format() != wgpu::TextureFormat::Rgba32Float
        || !texture.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        || descriptor.color_space.working().is_none()
    {
        return Err("invalid displaced texture projection".to_owned());
    }
    descriptor.alpha = ColorFrameAlpha::StraightCoverage;
    let runtime = session.runtime_mut();
    let id = runtime.frame_ids_mut().allocate().map_err(|e| e.to_string())?;
    let handle = GpuColorFrameHandle::new(
        id,
        descriptor,
        GpuColorFrameTextureFormat::Rgba32Float,
        "timeline.displacement-result",
    )
    .map_err(|e| e.to_string())?;
    let resource = GpuColorFrameWgpuResource::from_working_texture(device, texture);
    runtime
        .frame_table_mut()
        .insert(GpuColorFrameResource::new(handle.clone(), resource))
        .map_err(|e| e.to_string())?;
    Ok(handle)
}
