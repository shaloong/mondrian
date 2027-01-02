struct Grid {
    block: vec4<f32>,
    level: vec4<f32>,
};
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var sums: texture_2d<f32>;
@group(0) @binding(2) var<uniform> grid: Grid;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let vertices = array<vec2<f32>,3>(vec2(-1.,-1.), vec2(3.,-1.), vec2(-1.,3.));
    return vec4(vertices[index],0.,1.);
}

// Reduce each block independently, including its last incomplete tile.
// Never divide by coverage until the block has a single final sum.
@fragment
fn fs_reduce(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(position.xy);
    let edge = i32(grid.level.w);
    let cell = vec2<i32>(grid.level.xy);
    let tiles = (cell + vec2(edge-1)) / edge;
    let origin = q / tiles * cell;
    let lo = origin + q % tiles * edge;
    let hi = min(min(lo + vec2(edge), origin + cell), vec2<i32>(textureDimensions(image)));
    var sum = vec4(0.);
    for (var y = lo.y; y < hi.y; y++) {
        var line = vec4(0.);
        for (var x = lo.x; x < hi.x; x++) {
            var value = textureLoad(image, vec2(x,y), 0);
            if (grid.level.z > 0.) {
                let a = clamp(value.a, 0., 1.);
                value = vec4(value.rgb * a, a);
            }
            line += value;
        }
        sum += line;
    }
    return sum;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let cell = vec2<i32>(grid.block.xy);
    let q = vec2<i32>(position.xy) / cell;
    let origin = q * cell;
    if (grid.block.z > 0. || all(cell == vec2(1))) {
        return textureLoad(image, origin, 0);
    }
    let total = textureLoad(sums, q, 0);
    if (total.a <= 0.) { return vec4(0.); }
    let extent = min(cell, vec2<i32>(textureDimensions(image)) - origin);
    let a = total.a / f32(extent.x * extent.y);
    return vec4(total.rgb / total.a, min(a, 1.));
}
