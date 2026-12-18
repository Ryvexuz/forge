#![cfg(feature = "openusd")]

use scene::math::Vec3;
use scene::openusd_bridge::UsdLoadOptions;
use scene::scene::Scene;
use scene::usd_backend::{
    PixarNativeUsdBackend, PureRustUsdBackend, UsdBackend, UsdBackendError, UsdBackendKind,
    UsdRenderScene,
};
use scene::{
    SkinnedMeshResult, UsdSkelEvalOptions, UsdSkelMethod, evaluate_skinned_mesh,
    evaluate_skinned_scene,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PARITY_TOL: f32 = 1e-5;
const ANALYTICAL_TOL: f32 = 1e-4;
const TUBE_RADIUS: f64 = 0.5;
const TUBE_SIDES: usize = 8;
const TUBE_RINGS: usize = 5;
const TUBE_APEX_IDX: usize = TUBE_SIDES * TUBE_RINGS; // 40

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct CleanupDir(PathBuf);

impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_test_dir(prefix: &str) -> CleanupDir {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "broadsword_usd_skel_eval_{prefix}_{}_{}_{}",
        std::process::id(),
        nanos,
        seq
    ));
    fs::create_dir_all(&dir).expect("create temp test dir");
    CleanupDir(dir)
}

/// Load a USD stage through BOTH `PixarNativeUsdBackend::new(true)` and
/// `PureRustUsdBackend::new(true)` (enabling `extract_skel_time_samples`).
///
/// Fails hard if the staged native OpenUSD library/bridge is not available —
/// never skips or silently falls back.
fn load_both_backends(usda_path: &Path) -> (UsdRenderScene, UsdRenderScene) {
    let native_backend = PixarNativeUsdBackend::new(true);
    let native_caps = native_backend.capabilities();
    assert!(
        native_caps.available,
        "PixarNativeUsdBackend must load staged OpenUSD 26.08 + libpxr_usd_c_bridge (set FORGE_NATIVE_ROOT); got: {}",
        native_caps.backend_version
    );

    let rust_backend = PureRustUsdBackend::new(true);
    assert!(
        rust_backend.capabilities().available,
        "PureRustUsdBackend must be available"
    );

    let load_opts = UsdLoadOptions::default();
    let native_scene = native_backend
        .load_render_scene(usda_path, &load_opts)
        .expect("PixarNativeUsdBackend::load_render_scene");
    let rust_scene = rust_backend
        .load_render_scene(usda_path, &load_opts)
        .expect("PureRustUsdBackend::load_render_scene");

    assert_eq!(native_scene.backend, UsdBackendKind::PixarNative);
    assert_eq!(rust_scene.backend, UsdBackendKind::PureRust);
    assert!(
        native_scene.metrics.composition_errors.is_empty(),
        "PixarNative composition errors: {:?}",
        native_scene.metrics.composition_errors
    );
    assert!(
        rust_scene.metrics.composition_errors.is_empty(),
        "PureRust composition errors: {:?}",
        rust_scene.metrics.composition_errors
    );

    (native_scene, rust_scene)
}

/// Bind-space coordinates for the 41-vertex 5-ring x 8-sided cylinder + tip apex along +Y:
/// - Ring 0 (y = 0.0): v0..v7   -> 100% Root
/// - Ring 1 (y = 0.5): v8..v15  ->  75% Root,  25% Root/Tip
/// - Ring 2 (y = 1.0): v16..v23 ->  50% Root,  50% Root/Tip (elbow cross-section)
/// - Ring 3 (y = 1.5): v24..v31 ->  25% Root,  75% Root/Tip
/// - Ring 4 (y = 2.0): v32..v39 -> 100% Root/Tip
/// - Apex   (y = 2.0): v40      -> (0.0, 2.0, 0.0), 100% Root/Tip
fn tube_bind_points() -> Vec<[f64; 3]> {
    let mut pts = Vec::with_capacity(TUBE_APEX_IDX + 1);
    for ring in 0..TUBE_RINGS {
        let y = ring as f64 * 0.5;
        for side in 0..TUBE_SIDES {
            // Angle stepping clockwise in XZ looking from +Y (CCW outward around +Y):
            // (r, y, 0) -> (r*cos, y, -r*sin) so (v1 - v0) x (v_up - v0) points radially outward.
            let theta = (side as f64) * std::f64::consts::TAU / (TUBE_SIDES as f64);
            pts.push([TUBE_RADIUS * theta.cos(), y, -TUBE_RADIUS * theta.sin()]);
        }
    }
    pts.push([0.0, 2.0, 0.0]);
    pts
}

/// Inverse of the non-identity `geomBindTransform` `G = T(1.5, 0.5, -0.75) * R_x(+90 deg)`:
/// `G * (x, y, z) = (x + 1.5, -z + 0.5, y - 0.75)`, so
/// `G^-1 * (bx, by, bz) = (bx - 1.5, bz + 0.75, 0.5 - by)`.
fn tube_bind_to_local(p_bind: [f64; 3]) -> [f64; 3] {
    [p_bind[0] - 1.5, p_bind[2] + 0.75, 0.5 - p_bind[1]]
}

/// Bind-space coordinates for the 4-vertex rigid tetrahedron attached to `Root/Tip`.
fn rigid_cap_bind_points() -> [[f64; 3]; 4] {
    [
        [0.0, 2.0, 0.0],
        [0.4, 2.0, 0.0],
        [0.0, 2.0, -0.4],
        [0.0, 2.4, 0.0],
    ]
}

/// Inverse of the rigid cap's non-identity `geomBindTransform` `T(0.25, -0.5, 1.0)`.
fn rigid_cap_bind_to_local(p_bind: [f64; 3]) -> [f64; 3] {
    [p_bind[0] - 0.25, p_bind[1] + 0.5, p_bind[2] - 1.0]
}

fn format_points_usda(points: &[[f64; 3]]) -> String {
    let items: Vec<String> = points
        .iter()
        .map(|p| format!("({:.8}, {:.8}, {:.8})", p[0], p[1], p[2]))
        .collect();
    format!("[{}]", items.join(", "))
}

fn format_i32_array(vals: &[i32]) -> String {
    let items: Vec<String> = vals.iter().map(ToString::to_string).collect();
    format!("[{}]", items.join(", "))
}

fn format_f32_array(vals: &[f32]) -> String {
    let items: Vec<String> = vals.iter().map(|v| format!("{v}")).collect();
    format!("[{}]", items.join(", "))
}

