struct CameraUniforms {
    view_proj: mat4x4<f32>,
    light_dir: vec4<f32>,
    camera_pos: vec4<f32>,
    brush_pos_radius: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u_cam: CameraUniforms;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = u_cam.view_proj * vec4<f32>(in.position, 1.0);
    out.world_pos = in.position;
    out.world_normal = in.normal;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let n = normalize(in.world_normal);
    let l = normalize(u_cam.light_dir.xyz);
    let v = normalize(u_cam.camera_pos.xyz - in.world_pos);
    let h = normalize(l + v);

    let ndl = max(dot(n, l), 0.0);
    let fill = max(dot(n, normalize(vec3<f32>(-0.5, 0.35, -0.6))), 0.0) * 0.25;
    let spec = pow(max(dot(n, h), 0.0), 36.0) * 0.28;
    let rim = pow(1.0 - max(dot(n, v), 0.0), 3.0) * 0.14;

    // Warm terracotta sculpt clay base with subtle height modulation
    let clay_base = vec3<f32>(0.68, 0.44, 0.35);
    let height_tint = clamp(in.world_pos.y * 0.6, -0.15, 0.25);
    let albedo = clay_base + vec3<f32>(height_tint * 0.45, height_tint * 0.30, height_tint * 0.22);

    var color = albedo * (0.14 + ndl * 0.86 + fill) + vec3<f32>(spec + rim * 0.6);

    let brush_r = u_cam.brush_pos_radius.w;
    if brush_r > 0.0 {
        let dist = length(in.world_pos - u_cam.brush_pos_radius.xyz);
        let ring = 1.0 - smoothstep(0.0, brush_r * 0.06, abs(dist - brush_r));
        color = mix(color, vec3<f32>(0.95, 0.85, 0.35), ring * 0.55);
    }

    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
