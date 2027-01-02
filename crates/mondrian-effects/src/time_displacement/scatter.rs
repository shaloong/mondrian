use super::plan::{admit, check_image, reserve};
use super::{DisplacementError as Error, DisplacementPlan, Result};
use crate::EffectFloatFrameView;
use mondrian_core::TimelineTime;

type Pixel = [f32; 4];

/// The private target is inaccessible until every disjoint group has completed.
/// Failed or cancelled writes poison the whole instance, including partial groups.
pub struct CpuDisplacement<'a> {
    plan: &'a DisplacementPlan,
    target: Vec<Pixel>,
    next: usize,
    failed: bool,
}

impl DisplacementPlan {
    /// Plan and private output. Caller-owned Map and current source leases are
    /// charged by the producer, which may release each source after push.
    pub fn cpu_working_set_bytes(&self) -> usize {
        self.retained_bytes() + self.indices().len() * size_of::<Pixel>()
    }

    pub fn cpu_accumulator(&self, private_bytes: usize) -> Result<CpuDisplacement<'_>> {
        admit(self.cpu_working_set_bytes(), private_bytes)?;
        let mut target = reserve(self.indices().len())?;
        target.resize(self.indices().len(), [0.; 4]);
        Ok(CpuDisplacement { plan: self, target, next: 0, failed: false })
    }
}

impl CpuDisplacement<'_> {
    pub fn push(
        &mut self,
        time: TimelineTime,
        frame: EffectFloatFrameView<'_>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<()> {
        if std::mem::replace(&mut self.failed, true) {
            return Err(Error::Incomplete);
        }
        let sample = self
            .plan
            .samples()
            .get(self.next)
            .filter(|s| s.time() == time)
            .ok_or(Error::Sequence)?;
        if frame.extent() != self.plan.extent() || frame.sampling() != self.plan.sampling() {
            return Err(Error::InvalidImage);
        }
        check_image(frame)?;
        let start = sample.first_index() as usize;
        let end = start + sample.pixel_count() as usize;
        let pixels = frame.pixels();
        for indices in self.plan.indices()[start..end].chunks(4096) {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            for &index in indices {
                let pixel = pixels[index as usize];
                if frame.format().alpha() == mondrian_core::ColorFrameAlpha::Opaque
                    && pixel[3] != 1.
                {
                    return Err(Error::InvalidImage);
                }
                self.target[index as usize] = pixel;
            }
        }
        self.next += 1;
        self.failed = false;
        Ok(())
    }

    pub fn finish(self, mut cancelled: impl FnMut() -> bool) -> Result<Vec<Pixel>> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if self.failed || self.next != self.plan.samples().len() {
            return Err(Error::Incomplete);
        }
        Ok(self.target)
    }
}