/// Author a real `.usda` animated 2-joint rig:
/// - Skeleton `/World/Actor/Rig` with `joints = ["Root", "Root/Tip"]`,
///   `Root` at `(0, 0, 0)`, `Root/Tip` at `(0, 1, 0)`.
/// - Animation `/World/Actor/Anim` with keyframes at `t = 0` (rest) and `t = 24`:
///   * `Root` bends +90 deg around +Z (`quatf (cos 45, 0, 0, sin 45)`).
///   * `Root/Tip` twists +180 deg locally around +Y (`quatf (0, 0, 1, 0)`).
///   * Thus at `t = 24`, the rig undergoes a 90 deg bend plus 180 deg twist, and
///     at `t = 12` (with no authored keyframe) the evaluator must interpolate.
/// - Three skinned meshes with non-identity `geomBindTransform` and permuted
///   `skel:joints = ["Root/Tip", "Root"]`:
///   * `/World/Actor/TubeLbs` (`classicLinear`, also authoring `skel:blendShapes`)
///   * `/World/Actor/TubeDqs` (`dualQuaternion`)
///   * `/World/Actor/RigidCap` (constant-weight `is_rigidly_deformed` tetrahedron)
/// - One unskinned static mesh `/World/StaticProp` to verify `evaluate_skinned_scene`
///   leaves unskinned meshes untouched.
fn build_animated_rig_usda() -> String {
    let tube_local: Vec<[f64; 3]> = tube_bind_points()
        .into_iter()
        .map(tube_bind_to_local)
        .collect();
    let tube_points_str = format_points_usda(&tube_local);

    let rigid_local: Vec<[f64; 3]> = rigid_cap_bind_points()
        .into_iter()
        .map(rigid_cap_bind_to_local)
        .collect();
    let rigid_points_str = format_points_usda(&rigid_local);

    // Permuted joint order on all skinned meshes:
    //   local index 0 -> "Root/Tip"
    //   local index 1 -> "Root"
    let ring_tip_weights: [f32; TUBE_RINGS] = [0.0, 0.25, 0.5, 0.75, 1.0];
    let mut joint_indices_vec = Vec::with_capacity((TUBE_APEX_IDX + 1) * 2);
    let mut joint_weights_vec = Vec::with_capacity((TUBE_APEX_IDX + 1) * 2);
    for &w_tip in &ring_tip_weights {
        let w_root = 1.0 - w_tip;
        for _ in 0..TUBE_SIDES {
            joint_indices_vec.push(1); // "Root"
            joint_indices_vec.push(0); // "Root/Tip"
            joint_weights_vec.push(w_root);
            joint_weights_vec.push(w_tip);
        }
    }
    // Tip apex (v40): 100% "Root/Tip" (local index 0)
    joint_indices_vec.push(0);
    joint_indices_vec.push(1);
    joint_weights_vec.push(1.0);
    joint_weights_vec.push(0.0);

    let joint_indices = format_i32_array(&joint_indices_vec);
    let joint_weights = format_f32_array(&joint_weights_vec);

    // Outward-facing CCW quads for the 4 side strips + 8 tip cap triangles.
    let mut face_counts_vec = Vec::new();
    let mut face_indices_vec = Vec::new();
    for ring in 0..(TUBE_RINGS - 1) {
        let base0 = (ring * TUBE_SIDES) as i32;
        let base1 = ((ring + 1) * TUBE_SIDES) as i32;
        for side in 0..TUBE_SIDES {
            let s0 = side as i32;
            let s1 = ((side + 1) % TUBE_SIDES) as i32;
            face_counts_vec.push(4);
            face_indices_vec.extend_from_slice(&[base0 + s0, base0 + s1, base1 + s1, base1 + s0]);
        }
    }
    let top_base = ((TUBE_RINGS - 1) * TUBE_SIDES) as i32;
    let apex = TUBE_APEX_IDX as i32;
    for side in 0..TUBE_SIDES {
        let s0 = side as i32;
        let s1 = ((side + 1) % TUBE_SIDES) as i32;
        face_counts_vec.push(3);
        face_indices_vec.extend_from_slice(&[top_base + s0, top_base + s1, apex]);
    }
    let face_counts = format_i32_array(&face_counts_vec);
    let face_indices = format_i32_array(&face_indices_vec);

    // cos(45 deg) = sin(45 deg) = sqrt(2) / 2
    let half_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;

    format!(
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = 0
    endTimeCode = 24
    timeCodesPerSecond = 24
)

def Xform "World"
{{
    def Mesh "StaticProp"
    {{
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(3.0, 0.0, 0.0), (4.0, 0.0, 0.0), (3.0, 1.0, 0.0)]
    }}

    def SkelRoot "Actor"
    {{
        def Skeleton "Rig" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            uniform token[] joints = ["Root", "Root/Tip"]
            uniform matrix4d[] bindTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            uniform matrix4d[] restTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            rel skel:animationSource = </World/Actor/Anim>
        }}

        def SkelAnimation "Anim"
        {{
            uniform token[] joints = ["Root", "Root/Tip"]
            uniform token[] blendShapes = ["FlexBicep", "TwistCorrective"]
            float3[] translations.timeSamples = {{
                0: [(0, 0, 0), (0, 1, 0)],
                24: [(0, 0, 0), (0, 1, 0)],
            }}
            quatf[] rotations.timeSamples = {{
                0: [(1, 0, 0, 0), (1, 0, 0, 0)],
                24: [({half_sqrt2:.9}, 0, 0, {half_sqrt2:.9}), (0, 0, 1, 0)],
            }}
            half3[] scales.timeSamples = {{
                0: [(1, 1, 1), (1, 1, 1)],
                24: [(1, 1, 1), (1, 1, 1)],
            }}
            float[] blendShapeWeights.timeSamples = {{
                0: [0.0, 0.0],
                24: [0.5, 1.0],
            }}
        }}

        def Mesh "TubeLbs" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            int[] faceVertexCounts = {face_counts}
            int[] faceVertexIndices = {face_indices}
            point3f[] points = {tube_points_str}
            uniform token[] skel:joints = ["Root/Tip", "Root"]
            uniform token[] skel:blendShapes = ["FlexBicep", "TwistCorrective"]
            uniform token primvars:skel:skinningMethod = "classicLinear"
            matrix4d primvars:skel:geomBindTransform = (
                (1, 0, 0, 0),
                (0, 0, 1, 0),
                (0, -1, 0, 0),
                (1.5, 0.5, -0.75, 1)
            )
            int[] primvars:skel:jointIndices = {joint_indices} (
                elementSize = 2
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = {joint_weights} (
                elementSize = 2
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/Actor/Rig>
        }}

        def Mesh "TubeDqs" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            int[] faceVertexCounts = {face_counts}
            int[] faceVertexIndices = {face_indices}
            point3f[] points = {tube_points_str}
            uniform token[] skel:joints = ["Root/Tip", "Root"]
            uniform token primvars:skel:skinningMethod = "dualQuaternion"
            matrix4d primvars:skel:geomBindTransform = (
                (1, 0, 0, 0),
                (0, 0, 1, 0),
                (0, -1, 0, 0),
                (1.5, 0.5, -0.75, 1)
            )
            int[] primvars:skel:jointIndices = {joint_indices} (
                elementSize = 2
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = {joint_weights} (
                elementSize = 2
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/Actor/Rig>
        }}

        def Mesh "RigidCap" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            int[] faceVertexCounts = [3, 3, 3, 3]
            int[] faceVertexIndices = [0, 2, 1, 0, 1, 3, 1, 2, 3, 2, 0, 3]
            point3f[] points = {rigid_points_str}
            uniform token[] skel:joints = ["Root/Tip", "Root"]
            uniform token primvars:skel:skinningMethod = "classicLinear"
            matrix4d primvars:skel:geomBindTransform = (
                (1, 0, 0, 0),
                (0, 1, 0, 0),
                (0, 0, 1, 0),
                (0.25, -0.5, 1.0, 1)
            )
            int[] primvars:skel:jointIndices = [0] (
                elementSize = 1
                interpolation = "constant"
            )
            float[] primvars:skel:jointWeights = [1.0] (
                elementSize = 1
                interpolation = "constant"
            )
            rel skel:skeleton = </World/Actor/Rig>
        }}
    }}
}}
"#
    )
}

/// Author a second real `.usda` rig with negative and positive time codes
/// (`t = -10`, `-2`, `+4`) to verify `f64::total_cmp` time-sample ordering
/// (even though `openusd_bridge.rs` stores `f64::to_bits()` in a `BTreeSet<u64>`,
/// which yields `[4.0, -2.0, -10.0]`) and endpoint clamping.
fn build_negative_time_rig_usda() -> String {
    let q40_w = (20.0_f64.to_radians()).cos();
    let q40_z = (20.0_f64.to_radians()).sin();
    let q100_w = (50.0_f64.to_radians()).cos();
    let q100_z = (50.0_f64.to_radians()).sin();

    format!(
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = -10
    endTimeCode = 4
    timeCodesPerSecond = 24
)

def Xform "World"
{{
    def SkelRoot "NegActor"
    {{
        def Skeleton "Rig" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            uniform token[] joints = ["Root", "Root/Arm"]
            uniform matrix4d[] bindTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            uniform matrix4d[] restTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            rel skel:animationSource = </World/NegActor/Anim>
        }}

        def SkelAnimation "Anim"
        {{
            uniform token[] joints = ["Root", "Root/Arm"]
            float3[] translations.timeSamples = {{
                -10: [(0, 0, 0), (0, 1, 0)],
                -2: [(0, 0, 0), (0, 2, 0)],
                4: [(0, 0, 0), (0, 5, 0)],
            }}
            quatf[] rotations.timeSamples = {{
                -10: [(1, 0, 0, 0), (1, 0, 0, 0)],
                -2: [(1, 0, 0, 0), ({q40_w:.9}, 0, 0, {q40_z:.9})],
                4: [(1, 0, 0, 0), ({q100_w:.9}, 0, 0, {q100_z:.9})],
            }}
            half3[] scales.timeSamples = {{
                -10: [(1, 1, 1), (1, 1, 1)],
                -2: [(1, 1, 1), (1, 1, 1)],
                4: [(1, 1, 1), (1, 1, 1)],
            }}
        }}

        def Mesh "Blade" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            int[] faceVertexCounts = [3]
            int[] faceVertexIndices = [0, 1, 2]
            point3f[] points = [(0, 1, 0), (1, 1, 0), (0, 2, 0)]
            uniform token primvars:skel:skinningMethod = "classicLinear"
            int[] primvars:skel:jointIndices = [1, 1, 1] (
                elementSize = 1
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = [1, 1, 1] (
                elementSize = 1
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/NegActor/Rig>
        }}
    }}
}}
"#
    )
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn len3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn rot_z_f64(angle_rad: f64, p: [f64; 3]) -> [f32; 3] {
    let c = angle_rad.cos();
    let s = angle_rad.sin();
    [
        (c * p[0] - s * p[1]) as f32,
        (s * p[0] + c * p[1]) as f32,
        p[2] as f32,
    ]
}

fn assert_vec3_near(actual: [f32; 3], expected: [f32; 3], tol: f32, ctx: &str) {
    let d = dist3(actual, expected);
    assert!(
        d <= tol,
        "{ctx}: actual={actual:?} expected={expected:?} dist={d:e} > {tol:e}"
    );
}

fn assert_positions_parity(native: &[[f32; 3]], rust: &[[f32; 3]], tol: f32, ctx: &str) {
    assert_eq!(native.len(), rust.len(), "{ctx}: vertex count mismatch");
    let mut max_d = 0.0_f32;
    let mut worst_idx = 0usize;
    for (i, (&np, &rp)) in native.iter().zip(rust.iter()).enumerate() {
        for axis in 0..3 {
            assert!(
                np[axis].is_finite() && rp[axis].is_finite(),
                "{ctx}: non-finite vertex at index {i}: native={np:?} rust={rp:?}"
            );
        }
        let d = dist3(np, rp);
        if d > max_d {
            max_d = d;
            worst_idx = i;
        }
    }
    assert!(
        max_d < tol,
        "{ctx}: PixarNative vs PureRust max vertex diff {max_d:e} >= {tol:e} at vertex {worst_idx} (native={:?}, rust={:?})",
        native[worst_idx],
        rust[worst_idx]
    );
}

