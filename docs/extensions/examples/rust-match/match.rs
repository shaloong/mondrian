use super::Clip;

pub fn propose(selection: &[Clip], output: &mut [Clip]) {
    let reference = selection[0].scale;
    for clip in output {
        clip.scale = reference;
    }
}
