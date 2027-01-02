//! March 2023 YuNet graph lowered to dense HWC operations.
//! See assets/yunet/pack.py for the matching kernel order and head packing.

use super::{FacePlan, FaceProfile};
use crate::color_space_transform::{
    ColorSpaceTransformGrade, ColorSpaceTransformParameters, ColorSpaceTransformSpace as Space,
};
use crate::EffectFrameExtent;
use mondrian_core::WorkingColorSpace;
use std::sync::OnceLock;

const PAYLOAD: &[u8; 205792] = include_bytes!("../../assets/yunet/2023mar.f32le");
pub(super) const DIGEST: &str = "2d39b53adb120649f98bcab27799633eeedc24569dcc4cfbff87b4b84a0bcd80";
const WEIGHT_COUNT: u32 = PAYLOAD.len() as u32 / 4;
const INPUT_SIDE: u32 = 256;
const SPACES: [Space; 4] = [Space::Rec709, Space::Rec2020, Space::P3D65, Space::AcesAp1];

fn transform_offset(space: WorkingColorSpace) -> u32 {
    let index = match space {
        WorkingColorSpace::LinearRec709 => 0,
        WorkingColorSpace::LinearRec2020 => 1,
        WorkingColorSpace::LinearP3D65 => 2,
        WorkingColorSpace::AcesCg => 3,
    };
    WEIGHT_COUNT + 12 * index
}

pub(super) fn weights() -> &'static [f32] {
    static WEIGHTS: OnceLock<Vec<f32>> = OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let mut values = Vec::with_capacity(WEIGHT_COUNT as usize + 48);
        values.extend(PAYLOAD.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())));
        for input in SPACES {
            let grade = ColorSpaceTransformGrade::new(ColorSpaceTransformParameters {
                input_color_space: input.into(),
                output_color_space: Space::Rec709,
                use_white_point_adaptation: 1.,
                ..Default::default()
            })
            .expect("built-in working primaries");
            for &[r, g, b] in grade.matrix().iter().rev() {
                values.extend([r, g, b, 0.]);
            }
        }
        values
    })
}

#[derive(Clone, Copy)]
struct Plane {
    w: u32,
    h: u32,
    c: u32,
    offset: u32,
}

impl Plane {
    fn down(self) -> Self {
        Self { w: self.w / 2, h: self.h / 2, ..self }
    }
    fn len(self) -> u32 {
        self.w * self.h * self.c
    }
}

// Two alternating banks cover the largest live input/output pair. Only
// cross-scale skip features and final predictions outlive their next step.
struct Builder {
    bank: u32,
    retained: u32,
    kernel: u32,
    steps: Vec<[u32; 12]>,
}

impl Builder {
    fn save(&mut self, mut out: Plane) -> Plane {
        out.offset = self.retained;
        self.retained += out.len();
        out
    }
    fn next(&self, input: Plane) -> u32 {
        if input.offset == 0 {
            self.bank
        } else {
            0
        }
    }
    fn convolution(&mut self, input: Plane, out: Plane, kind: u32, relu: bool) {
        let taps = match kind {
            1 => 9 * input.c,
            2 => input.c,
            3 => 9,
            _ => unreachable!(),
        };
        self.steps.push([
            kind,
            out.w,
            out.h,
            out.c,
            input.offset,
            out.offset,
            input.c,
            self.kernel,
            0,
            u32::from(relu),
            0,
            0,
        ]);
        self.kernel += (1 + taps) * out.c;
    }
    fn pool(&mut self, input: Plane) -> Plane {
        let out = Plane { offset: self.next(input), ..input.down() };
        self.steps.push([
            4,
            out.w,
            out.h,
            out.c,
            input.offset,
            out.offset,
            input.c,
            0,
            0,
            0,
            0,
            0,
        ]);
        out
    }
    fn fuse(&mut self, skip: Plane, low: Plane) -> Plane {
        let out = Plane { offset: 0, ..skip };
        self.steps.push([
            5,
            out.w,
            out.h,
            out.c,
            skip.offset,
            0,
            skip.c,
            0,
            low.offset,
            0,
            0,
            0,
        ]);
        out
    }
    fn block(&mut self, input: Plane, channels: u32, save: bool) -> Plane {
        self.separable(input, channels, save, true)
    }
    fn separable(&mut self, input: Plane, channels: u32, save: bool, relu: bool) -> Plane {
        let expanded = Plane { c: channels, offset: self.next(input), ..input };
        self.convolution(input, expanded, 2, false);
        let out = if save {
            self.save(expanded)
        } else {
            Plane { offset: self.next(expanded), ..expanded }
        };
        self.convolution(expanded, out, 3, relu);
        out
    }
    fn scale(&mut self, input: Plane) -> Plane {
        let pooled = self.pool(input);
        let first = self.block(pooled, 64, false);
        self.block(first, 64, true)
    }
    fn pyramid(&mut self, skip: Plane, low: Plane) -> Plane {
        let merged = self.fuse(skip, low);
        self.block(merged, 64, true)
    }
}