/// Independent reference computation for area-weighted vertex normals.
fn compute_reference_area_weighted_normals(
    positions: &[[f32; 3]],
    triangle_indices: &[u32],
) -> Vec<[f32; 3]> {
    let mut acc = vec![[0.0_f64; 3]; positions.len()];
    for tri in triangle_indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        let p0 = positions[i0];
        let p1 = positions[i1];
        let p2 = positions[i2];
        let e1 = [
            f64::from(p1[0]) - f64::from(p0[0]),
            f64::from(p1[1]) - f64::from(p0[1]),
            f64::from(p1[2]) - f64::from(p0[2]),
        ];
        let e2 = [
            f64::from(p2[0]) - f64::from(p0[0]),
            f64::from(p2[1]) - f64::from(p0[1]),
            f64::from(p2[2]) - f64::from(p0[2]),
        ];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &idx in &[i0, i1, i2] {
            acc[idx][0] += n[0];
            acc[idx][1] += n[1];
            acc[idx][2] += n[2];
        }
    }
    acc.into_iter()
        .map(|v| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l > 1e-12 {
                [(v[0] / l) as f32, (v[1] / l) as f32, (v[2] / l) as f32]
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect()
}

fn assert_normals_valid(
    res: &SkinnedMeshResult,
    scene: &UsdRenderScene,
    mesh_path: &str,
    ctx: &str,
) {
    let mesh = scene
        .meshes
        .iter()
        .find(|m| m.path == mesh_path)
        .unwrap_or_else(|| panic!("{ctx}: missing mesh {mesh_path}"));
    assert_eq!(
        res.normals.len(),
        res.positions.len(),
        "{ctx}: normals len != positions len"
    );

    let ref_normals =
        compute_reference_area_weighted_normals(&res.positions, &mesh.triangle_indices);
    for (i, (&n, &n_ref)) in res.normals.iter().zip(ref_normals.iter()).enumerate() {
        assert!(
            n[0].is_finite() && n[1].is_finite() && n[2].is_finite(),
            "{ctx}: non-finite normal at v{i}: {n:?}"
        );
        let l = len3(n);
        assert!(
            (l - 1.0).abs() < 1e-4,
            "{ctx}: non-unit normal at v{i}: {n:?} (len={l})"
        );
        let cos_angle = dot3(n, n_ref);
        assert!(
            cos_angle > 0.999,
            "{ctx}: normal orientation mismatch at v{i}: got={n:?} expected={n_ref:?} dot={cos_angle}"
        );
    }
}

#[test]
fn dual_backend_animated_2joint_rig_lbs_dqs_rigid_parity_and_analytical_checks() {
    let dir = temp_test_dir("animated_2joint_rig");
    let usda_path = dir.0.join("animated_2joint_rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write animated_2joint_rig.usda");

    let (native_scene, rust_scene) = load_both_backends(&usda_path);

    // Verify both backends extracted the skeleton, animation track, and all 3 bindings
    // (including permuted joint_order, non-identity geomBindTransform, blendShapes, and rigid flag).
    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        assert_eq!(sc.skeletons.len(), 1, "{label}: expected 1 skeleton");
        assert_eq!(sc.skel_tracks.len(), 1, "{label}: expected 1 skel track");
        assert_eq!(
            sc.skel_tracks[0].time_samples.len(),
            2,
            "{label}: expected 2 authored time samples (t=0, t=24)"
        );
        assert_eq!(
            sc.skinned_bindings.len(),
            3,
            "{label}: expected 3 skinned bindings (TubeLbs, TubeDqs, RigidCap)"
        );

        let lbs_bind = sc
            .skinned_bindings
            .iter()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .expect("TubeLbs binding");
        assert_eq!(
            lbs_bind.joint_order.as_deref(),
            Some(&["Root/Tip".to_owned(), "Root".to_owned()][..]),
            "{label}: TubeLbs permuted joint_order"
        );
        assert_eq!(lbs_bind.skinning_method, "classicLinear");
        assert!(!lbs_bind.is_rigidly_deformed);
        assert_eq!(
            lbs_bind.blend_shapes,
            vec!["FlexBicep".to_owned(), "TwistCorrective".to_owned()],
            "{label}: TubeLbs blend_shapes"
        );

        let dqs_bind = sc
            .skinned_bindings
            .iter()
            .find(|b| b.mesh_path == "/World/Actor/TubeDqs")
            .expect("TubeDqs binding");
        assert_eq!(dqs_bind.skinning_method, "dualQuaternion");
        assert!(!dqs_bind.is_rigidly_deformed);

        let rigid_bind = sc
            .skinned_bindings
            .iter()
            .find(|b| b.mesh_path == "/World/Actor/RigidCap")
            .expect("RigidCap binding");
        assert!(
            rigid_bind.is_rigidly_deformed,
            "{label}: RigidCap must have is_rigidly_deformed=true"
        );
        assert_eq!(rigid_bind.influences_per_component, 1);
    }

    let opts = UsdSkelEvalOptions::default();
    assert_eq!(opts.method, UsdSkelMethod::FromBinding);

    let tube_bind = tube_bind_points();
    let rigid_bind = rigid_cap_bind_points();

    // =========================================================================
    // 1. Cross-backend parity (< 1e-5) across LBS, DQS, Rigid at t = 0, 12, 24
    //    plus valid area-weighted normals and unapplied_blend_shapes reporting.
    // =========================================================================
    for &t in &[0.0_f64, 12.0, 24.0] {
        for mesh_path in [
            "/World/Actor/TubeLbs",
            "/World/Actor/TubeDqs",
            "/World/Actor/RigidCap",
        ] {
            let nat = evaluate_skinned_mesh(&native_scene, mesh_path, t, &opts)
                .unwrap_or_else(|e| panic!("PixarNative eval {mesh_path} @ t={t}: {e}"));
            let rus = evaluate_skinned_mesh(&rust_scene, mesh_path, t, &opts)
                .unwrap_or_else(|e| panic!("PureRust eval {mesh_path} @ t={t}: {e}"));

            assert_positions_parity(
                &nat.positions,
                &rus.positions,
                PARITY_TOL,
                &format!("{mesh_path} @ t={t}"),
            );
            assert_normals_valid(
                &nat,
                &native_scene,
                mesh_path,
                &format!("PixarNative {mesh_path} @ t={t}"),
            );
            assert_normals_valid(
                &rus,
                &rust_scene,
                mesh_path,
                &format!("PureRust {mesh_path} @ t={t}"),
            );

            if mesh_path == "/World/Actor/TubeLbs" {
                let expected_bs = vec!["FlexBicep".to_owned(), "TwistCorrective".to_owned()];
                assert_eq!(nat.unapplied_blend_shapes, expected_bs);
                assert_eq!(rus.unapplied_blend_shapes, expected_bs);
            } else {
                assert!(nat.unapplied_blend_shapes.is_empty());
                assert!(rus.unapplied_blend_shapes.is_empty());
            }
        }
    }

    // =========================================================================
    // 2. Analytical checks at t = 0 (rest pose): G * p_local == p_bind
    // =========================================================================
    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        let lbs0 = evaluate_skinned_mesh(sc, "/World/Actor/TubeLbs", 0.0, &opts).unwrap();
        let dqs0 = evaluate_skinned_mesh(sc, "/World/Actor/TubeDqs", 0.0, &opts).unwrap();
        for (i, &bp) in tube_bind.iter().enumerate() {
            let expected = [bp[0] as f32, bp[1] as f32, bp[2] as f32];
            assert_vec3_near(
                lbs0.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeLbs t=0 v{i}"),
            );
            assert_vec3_near(
                dqs0.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeDqs t=0 v{i}"),
            );
        }
        // Tip apex normal at rest points strictly along +Y.
        assert_vec3_near(
            lbs0.normals[TUBE_APEX_IDX],
            [0.0, 1.0, 0.0],
            1e-4,
            &format!("{label} TubeLbs t=0 tip normal"),
        );
        assert_vec3_near(
            dqs0.normals[TUBE_APEX_IDX],
            [0.0, 1.0, 0.0],
            1e-4,
            &format!("{label} TubeDqs t=0 tip normal"),
        );

        let rigid0 = evaluate_skinned_mesh(sc, "/World/Actor/RigidCap", 0.0, &opts).unwrap();
        for (i, &bp) in rigid_bind.iter().enumerate() {
            let expected = [bp[0] as f32, bp[1] as f32, bp[2] as f32];
            assert_vec3_near(
                rigid0.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} RigidCap t=0 v{i}"),
            );
        }
    }

    // =========================================================================
    // 3. Exact analytical 90-degree-rotated tip & ring coordinates at t = 24
    //    AND DQS cross-section radius preservation vs LBS candy-wrapper pinch!
    //
    //    At t = 24:
    //    - Root skinning transform:     M_0(24) = R_z(+90 deg):        (x, y, z) -> (-y,  x,  z)
    //    - Root/Tip skinning transform: M_1(24) = R_z(+90) * R_y(180): (x, y, z) -> (-y, -x, -z)
    // =========================================================================
    let ring1_start = TUBE_SIDES;
    let ring2_start = 2 * TUBE_SIDES;
    let ring3_start = 3 * TUBE_SIDES;
    let ring4_start = 4 * TUBE_SIDES;

    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        let lbs24 = evaluate_skinned_mesh(sc, "/World/Actor/TubeLbs", 24.0, &opts).unwrap();
        let dqs24 = evaluate_skinned_mesh(sc, "/World/Actor/TubeDqs", 24.0, &opts).unwrap();
        let rigid24 = evaluate_skinned_mesh(sc, "/World/Actor/RigidCap", 24.0, &opts).unwrap();

        // Exact 90-degree-rotated tip apex: (0, 2, 0) -> (-2, 0, 0).
        assert_vec3_near(
            lbs24.positions[TUBE_APEX_IDX],
            [-2.0, 0.0, 0.0],
            ANALYTICAL_TOL,
            &format!("{label} TubeLbs t=24 tip"),
        );
        assert_vec3_near(
            dqs24.positions[TUBE_APEX_IDX],
            [-2.0, 0.0, 0.0],
            ANALYTICAL_TOL,
            &format!("{label} TubeDqs t=24 tip"),
        );
        assert_vec3_near(
            rigid24.positions[0],
            [-2.0, 0.0, 0.0],
            ANALYTICAL_TOL,
            &format!("{label} RigidCap t=24 tip"),
        );

        // Tip normal rotates from +Y to -X under 90-deg Z bend + 180-deg Y twist.
        assert_vec3_near(
            lbs24.normals[TUBE_APEX_IDX],
            [-1.0, 0.0, 0.0],
            1e-4,
            &format!("{label} TubeLbs t=24 tip normal"),
        );
        assert_vec3_near(
            dqs24.normals[TUBE_APEX_IDX],
            [-1.0, 0.0, 0.0],
            1e-4,
            &format!("{label} TubeDqs t=24 tip normal"),
        );

        // Base ring (Ring 0, 100% Root): M_0(24) maps (x, y, z) -> (-y, x, z).
        for (i, &bp) in tube_bind[0..TUBE_SIDES].iter().enumerate() {
            let expected = [-bp[1] as f32, bp[0] as f32, bp[2] as f32];
            assert_vec3_near(
                lbs24.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeLbs t=24 base v{i}"),
            );
            assert_vec3_near(
                dqs24.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeDqs t=24 base v{i}"),
            );
        }

        // Tip ring (Ring 4, 100% Root/Tip): M_1(24) maps (x, y, z) -> (-y, -x, -z).
        for offset in 0..TUBE_SIDES {
            let idx = ring4_start + offset;
            let bp = tube_bind[idx];
            let expected = [-bp[1] as f32, -bp[0] as f32, -bp[2] as f32];
            assert_vec3_near(
                lbs24.positions[idx],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeLbs t=24 tip ring v{idx}"),
            );
            assert_vec3_near(
                dqs24.positions[idx],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeDqs t=24 tip ring v{idx}"),
            );
        }

        // RigidCap (constant weight 1.0 on Root/Tip): every vertex obeys (-y, -x, -z)
        // and all 6 pairwise edge lengths are strictly preserved.
        for (i, &bp) in rigid_bind.iter().enumerate() {
            let expected = [-bp[1] as f32, -bp[0] as f32, -bp[2] as f32];
            assert_vec3_near(
                rigid24.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} RigidCap t=24 v{i}"),
            );
        }
        for i in 0..4 {
            for j in (i + 1)..4 {
                let rest_len = dist3(
                    [
                        rigid_bind[i][0] as f32,
                        rigid_bind[i][1] as f32,
                        rigid_bind[i][2] as f32,
                    ],
                    [
                        rigid_bind[j][0] as f32,
                        rigid_bind[j][1] as f32,
                        rigid_bind[j][2] as f32,
                    ],
                );
                let def_len = dist3(rigid24.positions[i], rigid24.positions[j]);
                assert!(
                    (def_len - rest_len).abs() < ANALYTICAL_TOL,
                    "{label} RigidCap edge ({i},{j}) length changed: rest={rest_len} deformed={def_len}"
                );
            }
        }

        // Cross-section radius preservation (DQS) vs candy-wrapper pinch (LBS) at 180-deg twist:
        // - Ring 2 (y=1.0, 50/50): center=(-1,0,0), LBS radius = 0.0,  DQS radius = 0.5
        // - Ring 1 (y=0.5, 75/25): center=(-0.5,0,0), LBS radius = 0.25, DQS radius = 0.5
        // - Ring 3 (y=1.5, 25/75): center=(-1.5,0,0), LBS radius = 0.25, DQS radius = 0.5
        for (ring_name, start, center_x, expected_lbs_r) in [
            ("Ring1(75/25)", ring1_start, -0.5_f32, 0.25_f32),
            ("Ring2(50/50)", ring2_start, -1.0_f32, 0.0_f32),
            ("Ring3(25/75)", ring3_start, -1.5_f32, 0.25_f32),
        ] {
            let center = [center_x, 0.0, 0.0];
            for offset in 0..TUBE_SIDES {
                let idx = start + offset;
                let lbs_p = lbs24.positions[idx];
                let dqs_p = dqs24.positions[idx];

                assert!(
                    (lbs_p[0] - center[0]).abs() < ANALYTICAL_TOL,
                    "{label} LBS {ring_name} v{idx} x={} != {center_x}",
                    lbs_p[0]
                );
                assert!(
                    (dqs_p[0] - center[0]).abs() < ANALYTICAL_TOL,
                    "{label} DQS {ring_name} v{idx} x={} != {center_x}",
                    dqs_p[0]
                );

                let r_lbs = dist3(lbs_p, center);
                let r_dqs = dist3(dqs_p, center);
                assert!(
                    (r_lbs - expected_lbs_r).abs() < ANALYTICAL_TOL,
                    "{label} LBS {ring_name} v{idx}: expected candy-wrapper pinched radius {expected_lbs_r}, got {r_lbs}"
                );
                assert!(
                    (r_dqs - TUBE_RADIUS as f32).abs() < ANALYTICAL_TOL,
                    "{label} DQS {ring_name} v{idx}: expected preserved radius {TUBE_RADIUS}, got {r_dqs}"
                );
            }
        }
    }

    // =========================================================================
    // 4. Midpoint interpolation at t = 12 (between t = 0 and t = 24):
    //    - Root rotates +45 deg around Z
    //    - Root/Tip twists +-90 deg locally around Y
    //    - Tip apex (0, 2, 0) lands unambiguously at (-sqrt(2), sqrt(2), 0)
    //    - Base ring (Ring 0) matches exact R_z(45 deg) * p_bind
    //    - Elbow ring (Ring 2, 50/50) center is (-sqrt(2)/2, sqrt(2)/2, 0):
    //      DQS preserves exact radius 0.5 while LBS shrinks to 0.5 / sqrt(2)
    // =========================================================================
    let angle_45 = std::f64::consts::FRAC_PI_4;
    let sqrt2 = std::f64::consts::SQRT_2;
    let half_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
    let elbow_center_12 = [-half_sqrt2 as f32, half_sqrt2 as f32, 0.0];
    let bone_axis_12 = [-half_sqrt2 as f32, half_sqrt2 as f32, 0.0];

    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        let lbs12 = evaluate_skinned_mesh(sc, "/World/Actor/TubeLbs", 12.0, &opts).unwrap();
        let dqs12 = evaluate_skinned_mesh(sc, "/World/Actor/TubeDqs", 12.0, &opts).unwrap();
        let rigid12 = evaluate_skinned_mesh(sc, "/World/Actor/RigidCap", 12.0, &opts).unwrap();

        // Exact analytical midpoint tip: R_z(45 deg) * (0, 2, 0) = (-sqrt(2), sqrt(2), 0).
        let expected_tip_12 = [-sqrt2 as f32, sqrt2 as f32, 0.0];
        assert_vec3_near(
            lbs12.positions[TUBE_APEX_IDX],
            expected_tip_12,
            ANALYTICAL_TOL,
            &format!("{label} TubeLbs t=12 tip"),
        );
        assert_vec3_near(
            dqs12.positions[TUBE_APEX_IDX],
            expected_tip_12,
            ANALYTICAL_TOL,
            &format!("{label} TubeDqs t=12 tip"),
        );
        assert_vec3_near(
            rigid12.positions[0],
            expected_tip_12,
            ANALYTICAL_TOL,
            &format!("{label} RigidCap t=12 tip"),
        );

        // Base ring (100% Root) obeys exact R_z(45 deg).
        for (i, &bp) in tube_bind[0..TUBE_SIDES].iter().enumerate() {
            let expected = rot_z_f64(angle_45, bp);
            assert_vec3_near(
                lbs12.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeLbs t=12 base v{i}"),
            );
            assert_vec3_near(
                dqs12.positions[i],
                expected,
                ANALYTICAL_TOL,
                &format!("{label} TubeDqs t=12 base v{i}"),
            );
        }

        // Elbow ring (Ring 2) at t = 12 (90 deg twist between Root and Root/Tip):
        // - DQS preserves cross-section radius = 0.5
        // - LBS pinches cross-section radius to 0.5 * cos(45 deg) = 0.5 * sqrt(2)/2 ~= 0.35355
        let expected_lbs_r12 = (TUBE_RADIUS * half_sqrt2) as f32;
        for offset in 0..TUBE_SIDES {
            let idx = ring2_start + offset;
            let lbs_rel = sub3(lbs12.positions[idx], elbow_center_12);
            let dqs_rel = sub3(dqs12.positions[idx], elbow_center_12);
            assert!(
                dot3(lbs_rel, bone_axis_12).abs() < ANALYTICAL_TOL,
                "{label} TubeLbs t=12 elbow v{idx} drifted off cross-section plane"
            );
            assert!(
                dot3(dqs_rel, bone_axis_12).abs() < ANALYTICAL_TOL,
                "{label} TubeDqs t=12 elbow v{idx} drifted off cross-section plane"
            );
            let r_lbs = len3(lbs_rel);
            let r_dqs = len3(dqs_rel);
            assert!(
                (r_lbs - expected_lbs_r12).abs() < ANALYTICAL_TOL,
                "{label} TubeLbs t=12 elbow v{idx} radius={r_lbs} expected={expected_lbs_r12}"
            );
            assert!(
                (r_dqs - TUBE_RADIUS as f32).abs() < ANALYTICAL_TOL,
                "{label} TubeDqs t=12 elbow v{idx} radius={r_dqs} expected={TUBE_RADIUS}"
            );
        }

        // RigidCap at t = 12 remains strictly rigid (exact edge lengths + axial apex at 2.4).
        let expected_apex_12 = rot_z_f64(angle_45, [0.0, 2.4, 0.0]);
        assert_vec3_near(
            rigid12.positions[3],
            expected_apex_12,
            ANALYTICAL_TOL,
            &format!("{label} RigidCap t=12 apex"),
        );
        for i in 0..4 {
            for j in (i + 1)..4 {
                let rest_len = dist3(
                    [
                        rigid_bind[i][0] as f32,
                        rigid_bind[i][1] as f32,
                        rigid_bind[i][2] as f32,
                    ],
                    [
                        rigid_bind[j][0] as f32,
                        rigid_bind[j][1] as f32,
                        rigid_bind[j][2] as f32,
                    ],
                );
                let def_len = dist3(rigid12.positions[i], rigid12.positions[j]);
                assert!(
                    (def_len - rest_len).abs() < ANALYTICAL_TOL,
                    "{label} RigidCap t=12 edge ({i},{j}) length mismatch: rest={rest_len} deformed={def_len}"
                );
            }
        }
    }

    // =========================================================================
    // 5. Explicit UsdSkelMethod overrides (ClassicLinear / DualQuaternion)
    // =========================================================================
    let force_lbs = UsdSkelEvalOptions {
        method: UsdSkelMethod::ClassicLinear,
        ..Default::default()
    };
    let force_dqs = UsdSkelEvalOptions {
        method: UsdSkelMethod::DualQuaternion,
        ..Default::default()
    };
    let lbs_natural =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeLbs", 24.0, &opts).unwrap();
    let dqs_forced_lbs =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeDqs", 24.0, &force_lbs).unwrap();
    assert_positions_parity(
        &lbs_natural.positions,
        &dqs_forced_lbs.positions,
        1e-6,
        "ClassicLinear override on TubeDqs matches TubeLbs",
    );

    let dqs_natural =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeDqs", 24.0, &opts).unwrap();
    let lbs_forced_dqs =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeLbs", 24.0, &force_dqs).unwrap();
    assert_positions_parity(
        &dqs_natural.positions,
        &lbs_forced_dqs.positions,
        1e-6,
        "DualQuaternion override on TubeLbs matches TubeDqs",
    );

    // Rigid binding also agrees between ClassicLinear and DualQuaternion overrides.
    let rigid_lbs =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/RigidCap", 24.0, &force_lbs).unwrap();
    let rigid_dqs =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/RigidCap", 24.0, &force_dqs).unwrap();
    assert_positions_parity(
        &rigid_lbs.positions,
        &rigid_dqs.positions,
        1e-5,
        "RigidCap ClassicLinear vs DualQuaternion",
    );
}

