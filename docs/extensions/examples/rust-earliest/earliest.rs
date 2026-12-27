use super::Clip;

pub fn propose(selection: &[Clip], output: &mut [Clip]) {
    // Resolve ties in selection order. No frame or display-time conversion.
    let mut first = None;
    for clip in selection {
        let Some(start) = clip.timing.timeline_start else {
            return;
        };
        if first.is_none_or(|(time, _)| start.is_before(time)) {
            first = Some((start, clip.scale));
        }
    }
    if let Some((_, scale)) = first {
        for clip in output {
            clip.scale = scale;
        }
    }
}
