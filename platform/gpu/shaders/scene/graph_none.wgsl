// In place of nodes for materials that come with a model. Nobody calls these.
const GRAPH_REACH: f32 = 1.0;

fn graph_surface(at: At) -> Graph {
    return Graph(vec3<f32>(0.0), 1.0, 0.0, 1.0, at.normal, vec3<f32>(0.0), 1.0);
}

fn graph_offset(at: At) -> vec3<f32> {
    return vec3<f32>(0.0);
}

fn graph_cut(own: f32) -> f32 {
    return own;
}