#[test]
fn evaluate_skinned_scene_deforms_skinned_meshes_and_preserves_unskinned_geometry() {
    let dir = temp_test_dir("skinned_scene");
    let usda_path = dir.0.join("skinned_scene.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write skinned_scene.usda");

    let (native_scene, rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    for &t in &[0.0_f64, 12.0, 24.0] {
        let nat_static = native_scene.to_scene().expect("native to_scene");
        let rus_static = rust_scene.to_scene().expect("rust to_scene");
        let nat_skinned = evaluate_skinned_scene(&native_scene, t, &opts)
            .unwrap_or_else(|e| panic!("PixarNative evaluate_skinned_scene @ t={t}: {e}"));
        let rus_skinned = evaluate_skinned_scene(&rust_scene, t, &opts)
            .unwrap_or_else(|e| panic!("PureRust evaluate_skinned_scene @ t={t}: {e}"));

        assert_eq!(
            nat_skinned.hierarchy.nodes.len(),
            nat_static.hierarchy.nodes.len()
        );
        assert_eq!(nat_skinned.meshes.len(), nat_static.meshes.len());
        assert_eq!(
            rus_skinned.hierarchy.nodes.len(),
            rus_static.hierarchy.nodes.len()
        );
        assert_eq!(rus_skinned.meshes.len(), rus_static.meshes.len());
        assert_eq!(nat_skinned.meshes.len(), rus_skinned.meshes.len());

        // Verify every mesh in `Scene` matches either `evaluate_skinned_mesh` (for skinned meshes)
        // or `to_scene()` verbatim (for `/World/StaticProp`), with identical triangle indices.
        for (label, usd_sc, static_sc, skin_sc) in [
            ("PixarNative", &native_scene, &nat_static, &nat_skinned),
            ("PureRust", &rust_scene, &rus_static, &rus_skinned),
        ] {
            for (mesh_idx, usd_mesh) in usd_sc.meshes.iter().enumerate() {
                let static_mesh = &static_sc.meshes[mesh_idx];
                let skin_mesh = &skin_sc.meshes[mesh_idx];
                assert_eq!(
                    skin_mesh.indices, static_mesh.indices,
                    "{label} @ t={t}: triangle indices changed for {}",
                    usd_mesh.path
                );

                if usd_mesh.path == "/World/StaticProp" {
                    assert_eq!(
                        skin_mesh.positions, static_mesh.positions,
                        "{label} @ t={t}: unskinned StaticProp positions must be preserved verbatim"
                    );
                } else {
                    let expected = evaluate_skinned_mesh(usd_sc, &usd_mesh.path, t, &opts)
                        .unwrap_or_else(|e| panic!("{label} eval {} @ t={t}: {e}", usd_mesh.path));
                    assert_positions_parity(
                        &skin_mesh.positions,
                        &expected.positions,
                        1e-6,
                        &format!(
                            "{label} evaluate_skinned_scene vs evaluate_skinned_mesh {} @ t={t}",
                            usd_mesh.path
                        ),
                    );
                }
            }
        }

        // Cross-backend parity across every mesh in `Scene::meshes`.
        for (mesh_idx, (nm, rm)) in nat_skinned
            .meshes
            .iter()
            .zip(rus_skinned.meshes.iter())
            .enumerate()
        {
            assert_eq!(
                nm.indices, rm.indices,
                "t={t} mesh {mesh_idx} indices mismatch"
            );
            assert_positions_parity(
                &nm.positions,
                &rm.positions,
                PARITY_TOL,
                &format!("Scene::meshes[{mesh_idx}] @ t={t}"),
            );
        }
    }
}

#[test]
fn negative_time_codes_total_cmp_ordering_and_endpoint_clamping_match_across_backends() {
    let dir = temp_test_dir("negative_times");
    let usda_path = dir.0.join("negative_times.usda");
    fs::write(&usda_path, build_negative_time_rig_usda()).expect("write negative_times.usda");

    let (native_scene, rust_scene) = load_both_backends(&usda_path);

    // Confirm PureRust's raw `f64::to_bits()` extraction indeed yields non-monotonic
    // negative time codes `[4.0, -2.0, -10.0]` while PixarNative yields `[-10.0, -2.0, 4.0]`,
    // proving this test genuinely exercises `f64::total_cmp` re-ordering in the evaluator.
    let rust_raw_times: Vec<f64> = rust_scene.skel_tracks[0]
        .time_samples
        .iter()
        .map(|s| s.time_code)
        .collect();
    let native_raw_times: Vec<f64> = native_scene.skel_tracks[0]
        .time_samples
        .iter()
        .map(|s| s.time_code)
        .collect();
    assert_eq!(native_raw_times, vec![-10.0, -2.0, 4.0]);
    assert_eq!(
        rust_raw_times,
        vec![4.0, -2.0, -10.0],
        "expected PureRust BTreeSet<u64> bits ordering to scramble negative times"
    );

    let opts = UsdSkelEvalOptions::default();

    // Analytical formula for `Root/Arm` (bind at (0, 1, 0), local translation (0, ty, 0),
    // local rotation R_z(theta_deg)):
    //   M_arm * (x, y, z) = (0, ty, 0) + R_z(theta) * (x, y - 1, z)
    // Blade points: v0=(0,1,0), v1=(1,1,0), v2=(0,2,0).
    let expected_blade = |ty: f64, theta_deg: f64| -> [[f32; 3]; 3] {
        let a = theta_deg.to_radians();
        let (s, c) = a.sin_cos();
        [
            [0.0, ty as f32, 0.0],
            [c as f32, (ty + s) as f32, 0.0],
            [(-s) as f32, (ty + c) as f32, 0.0],
        ]
    };

    // Test cases:
    // - t = -15.0: clamped to first sample t = -10.0  (ty = 1.0, theta = 0 deg)
    // - t = -10.0: exact sample                       (ty = 1.0, theta = 0 deg)
    // - t =  -6.0: midpoint of [-10, -2]              (ty = 1.5, theta = 20 deg)
    // - t =  -2.0: exact sample                       (ty = 2.0, theta = 40 deg)
    // - t =   1.0: midpoint of [-2, 4]                (ty = 3.5, theta = 70 deg)
    // - t =   4.0: exact sample                       (ty = 5.0, theta = 100 deg)
    // - t =  20.0: clamped to last sample t = 4.0     (ty = 5.0, theta = 100 deg)
    let cases = [
        (-15.0_f64, 1.0_f64, 0.0_f64),
        (-10.0, 1.0, 0.0),
        (-6.0, 1.5, 20.0),
        (-2.0, 2.0, 40.0),
        (1.0, 3.5, 70.0),
        (4.0, 5.0, 100.0),
        (20.0, 5.0, 100.0),
    ];

    for (t, ty, theta_deg) in cases {
        let nat = evaluate_skinned_mesh(&native_scene, "/World/NegActor/Blade", t, &opts)
            .unwrap_or_else(|e| panic!("PixarNative negative time t={t}: {e}"));
        let rus = evaluate_skinned_mesh(&rust_scene, "/World/NegActor/Blade", t, &opts)
            .unwrap_or_else(|e| panic!("PureRust negative time t={t}: {e}"));

        assert_positions_parity(
            &nat.positions,
            &rus.positions,
            PARITY_TOL,
            &format!("Blade @ t={t}"),
        );

        let expected = expected_blade(ty, theta_deg);
        for i in 0..3 {
            assert_vec3_near(
                nat.positions[i],
                expected[i],
                ANALYTICAL_TOL,
                &format!("PixarNative Blade @ t={t} v{i}"),
            );
            assert_vec3_near(
                rus.positions[i],
                expected[i],
                ANALYTICAL_TOL,
                &format!("PureRust Blade @ t={t} v{i}"),
            );
        }

        // Verify normals are unit-length and oriented along +Z (blade lies in XY plane, CCW).
        assert_normals_valid(
            &nat,
            &native_scene,
            "/World/NegActor/Blade",
            &format!("PixarNative Blade @ t={t}"),
        );
        assert_normals_valid(
            &rus,
            &rust_scene,
            "/World/NegActor/Blade",
            &format!("PureRust Blade @ t={t}"),
        );
        for (i, &n) in nat.normals.iter().enumerate() {
            assert_vec3_near(n, [0.0, 0.0, 1.0], 1e-4, &format!("Blade @ t={t} n{i}"));
        }
    }
}

#[test]
fn normalize_weights_option_scales_non_unit_weights_when_enabled() {
    let dir = temp_test_dir("normalize_weights");
    let usda_path = dir.0.join("rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write rig.usda");

    let (native_scene, _rust_scene) = load_both_backends(&usda_path);
    let mut half_weight_scene = native_scene.clone();
    let lbs_binding = half_weight_scene
        .skinned_bindings
        .iter_mut()
        .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
        .expect("TubeLbs binding");
    for w in &mut lbs_binding.joint_weights {
        *w *= 0.5;
    }

    let unnorm = evaluate_skinned_mesh(
        &half_weight_scene,
        "/World/Actor/TubeLbs",
        24.0,
        &UsdSkelEvalOptions {
            method: UsdSkelMethod::ClassicLinear,
            normalize_weights: false,
        },
    )
    .expect("unnormalized eval");
    let norm = evaluate_skinned_mesh(
        &half_weight_scene,
        "/World/Actor/TubeLbs",
        24.0,
        &UsdSkelEvalOptions {
            method: UsdSkelMethod::ClassicLinear,
            normalize_weights: true,
        },
    )
    .expect("normalized eval");
    let baseline = evaluate_skinned_mesh(
        &native_scene,
        "/World/Actor/TubeLbs",
        24.0,
        &UsdSkelEvalOptions::default(),
    )
    .expect("baseline eval");

    // With normalize_weights=false, LBS tip (-2, 0, 0) is scaled by 0.5 to (-1, 0, 0).
    assert_vec3_near(
        unnorm.positions[TUBE_APEX_IDX],
        [-1.0, 0.0, 0.0],
        ANALYTICAL_TOL,
        "unnormalized half-weight tip",
    );
    // With normalize_weights=true, normalized weights recover the full (-2, 0, 0) deformation.
    assert_positions_parity(
        &norm.positions,
        &baseline.positions,
        1e-5,
        "normalize_weights=true matches unit-weight baseline",
    );
}

#[test]
fn rejects_invalid_inputs_and_malformed_bindings_cleanly() {
    let dir = temp_test_dir("negative_rejections");
    let usda_path = dir.0.join("rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write rig.usda");

    let (native_scene, _rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    // 1. Non-finite / NaN time_code rejected on both entry points.
    for bad_t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err_mesh = evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeLbs", bad_t, &opts)
            .expect_err("non-finite time_code must fail evaluate_skinned_mesh");
        assert!(
            matches!(err_mesh, UsdBackendError::Bridge(_)),
            "expected UsdBackendError::Bridge for time={bad_t}, got {err_mesh:?}"
        );

        let err_scene = evaluate_skinned_scene(&native_scene, bad_t, &opts)
            .expect_err("non-finite time_code must fail evaluate_skinned_scene");
        assert!(
            matches!(err_scene, UsdBackendError::Bridge(_)),
            "expected UsdBackendError::Bridge for scene time={bad_t}, got {err_scene:?}"
        );
    }

    // 2. Missing mesh path rejected.
    let err_missing_mesh =
        evaluate_skinned_mesh(&native_scene, "/World/Actor/NoSuchMesh", 0.0, &opts)
            .expect_err("missing mesh must fail");
    assert!(
        !err_missing_mesh.to_string().is_empty(),
        "missing mesh error should have descriptive message"
    );

    // 3. Unskinned mesh (no binding) cleanly returns rest-pose positions & unit normals.
    let unskinned = evaluate_skinned_mesh(&native_scene, "/World/StaticProp", 24.0, &opts)
        .expect("unskinned mesh without binding returns static rest pose");
    assert_eq!(
        unskinned.positions,
        vec![[3.0, 0.0, 0.0], [4.0, 0.0, 0.0], [3.0, 1.0, 0.0]]
    );
    assert!(unskinned.unapplied_blend_shapes.is_empty());
    for n in &unskinned.normals {
        assert_vec3_near(*n, [0.0, 0.0, 1.0], 1e-4, "unskinned StaticProp normal");
    }

    // 4. Missing bound skeleton (`skeleton_path = None` and dangling path) rejected on both APIs.
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.skeleton_path = None;
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 0.0, &opts)
            .expect_err("binding with skeleton_path=None must fail evaluate_skinned_mesh");
        evaluate_skinned_scene(&s, 0.0, &opts)
            .expect_err("binding with skeleton_path=None must fail evaluate_skinned_scene");
    }
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.skeleton_path = Some("/World/Actor/GhostRig".to_owned());
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 0.0, &opts)
            .expect_err("binding pointing to nonexistent skeleton must fail");
    }

    // 5. Out-of-range joint indices (both >= joint_count and negative < 0).
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_indices[0] = 99;
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("joint index >= joint_count must fail");
    }
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_indices[0] = -1;
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("negative joint index must fail");
    }

    // 6. Unknown joint name in binding.joint_order.
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_order = Some(vec!["Root/NonExistentJoint".to_owned(), "Root".to_owned()]);
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("unknown joint in binding.joint_order must fail");
    }

    // 7. Mismatched weight/index/vertex counts and zero influences_per_component.
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_weights.pop();
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("joint_weights.len() != joint_indices.len() must fail");
    }
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_indices.truncate(4);
        b.joint_weights.truncate(4);
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("non-rigid weights shorter than vertex_count * influences must fail");
    }
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/RigidCap")
            .unwrap();
        b.joint_indices.push(0);
        b.joint_weights.push(0.5);
        evaluate_skinned_mesh(&s, "/World/Actor/RigidCap", 24.0, &opts).expect_err(
            "rigid binding with extra indices beyond influences_per_component must fail",
        );
    }
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.influences_per_component = 0;
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("influences_per_component == 0 must fail");
    }

    // 8. Unknown skinning method when FromBinding is selected.
    {
        let mut s = native_scene.clone();
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.skinning_method = "bogusSkinningMethod".to_owned();
        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts)
            .expect_err("unknown skinningMethod must fail under FromBinding");
    }
}

