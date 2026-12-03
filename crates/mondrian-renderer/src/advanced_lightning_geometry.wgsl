struct Setup {
    chain_count: u32,
    first_leaf: u32,
    segment_count: u32,
    core_drain: f32,
};

struct SelectedVertex {
    point: vec2<f32>,
    resistance: u32,
    alive: u32,
};

struct VertexStyle {
    attenuation: f32,
    fork_start: u32,
    segment_index: u32,
    padding: u32,
};

struct ChainStyle {
    start: u32,
    count: u32,
    parent_vertex: u32,
    fork_scale: f32,
};

struct Segment {
    start: vec2<f32>,
    end: vec2<f32>,
    strength: vec2<f32>,
    alive: u32,
    padding: u32,
};

struct Bounds {
    minimum: vec2<f32>,
    maximum: vec2<f32>,
};

const NO_INDEX: u32 = 0xffffffffu;

@group(0) @binding(0) var<uniform> setup: Setup;
@group(0) @binding(1) var<storage, read> geometry: array<SelectedVertex>;
@group(0) @binding(2) var<storage, read> vertex_style: array<VertexStyle>;
@group(0) @binding(3) var<storage, read> chains: array<ChainStyle>;
@group(0) @binding(4) var<storage, read_write> junction_energy: array<f32>;
@group(0) @binding(5) var<storage, read_write> segments: array<Segment>;
@group(0) @binding(6) var<storage, read_write> bounds: array<Bounds>;

fn bounding_union(a: Bounds, b: Bounds) -> Bounds {
    return Bounds(min(a.minimum, b.minimum), max(a.maximum, b.maximum));
}

@compute @workgroup_size(1)
fn prepare_field() {
    // Each authored vertex can start at most one child chain. Paths are packed parent-first.
    for (var i = 0u; i < setup.chain_count; i++) {
        let chain = chains[i];
        var energy = 1.0;
        if chain.parent_vertex != NO_INDEX {
            energy = junction_energy[chain.parent_vertex] * chain.fork_scale;
        }
        for (var j = 0u; j < chain.count; j++) {
            let index = chain.start + j;
            let style = vertex_style[index];
            junction_energy[index] = energy * style.attenuation;
            if style.fork_start != NO_INDEX {
                if geometry[style.fork_start].alive == 1u {
                    energy *= 1.0 - setup.core_drain;
                }
            }
            if style.segment_index != NO_INDEX {
                let current = geometry[index];
                let next = geometry[index + 1u];
                let strength = vec2(style.attenuation, vertex_style[index + 1u].attenuation) * energy;
                segments[style.segment_index] = Segment(current.point, next.point, strength,
                    current.alive & next.alive, 0u);
            }
        }
    }

    let infinite = bitcast<f32>(0x7f800000u);
    let empty = Bounds(vec2(infinite), vec2(-infinite));
    for (var leaf = 0u; leaf < setup.first_leaf; leaf++) {
        var result = empty;
        let first = leaf * 4u;
        let end = min(first + 4u, setup.segment_count);
        for (var i = first; i < end; i++) {
            let segment = segments[i];
            if segment.alive != 0u {
                result = bounding_union(result, Bounds(min(segment.start, segment.end),
                    max(segment.start, segment.end)));
            }
        }
        bounds[setup.first_leaf + leaf] = result;
    }
    for (var i = setup.first_leaf - 1u; i > 0u; i--) {
        bounds[i] = bounding_union(bounds[2u * i], bounds[2u * i + 1u]);
    }
}
