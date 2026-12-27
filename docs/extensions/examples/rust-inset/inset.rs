// Each selected clip supplies scale.x, scale.y, then opacity.
pub fn transform(component: u32, value: f32) -> f32 {
    match component {
        0 | 1 => value * 0.5,
        2 => value * 0.8,
        _ => panic!(),
    }
}