#[test]
fn normals_are_outward_oriented_on_every_non_degenerate_triangle() {
    let dir = temp_test_dir("normal_orientation");
    let usda_path = dir.0.join("rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write rig.usda");

    let (native_scene, rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    // Check DQS tube across t = 0, 12, 24 on both backends: every triangle stays non-degenerate
    // and smoothly twisted, so every vertex normal points strictly into the outward hemisphere
    // of every adjacent face normal.
    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        let mesh = sc
            .meshes
            .iter()
            .find(|m| m.path == "/World/Actor/TubeDqs")
            .unwrap();
        for &t in &[0.0_f64, 12.0, 24.0] {
            let res = evaluate_skinned_mesh(sc, "/World/Actor/TubeDqs", t, &opts).unwrap();
            for tri in mesh.triangle_indices.as_chunks::<3>().0 {
                let p0 = res.positions[tri[0] as usize];
                let p1 = res.positions[tri[1] as usize];
                let p2 = res.positions[tri[2] as usize];
                let face_n = cross3(sub3(p1, p0), sub3(p2, p0));
                let face_len = len3(face_n);
                assert!(
                    face_len > 1e-4,
                    "{label} @ t={t}: expected non-degenerate DQS triangle"
                );
                let unit_face_n = [
                    face_n[0] / face_len,
                    face_n[1] / face_len,
                    face_n[2] / face_len,
                ];

                for &idx in tri {
                    let vn = res.normals[idx as usize];
                    let vn_len = len3(vn);
                    assert!(
                        (vn_len - 1.0).abs() < 1e-4,
                        "{label} @ t={t} v{idx}: non-unit normal len={vn_len}"
                    );
                    assert!(
                        dot3(vn, unit_face_n) > 0.0,
                        "{label} @ t={t}: vertex normal at v{idx} points opposite to adjacent face normal: vn={vn:?} face={unit_face_n:?}"
                    );
                }
            }
        }
    }
}