pub(super) fn plan(profile: FaceProfile, extent: EffectFrameExtent) -> FacePlan {
    // Keep native resolution for small pictures. Padding is on the right
    // and bottom, so boxes project back without a half-pixel translation.
    let side = extent.width().max(extent.height()).max(INPUT_SIDE);
    let fit = |size: u32| {
        ((u64::from(size) * u64::from(INPUT_SIDE) + u64::from(side) / 2) / u64::from(side)).max(1)
            as u32
    };
    let (fw, fh) = (fit(extent.width()), fit(extent.height()));
    let (w, h) = (fw.next_multiple_of(32), fh.next_multiple_of(32));
    let image = Plane { w, h, c: 4, offset: 0 };
    let mut net = Builder {
        bank: image.len(),
        retained: image.len() * 2,
        kernel: 0,
        steps: Vec::with_capacity(48),
    };
    net.steps.push([
        0,
        w,
        h,
        4,
        0,
        0,
        0,
        transform_offset(profile.space),
        0,
        0,
        fw,
        fh,
    ]);
    let stem = Plane { c: 16, offset: net.bank, ..image.down() };
    net.convolution(image, stem, 1, true);
    let mut x = net.block(stem, 16, false);
    x = net.pool(x);
    for c in [16, 32, 32, 64] {
        x = net.block(x, c, false);
    }
    let skip8 = net.scale(x);
    let skip16 = net.scale(skip8);
    let deep = net.scale(skip16);
    let p32 = net.block(deep, 64, true);
    let p16 = net.pyramid(skip16, p32);
    let p8 = net.pyramid(skip8, p16);
    let heads = [p8, p16, p32].map(|p| net.separable(p, 8, true, false).offset);
    net.steps.push([6, w, h, 8, heads[0], heads[2], 0, 0, heads[1], 0, fw, fh]);
    debug_assert_eq!(net.kernel, WEIGHT_COUNT);
    FacePlan {
        profile,
        extent,
        steps: net.steps,
        activation_len: net.retained as usize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn model_bytes_and_all_offsets_match_the_frozen_device_contract() {
        assert_eq!(format!("{:x}", Sha256::digest(PAYLOAD)), DIGEST);
        for (w, h) in [(1, 1), (256, 256), (1920, 1080), (73, 138), (1, u32::MAX)] {
            let plan = plan(
                FaceProfile::new(
                    super::super::FaceModel::YuNet2023,
                    WorkingColorSpace::AcesCg,
                ),
                EffectFrameExtent::new(w, h),
            );
            assert!(plan.scratch_bytes() < 3 * 1024 * 1024);
            for &[op, w, h, c, src, dst, _, weight, skip, _, _, _] in plan.steps() {
                assert_eq!((src | dst | weight | skip) & 3, 0);
                if op != 6 {
                    assert!(dst + w * h * c <= plan.activation_len() as u32);
                }
            }
        }
    }
}
