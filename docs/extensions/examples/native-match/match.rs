use super::Clip;

pub fn propose(entry: &str, input: &[Clip], output: &mut [Clip]) -> bool {
    let Some(scale) = input.first().and_then(|clip| clip.scale) else {
        return false;
    };
    if entry != "match-scale" {
        return false;
    }
    for proposal in output {
        proposal.scale = Some(scale);
    }
    true
}