fn mat4_mul_f64(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0_f64; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] =
                a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c] + a[r][3] * b[3][c];
        }
    }
    out
}

fn mat4_transpose_f64(m: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0_f64; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] = m[c][r];
        }
    }
    out
}

/// Column-vector row-major rigid transform matching USD `xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]`:
/// `M = T(tx, ty, tz) * R_z(rz) * R_y(ry) * R_x(rx)`.
fn rigid_tr_xyz_col_f64(t: [f64; 3], rot_xyz_deg: [f64; 3]) -> [[f64; 4]; 4] {
    let (sx, cx) = rot_xyz_deg[0].to_radians().sin_cos();
    let (sy, cy) = rot_xyz_deg[1].to_radians().sin_cos();
    let (sz, cz) = rot_xyz_deg[2].to_radians().sin_cos();

    let rx = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, cx, -sx, 0.0],
        [0.0, sx, cx, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let ry = [
        [cy, 0.0, sy, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [-sy, 0.0, cy, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let rz = [
        [cz, -sz, 0.0, 0.0],
        [sz, cz, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let tr = [
        [1.0, 0.0, 0.0, t[0]],
        [0.0, 1.0, 0.0, t[1]],
        [0.0, 0.0, 1.0, t[2]],
        [0.0, 0.0, 0.0, 1.0],
    ];
    mat4_mul_f64(&tr, &mat4_mul_f64(&rz, &mat4_mul_f64(&ry, &rx)))
}

/// Exact inverse of a rigid-body column-vector matrix `M = [R t; 0 1]`.
fn rigid_inv_col_f64(m: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let t = [m[0][3], m[1][3], m[2][3]];
    let mut inv = [[0.0_f64; 4]; 4];
    for r in 0..3 {
        for c in 0..3 {
            inv[r][c] = m[c][r];
        }
        inv[r][3] = -(inv[r][0] * t[0] + inv[r][1] * t[1] + inv[r][2] * t[2]);
    }
    inv[3][3] = 1.0;
    inv
}

fn transform_point_col_f64(m: &[[f64; 4]; 4], p: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
    ]
}

fn format_mat4_usda_from_col_f64(col_m: &[[f64; 4]; 4]) -> String {
    let usd_rows = mat4_transpose_f64(col_m);
    format!(
        "(\n                ({:.10}, {:.10}, {:.10}, {:.10}),\n                ({:.10}, {:.10}, {:.10}, {:.10}),\n                ({:.10}, {:.10}, {:.10}, {:.10}),\n                ({:.10}, {:.10}, {:.10}, {:.10})\n            )",
        usd_rows[0][0],
        usd_rows[0][1],
        usd_rows[0][2],
        usd_rows[0][3],
        usd_rows[1][0],
        usd_rows[1][1],
        usd_rows[1][2],
        usd_rows[1][3],
        usd_rows[2][0],
        usd_rows[2][1],
        usd_rows[2][2],
        usd_rows[2][3],
        usd_rows[3][0],
        usd_rows[3][1],
        usd_rows[3][2],
        usd_rows[3][3],
    )
}

fn scene_mesh_world_positions(
    usd_scene: &UsdRenderScene,
    scene: &Scene,
    mesh_path: &str,
) -> (usize, Vec<[f32; 3]>) {
    let node_idx = usd_scene
        .prims
        .iter()
        .position(|p| p.path == mesh_path)
        .unwrap_or_else(|| panic!("prim '{mesh_path}' missing from UsdRenderScene::prims"));
    let mesh_idx = scene.hierarchy.nodes[node_idx]
        .mesh
        .unwrap_or_else(|| panic!("node {node_idx} ('{mesh_path}') has no mesh"))
        as usize;
    let world_mats = scene
        .hierarchy
        .world_matrices()
        .expect("Scene::hierarchy.world_matrices");
    let world_m = &world_mats[node_idx];
    let world_pts = scene.meshes[mesh_idx]
        .positions
        .iter()
        .map(|&p| {
            let w = world_m.transform_point3(Vec3::new(p[0], p[1], p[2]));
            [w.x, w.y, w.z]
        })
        .collect();
    (mesh_idx, world_pts)
}

/// Author a real `.usda` rig with non-identity transforms on:
/// - `SkelRoot` (`/World/Actor`): translated + rotated
/// - `Skeleton` (`/World/Actor/Rig`): translated + rotated (distinct from meshes)
/// - `Mesh` (`/World/Actor/TubeLbs` and `/World/Actor/TubeDqs`): distinct non-identity
///   mesh `xformOp`s with `primvars:skel:geomBindTransform = W_skel^-1 * W_mesh`
/// - Two unskinned meshes under transformed hierarchies: `/World/PropGroup/StaticProp`
///   and `/World/Actor/StaticBadge`
fn build_transformed_rig_usda() -> String {
    let l_skel = rigid_tr_xyz_col_f64([1.5, -0.5, 2.0], [0.0, 20.0, 30.0]);
    let l_lbs = rigid_tr_xyz_col_f64([-2.0, 1.25, -0.75], [10.0, 45.0, -15.0]);
    let l_dqs = rigid_tr_xyz_col_f64([0.75, 2.0, -1.5], [-25.0, 15.0, 40.0]);

    let inv_l_skel = rigid_inv_col_f64(&l_skel);
    let g_lbs = mat4_mul_f64(&inv_l_skel, &l_lbs);
    let g_dqs = mat4_mul_f64(&inv_l_skel, &l_dqs);
    let inv_g_lbs = rigid_inv_col_f64(&g_lbs);
    let inv_g_dqs = rigid_inv_col_f64(&g_dqs);

    let bind_pts = tube_bind_points();
    let lbs_local: Vec<[f64; 3]> = bind_pts
        .iter()
        .map(|&p| transform_point_col_f64(&inv_g_lbs, p))
        .collect();
    let dqs_local: Vec<[f64; 3]> = bind_pts
        .iter()
        .map(|&p| transform_point_col_f64(&inv_g_dqs, p))
        .collect();
    let lbs_points_str = format_points_usda(&lbs_local);
    let dqs_points_str = format_points_usda(&dqs_local);
    let g_lbs_str = format_mat4_usda_from_col_f64(&g_lbs);
    let g_dqs_str = format_mat4_usda_from_col_f64(&g_dqs);

    let ring_tip_weights: [f32; TUBE_RINGS] = [0.0, 0.25, 0.5, 0.75, 1.0];
    let mut joint_indices_vec = Vec::with_capacity((TUBE_APEX_IDX + 1) * 2);
    let mut joint_weights_vec = Vec::with_capacity((TUBE_APEX_IDX + 1) * 2);
    for &w_tip in &ring_tip_weights {
        let w_root = 1.0 - w_tip;
        for _ in 0..TUBE_SIDES {
            joint_indices_vec.push(0); // "Root"
            joint_indices_vec.push(1); // "Root/Tip"
            joint_weights_vec.push(w_root);
            joint_weights_vec.push(w_tip);
        }
    }
    joint_indices_vec.push(1);
    joint_indices_vec.push(0);
    joint_weights_vec.push(1.0);
    joint_weights_vec.push(0.0);

    let joint_indices = format_i32_array(&joint_indices_vec);
    let joint_weights = format_f32_array(&joint_weights_vec);

    let mut face_counts_vec = Vec::new();
    let mut face_indices_vec = Vec::new();
    for ring in 0..(TUBE_RINGS - 1) {
        let base0 = (ring * TUBE_SIDES) as i32;
        let base1 = ((ring + 1) * TUBE_SIDES) as i32;
        for side in 0..TUBE_SIDES {
            let s0 = side as i32;
            let s1 = ((side + 1) % TUBE_SIDES) as i32;
            face_counts_vec.push(4);
            face_indices_vec.extend_from_slice(&[base0 + s0, base0 + s1, base1 + s1, base1 + s0]);
        }
    }
    let top_base = ((TUBE_RINGS - 1) * TUBE_SIDES) as i32;
    let apex = TUBE_APEX_IDX as i32;
    for side in 0..TUBE_SIDES {
        let s0 = side as i32;
        let s1 = ((side + 1) % TUBE_SIDES) as i32;
        face_counts_vec.push(3);
        face_indices_vec.extend_from_slice(&[top_base + s0, top_base + s1, apex]);
    }
    let face_counts = format_i32_array(&face_counts_vec);
    let face_indices = format_i32_array(&face_indices_vec);
    let half_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;

    format!(
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = 0
    endTimeCode = 24
    timeCodesPerSecond = 24
)

def Xform "World"
{{
    def Xform "PropGroup"
    {{
        double3 xformOp:translate = (4.0, 2.0, -1.5)
        float3 xformOp:rotateXYZ = (10, -30, 15)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]

        def Mesh "StaticProp"
        {{
            double3 xformOp:translate = (-0.5, 0.75, 1.25)
            float3 xformOp:rotateXYZ = (0, 25, 0)
            uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            int[] faceVertexCounts = [3]
            int[] faceVertexIndices = [0, 1, 2]
            point3f[] points = [(1.0, 0.0, 0.0), (2.0, 0.0, 0.0), (1.0, 1.5, 0.5)]
        }}
    }}

    def SkelRoot "Actor"
    {{
        double3 xformOp:translate = (10.0, -3.5, 5.25)
        float3 xformOp:rotateXYZ = (15, 35, -20)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]

        def Skeleton "Rig" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            double3 xformOp:translate = (1.5, -0.5, 2.0)
            float3 xformOp:rotateXYZ = (0, 20, 30)
            uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            uniform token[] joints = ["Root", "Root/Tip"]
            uniform matrix4d[] bindTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            uniform matrix4d[] restTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            rel skel:animationSource = </World/Actor/Anim>
        }}

        def SkelAnimation "Anim"
        {{
            uniform token[] joints = ["Root", "Root/Tip"]
            float3[] translations.timeSamples = {{
                0: [(0, 0, 0), (0, 1, 0)],
                24: [(0, 0, 0), (0, 1, 0)],
            }}
            quatf[] rotations.timeSamples = {{
                0: [(1, 0, 0, 0), (1, 0, 0, 0)],
                24: [({half_sqrt2:.9}, 0, 0, {half_sqrt2:.9}), (0, 0, 1, 0)],
            }}
            half3[] scales.timeSamples = {{
                0: [(1, 1, 1), (1, 1, 1)],
                24: [(1, 1, 1), (1, 1, 1)],
            }}
        }}

        def Mesh "TubeLbs" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            double3 xformOp:translate = (-2.0, 1.25, -0.75)
            float3 xformOp:rotateXYZ = (10, 45, -15)
            uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            int[] faceVertexCounts = {face_counts}
            int[] faceVertexIndices = {face_indices}
            point3f[] points = {lbs_points_str}
            uniform token primvars:skel:skinningMethod = "classicLinear"
            matrix4d primvars:skel:geomBindTransform = {g_lbs_str}
            int[] primvars:skel:jointIndices = {joint_indices} (
                elementSize = 2
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = {joint_weights} (
                elementSize = 2
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/Actor/Rig>
        }}

        def Mesh "TubeDqs" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {{
            double3 xformOp:translate = (0.75, 2.0, -1.5)
            float3 xformOp:rotateXYZ = (-25, 15, 40)
            uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            int[] faceVertexCounts = {face_counts}
            int[] faceVertexIndices = {face_indices}
            point3f[] points = {dqs_points_str}
            uniform token primvars:skel:skinningMethod = "dualQuaternion"
            matrix4d primvars:skel:geomBindTransform = {g_dqs_str}
            int[] primvars:skel:jointIndices = {joint_indices} (
                elementSize = 2
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = {joint_weights} (
                elementSize = 2
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/Actor/Rig>
        }}

        def Mesh "StaticBadge"
        {{
            double3 xformOp:translate = (0.5, -1.0, 0.25)
            float3 xformOp:rotateXYZ = (20, -10, 5)
            uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            int[] faceVertexCounts = [3]
            int[] faceVertexIndices = [0, 1, 2]
            point3f[] points = [(0.0, 0.0, 0.0), (0.5, 0.0, 0.0), (0.0, 0.5, 0.25)]
        }}
    }}
}}
"#
    )
}

#[test]
fn dual_backend_evaluate_skinned_scene_handles_transformed_skel_root_skeleton_and_mesh() {
    let dir = temp_test_dir("transformed_skinned_scene");
    let usda_path = dir.0.join("transformed_rig.usda");
    fs::write(&usda_path, build_transformed_rig_usda()).expect("write transformed_rig.usda");

    let (native_scene, rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    let skinned_paths = ["/World/Actor/TubeLbs", "/World/Actor/TubeDqs"];
    let unskinned_paths = ["/World/PropGroup/StaticProp", "/World/Actor/StaticBadge"];

    // Verify both backends composed identical non-identity world transforms and
    // self-consistent `geomBindTransform == W_skel^-1 * W_mesh` with `W_mesh != W_skel`.
    for (label, sc) in [("PixarNative", &native_scene), ("PureRust", &rust_scene)] {
        let skel_prim = sc
            .prims
            .iter()
            .find(|p| p.path == "/World/Actor/Rig")
            .expect("skeleton prim");
        let inv_skel_world = rigid_inv_col_f64(&skel_prim.world_transform_f64);
        for mesh_path in skinned_paths {
            let mesh_prim = sc
                .prims
                .iter()
                .find(|p| p.path == mesh_path)
                .expect("mesh prim");
            let binding = sc
                .skinned_bindings
                .iter()
                .find(|b| b.mesh_path == mesh_path)
                .expect("skinned binding");
            let expected_g = mat4_mul_f64(&inv_skel_world, &mesh_prim.world_transform_f64);
            let mut max_g_diff = 0.0_f64;
            let mut max_rel_from_id = 0.0_f64;
            for r in 0..4 {
                for c in 0..4 {
                    max_g_diff = max_g_diff
                        .max((binding.geom_bind_transform_f64[r][c] - expected_g[r][c]).abs());
                    let id = if r == c { 1.0 } else { 0.0 };
                    max_rel_from_id = max_rel_from_id.max((expected_g[r][c] - id).abs());
                }
            }
            assert!(
                max_g_diff < 1e-6,
                "{label} {mesh_path}: geomBindTransform != W_skel^-1 * W_mesh (max_diff={max_g_diff:e})"
            );
            assert!(
                max_rel_from_id > 1.0,
                "{label} {mesh_path}: expected non-trivial W_skel^-1 * W_mesh (max_rel_from_id={max_rel_from_id})"
            );
        }
    }

    let nat_static = native_scene.to_scene().expect("native to_scene");
    let rus_static = rust_scene.to_scene().expect("rust to_scene");

    for &t in &[0.0_f64, 12.0, 24.0] {
        let nat_skinned = evaluate_skinned_scene(&native_scene, t, &opts)
            .unwrap_or_else(|e| panic!("PixarNative evaluate_skinned_scene @ t={t}: {e}"));
        let rus_skinned = evaluate_skinned_scene(&rust_scene, t, &opts)
            .unwrap_or_else(|e| panic!("PureRust evaluate_skinned_scene @ t={t}: {e}"));

        // 1. Skinned meshes: world-space positions match `to_scene()` at t=0,
        //    match `skeleton_prim.world_transform_f64 * evaluate_skinned_mesh(...)` at all t,
        //    and match across both backends (< 1e-5).
        for mesh_path in skinned_paths {
            let (nat_idx, nat_world) =
                scene_mesh_world_positions(&native_scene, &nat_skinned, mesh_path);
            let (rus_idx, rus_world) =
                scene_mesh_world_positions(&rust_scene, &rus_skinned, mesh_path);

            assert_positions_parity(
                &nat_world,
                &rus_world,
                PARITY_TOL,
                &format!("world positions {mesh_path} @ t={t}"),
            );
            assert_positions_parity(
                &nat_skinned.meshes[nat_idx].positions,
                &rus_skinned.meshes[rus_idx].positions,
                PARITY_TOL,
                &format!("mesh-local positions {mesh_path} @ t={t}"),
            );

            for (label, usd_sc, static_sc, skin_sc, world_pts, mesh_idx) in [
                (
                    "PixarNative",
                    &native_scene,
                    &nat_static,
                    &nat_skinned,
                    &nat_world,
                    nat_idx,
                ),
                (
                    "PureRust",
                    &rust_scene,
                    &rus_static,
                    &rus_skinned,
                    &rus_world,
                    rus_idx,
                ),
            ] {
                assert_eq!(
                    skin_sc.meshes[mesh_idx].indices, static_sc.meshes[mesh_idx].indices,
                    "{label} {mesh_path} @ t={t}: indices changed"
                );

                // Verify `evaluate_skinned_scene` world positions == `W_skel * evaluate_skinned_mesh(...)`.
                let skel_prim = usd_sc
                    .prims
                    .iter()
                    .find(|p| p.path == "/World/Actor/Rig")
                    .expect("skeleton prim");
                let skel_eval =
                    evaluate_skinned_mesh(usd_sc, mesh_path, t, &opts).unwrap_or_else(|e| {
                        panic!("{label} evaluate_skinned_mesh {mesh_path} @ t={t}: {e}")
                    });
                let expected_world: Vec<[f32; 3]> = skel_eval
                    .positions
                    .iter()
                    .map(|&p| {
                        let w = transform_point_col_f64(
                            &skel_prim.world_transform_f64,
                            [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])],
                        );
                        [w[0] as f32, w[1] as f32, w[2] as f32]
                    })
                    .collect();
                assert_positions_parity(
                    world_pts,
                    &expected_world,
                    PARITY_TOL,
                    &format!("{label} {mesh_path} @ t={t} world vs W_skel * skel_eval"),
                );

                // At rest pose t = 0, world-space positions must equal `to_scene()` rest positions,
                // while skeleton-space points differ markedly from mesh-local points.
                if t == 0.0 {
                    let (_, static_world) =
                        scene_mesh_world_positions(usd_sc, static_sc, mesh_path);
                    assert_positions_parity(
                        world_pts,
                        &static_world,
                        PARITY_TOL,
                        &format!("{label} {mesh_path} @ t=0 world vs to_scene() rest"),
                    );
                    let max_space_sep = skel_eval
                        .positions
                        .iter()
                        .zip(&skin_sc.meshes[mesh_idx].positions)
                        .map(|(&a, &b)| dist3(a, b))
                        .fold(0.0_f32, f32::max);
                    assert!(
                        max_space_sep > 1.0,
                        "{label} {mesh_path} @ t=0: expected skeleton-space vs mesh-local separation > 1.0, got {max_space_sep}"
                    );
                }
            }
        }

        // 2. Unskinned meshes under transformed hierarchies match `to_scene()` verbatim.
        for mesh_path in unskinned_paths {
            let (nat_idx, nat_world) =
                scene_mesh_world_positions(&native_scene, &nat_skinned, mesh_path);
            let (_, nat_static_world) =
                scene_mesh_world_positions(&native_scene, &nat_static, mesh_path);
            let (rus_idx, rus_world) =
                scene_mesh_world_positions(&rust_scene, &rus_skinned, mesh_path);
            let (_, rus_static_world) =
                scene_mesh_world_positions(&rust_scene, &rus_static, mesh_path);

            assert_eq!(
                nat_skinned.meshes[nat_idx].positions, nat_static.meshes[nat_idx].positions,
                "PixarNative {mesh_path} @ t={t}: unskinned local positions changed"
            );
            assert_eq!(
                rus_skinned.meshes[rus_idx].positions, rus_static.meshes[rus_idx].positions,
                "PureRust {mesh_path} @ t={t}: unskinned local positions changed"
            );
            assert_positions_parity(
                &nat_world,
                &nat_static_world,
                1e-6,
                &format!("PixarNative unskinned {mesh_path} @ t={t} world vs to_scene()"),
            );
            assert_positions_parity(
                &rus_world,
                &rus_static_world,
                1e-6,
                &format!("PureRust unskinned {mesh_path} @ t={t} world vs to_scene()"),
            );
            assert_positions_parity(
                &nat_world,
                &rus_world,
                PARITY_TOL,
                &format!("unskinned {mesh_path} @ t={t} world parity"),
            );
        }
    }
}

