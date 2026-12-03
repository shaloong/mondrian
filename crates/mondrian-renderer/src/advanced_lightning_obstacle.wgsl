struct ObstacleControls {
    vertex_count: u32,
    chain_count: u32,
    weight: i32,
    stop_threshold: u32,
};

struct Candidate {
    point: vec2<f32>,
    probe0: vec2<i32>,
    probe1: vec2<i32>,
    probe2: vec2<i32>,
};

struct VertexInput {
    candidate_offset: u32,
    flags: u32,
};

struct Chain {
    start: u32,
    count: u32,
    parent_vertex: u32,
    unused: u32,
};

struct SelectedVertex {
    point: vec2<f32>,
    resistance: u32,
    alive: u32,
};

const ANCHORED: u32 = 1u;
const SKIP_OBSTACLE: u32 = 2u;
const NO_PARENT: u32 = 0xffffffffu;
const DISPLACEMENTS: array<u32, 7> = array<u32, 7>(0u, 1u, 1u, 2u, 2u, 4u, 4u);

@group(0) @binding(0) var<uniform> controls: ObstacleControls;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> candidates: array<Candidate>;
@group(0) @binding(3) var<storage, read> vertices: array<VertexInput>;
@group(0) @binding(4) var<storage, read> chains: array<Chain>;
@group(0) @binding(5) var<storage, read_write> selected: array<SelectedVertex>;

fn resistance_at(texel: vec2<i32>, weight: i32, extent: vec2<u32>) -> u32 {
    var alpha = 0.0;
    if all(texel >= vec2<i32>(0)) && all(vec2<u32>(texel) < extent) {
        alpha = textureLoad(source, texel, 0).a;
    }
    let quantized = u32(clamp(alpha, 0.0, 1.0) * 255.0 + 0.5);
    return select(255u - quantized, quantized, weight >= 0);
}

@compute @workgroup_size(64)
fn choose_vertices(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= controls.vertex_count {
        return;
    }
    let vertex = vertices[id.x];
    let weight = select(controls.weight, 0, (vertex.flags & SKIP_OBSTACLE) != 0u);
    let extent = textureDimensions(source);
    var choice = SelectedVertex(candidates[vertex.candidate_offset].point, 0u, 1u);
    if weight != 0 {
        let count = select(7u, 1u, (vertex.flags & ANCHORED) != 0u);
        var best_score = 0xffffffffu;
        for (var i = 0u; i < count; i++) {
            let candidate = candidates[vertex.candidate_offset + i];
            let r0 = resistance_at(candidate.probe0, weight, extent);
            let r1 = resistance_at(candidate.probe1, weight, extent);
            let r2 = resistance_at(candidate.probe2, weight, extent);
            let resistance = max(max(r0, r1), r2) * u32(abs(weight));
            let score = resistance + 6720u * DISPLACEMENTS[i];
            if score < best_score {
                best_score = score;
                choice = SelectedVertex(candidate.point, resistance, 1u);
            }
        }
    }
    selected[id.x] = choice;
}

// Chains are packed parent-first. This bounded pass only reads the selected geometry.
@compute @workgroup_size(1)
fn propagate_attachments() {
    for (var i = 0u; i < controls.chain_count; i++) {
        let chain = chains[i];
        var first = selected[chain.start];
        if chain.parent_vertex != NO_PARENT {
            let attachment = selected[chain.parent_vertex];
            first.point = attachment.point;
            first.alive = attachment.alive;
        }
        first.resistance = 0u;
        selected[chain.start] = first;
        let threshold = controls.stop_threshold * (chain.count - 1u);
        var total = 0u;
        var alive = first.alive;
        for (var j = 1u; j < chain.count; j++) {
            let index = chain.start + j;
            var vertex = selected[index];
            total += vertex.resistance;
            alive = select(0u, alive, total <= threshold);
            vertex.alive = alive;
            selected[index] = vertex;
        }
    }
}