#[test]
fn evaluate_skinned_scene_rejects_missing_skeleton_prim_singular_and_non_finite_transforms() {
    let dir = temp_test_dir("skinned_scene_transform_errors");
    let usda_path = dir.0.join("transformed_rig.usda");
    fs::write(&usda_path, build_transformed_rig_usda()).expect("write transformed_rig.usda");

    let (native_scene, _rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    // 1. Bound skeleton prim missing from `scene.prims` fails closed.
    {
        let mut s = native_scene.clone();
        s.prims.retain(|p| p.path != "/World/Actor/Rig");
        evaluate_skinned_scene(&s, 0.0, &opts)
            .expect_err("missing skeleton prim in scene.prims must fail evaluate_skinned_scene");
    }

    // 2. Singular (non-invertible) mesh `world_transform_f64` fails closed.
    {
        let mut s = native_scene.clone();
        let mesh_prim = s
            .prims
            .iter_mut()
            .find(|p| p.path == "/World/Actor/TubeLbs")
            .unwrap();
        mesh_prim.world_transform_f64 = [[0.0; 4]; 4];
        evaluate_skinned_scene(&s, 0.0, &opts)
            .expect_err("singular mesh world_transform_f64 must fail evaluate_skinned_scene");
    }

    // 3. Non-finite mesh `world_transform_f64` fails closed.
    {
        let mut s = native_scene.clone();
        let mesh_prim = s
            .prims
            .iter_mut()
            .find(|p| p.path == "/World/Actor/TubeLbs")
            .unwrap();
        mesh_prim.world_transform_f64[0][3] = f64::NAN;
        evaluate_skinned_scene(&s, 0.0, &opts)
            .expect_err("NaN mesh world_transform_f64 must fail evaluate_skinned_scene");
    }

    // 4. Non-finite skeleton `world_transform_f64` fails closed.
    {
        let mut s = native_scene.clone();
        let skel_prim = s
            .prims
            .iter_mut()
            .find(|p| p.path == "/World/Actor/Rig")
            .unwrap();
        skel_prim.world_transform_f64[1][3] = f64::INFINITY;
        evaluate_skinned_scene(&s, 0.0, &opts)
            .expect_err("infinite skeleton world_transform_f64 must fail evaluate_skinned_scene");
    }
}

#[test]
fn rejects_extra_skinning_transforms_when_binding_joint_order_is_default() {
    let dir = temp_test_dir("extra_skinning_xforms");
    let usda_path = dir.0.join("rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write rig.usda");

    let (native_scene, _rust_scene) = load_both_backends(&usda_path);
    let opts = UsdSkelEvalOptions::default();

    let extra_mat = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    for joint_order in [None, Some(Vec::new())] {
        let mut s = native_scene.clone();
        for sample in &mut s.skel_tracks[0].time_samples {
            sample.skinning_transforms_f64.push(extra_mat);
        }
        let b = s
            .skinned_bindings
            .iter_mut()
            .find(|b| b.mesh_path == "/World/Actor/TubeLbs")
            .unwrap();
        b.joint_order = joint_order;
        b.joint_indices[0] = 2; // Past `skeleton.joints.len() == 2`

        evaluate_skinned_mesh(&s, "/World/Actor/TubeLbs", 24.0, &opts).expect_err(
            "extra skinning_transforms_f64 beyond skeleton.joints.len() must fail closed",
        );
    }
}

#[test]
fn empty_skinning_method_defaults_to_classic_linear() {
    let dir = temp_test_dir("empty_skinning_method");
    let usda_path = dir.0.join("rig.usda");
    fs::write(&usda_path, build_animated_rig_usda()).expect("write rig.usda");

    let (native_scene, _rust_scene) = load_both_backends(&usda_path);
    let mut s = native_scene.clone();
    let dqs_binding = s
        .skinned_bindings
        .iter_mut()
        .find(|b| b.mesh_path == "/World/Actor/TubeDqs")
        .unwrap();
    dqs_binding.skinning_method.clear();

    let opts = UsdSkelEvalOptions::default();
    let empty_eval = evaluate_skinned_mesh(&s, "/World/Actor/TubeDqs", 24.0, &opts)
        .expect("empty skinning_method must default to classicLinear");
    let lbs_eval = evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeLbs", 24.0, &opts)
        .expect("TubeLbs classicLinear eval");
    let dqs_eval = evaluate_skinned_mesh(&native_scene, "/World/Actor/TubeDqs", 24.0, &opts)
        .expect("TubeDqs dualQuaternion eval");

    assert_positions_parity(
        &empty_eval.positions,
        &lbs_eval.positions,
        1e-6,
        "empty skinning_method matches classicLinear",
    );
    // Confirm the elbow ring differs substantially from DQS (pinched vs preserved radius 0.5).
    let elbow_diff = dist3(
        empty_eval.positions[2 * TUBE_SIDES],
        dqs_eval.positions[2 * TUBE_SIDES],
    );
    assert!(
        elbow_diff > 0.4,
        "empty skinning_method must select LBS rather than DQS (elbow_diff={elbow_diff})"
    );
}
