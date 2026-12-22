//! Voxel-fill tetrahedral meshes of closed triangle surfaces (`voxel_tet_mesh`): volume
//! error, conformity, agreement with `structured_box` in the elasticity solver, and refusals.

use fem::{
    ElasticMaterial, FemConfig, MeshError, TetElasticProblem, TetElasticSolution, TetMesh,
    TractionFace, Vec3, VoxelMeshError, VoxelResolution, VoxelTetMesh,
    solve_tet3d_elasticity_general, tet_det6, voxel_tet_mesh,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

type Surface = (Vec<Vec3>, Vec<[usize; 3]>);

const STEEL: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};

fn longest(n: usize) -> VoxelResolution {
    VoxelResolution::CellsAlongLongestAxis(n)
}

fn mesh_of(s: &Surface, resolution: VoxelResolution) -> VoxelTetMesh {
    voxel_tet_mesh(&s.0, &s.1, resolution).unwrap()
}

fn refusal(s: &Surface, resolution: VoxelResolution) -> VoxelMeshError {
    voxel_tet_mesh(&s.0, &s.1, resolution).unwrap_err()
}

/// Outward-wound box. Vertex `x + 2 y + 4 z`; triangles 0 and 1 are the bottom face.
fn box_surface(lo: Vec3, hi: Vec3) -> Surface {
    let pick = |bit: usize, a: f64, b: f64| if bit == 0 { a } else { b };
    let vertices = (0..8)
        .map(|v| {
            Vec3::new(
                pick(v & 1, lo.x, hi.x),
                pick(v & 2, lo.y, hi.y),
                pick(v & 4, lo.z, hi.z),
            )
        })
        .collect();
    let quads = [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ];
    let triangles = quads
        .iter()
        .flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]])
        .collect();
    (vertices, triangles)
}

fn unit_box() -> Surface {
    box_surface(Vec3::ZERO, Vec3::new(1.0, 1.0, 1.0))
}

/// Appends `other` with its own vertices.
fn join(mut s: Surface, other: Surface) -> Surface {
    let base = s.0.len();
    s.0.extend(other.0);
    s.1.extend(other.1.iter().map(|t| t.map(|v| v + base)));
    s
}

fn flip(mut s: Surface) -> Surface {
    for t in &mut s.1 {
        t.swap(1, 2);
    }
    s
}

/// Outward-wound latitude/longitude sphere with vertices on radius `r`.
fn sphere(r: f64, center: Vec3) -> Surface {
    let (rings, segments) = (24, 48);
    let mut vertices = vec![center + Vec3::new(0.0, 0.0, -r)];
    for i in 1..rings {
        let polar = std::f64::consts::PI * (i as f64 / rings as f64 - 0.5);
        for j in 0..segments {
            let a = std::f64::consts::TAU * j as f64 / segments as f64;
            let ring = r * polar.cos();
            vertices.push(center + Vec3::new(ring * a.cos(), ring * a.sin(), r * polar.sin()));
        }
    }
    let top = vertices.len();
    vertices.push(center + Vec3::new(0.0, 0.0, r));
    let at = |i: usize, j: usize| 1 + (i - 1) * segments + j % segments;
    let mut triangles = Vec::new();
    for j in 0..segments {
        triangles.push([0, at(1, j + 1), at(1, j)]);
        triangles.push([top, at(rings - 1, j), at(rings - 1, j + 1)]);
        for i in 1..rings - 1 {
            triangles.push([at(i, j), at(i, j + 1), at(i + 1, j + 1)]);
            triangles.push([at(i, j), at(i + 1, j + 1), at(i + 1, j)]);
        }
    }
    (vertices, triangles)
}

/// Torus around the z axis.
fn torus(major: f64, minor: f64) -> Surface {
    let (n, m) = (48, 24);
    let mut vertices = Vec::new();
    for i in 0..n {
        let u = std::f64::consts::TAU * i as f64 / n as f64;
        for j in 0..m {
            let v = std::f64::consts::TAU * j as f64 / m as f64;
            let ring = major + minor * v.cos();
            vertices.push(Vec3::new(ring * u.cos(), ring * u.sin(), minor * v.sin()));
        }
    }
    let at = |i: usize, j: usize| (i % n) * m + j % m;
    let mut triangles = Vec::new();
    for i in 0..n {
        for j in 0..m {
            triangles.push([at(i, j), at(i + 1, j), at(i + 1, j + 1)]);
            triangles.push([at(i, j), at(i + 1, j + 1), at(i, j + 1)]);
        }
    }
    (vertices, triangles)
}

/// Faces with the tets that own them, wound outward from each owner.
fn face_owners(mesh: &TetMesh) -> HashMap<[usize; 3], Vec<[usize; 3]>> {
    let mut faces: HashMap<[usize; 3], Vec<[usize; 3]>> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for f in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            let mut key = f;
            key.sort_unstable();
            faces.entry(key).or_default().push(f);
        }
    }
    faces
}

fn boundary_faces(mesh: &TetMesh) -> Vec<[usize; 3]> {
    let mut out: Vec<_> = face_owners(mesh)
        .into_values()
        .filter(|owners| owners.len() == 1)
        .map(|owners| owners[0])
        .collect();
    out.sort_unstable();
    out
}

/// Independent conformity check: positive tets, unique nodes, internal faces shared vertex for
/// vertex with opposite winding, and unmatched faces only between a filled and an empty cell.
fn assert_conforming(v: &VoxelTetMesh) {
    let mesh = &v.mesh;
    let cell = v.report.cell_size;
    let cell_volume = cell.x * cell.y * cell.z;
    assert_eq!(mesh.tets.len(), 5 * v.report.voxel_count);
    for &t in &mesh.tets {
        let volume = tet_det6(&mesh.nodes, t) / 6.0;
        assert!(volume > 0.16 * cell_volume, "tet volume {volume:e}");
    }
    let positions: HashSet<_> = mesh
        .nodes
        .iter()
        .map(|p| [p.x, p.y, p.z].map(f64::to_bits))
        .collect();
    assert_eq!(positions.len(), mesh.nodes.len(), "duplicated corner nodes");

    let mut boundary_volume = 0.0;
    let mut boundary_area = Vec3::ZERO;
    for owners in face_owners(mesh).into_values() {
        match owners[..] {
            [[a, b, c]] => {
                let [p, q, r] = [a, b, c].map(|n| mesh.nodes[n]);
                boundary_volume += p.dot(q.cross(r)) / 6.0;
                let area = (q - p).cross(r - p) * 0.5;
                boundary_area += Vec3::new(area.x.abs(), area.y.abs(), area.z.abs());
            }
            [[a, b, c], second] => {
                let reversed = [[a, c, b], [c, b, a], [b, a, c]];
                assert!(reversed.contains(&second), "face wound alike in both tets");
            }
            _ => panic!("face owned by {} tets", owners.len()),
        }
    }
    let volume = v.report.voxel_volume;
    assert!((boundary_volume - volume).abs() < 1e-9 * volume);
    assert!((mesh.volume() - volume).abs() < 1e-9 * volume);

    // Exposed area counted from the voxels alone: a T-junction would leave extra faces.
    let origin = mesh.nodes.iter().fold(mesh.nodes[0], |o, p| {
        Vec3::new(o.x.min(p.x), o.y.min(p.y), o.z.min(p.z))
    });
    let voxels: HashSet<[i64; 3]> = mesh
        .tets
        .chunks(5)
        .map(|tets| {
            let nodes: HashSet<usize> = tets.iter().flatten().copied().collect();
            assert_eq!(nodes.len(), 8);
            let c = nodes
                .iter()
                .fold(Vec3::ZERO, |acc, &n| acc + (mesh.nodes[n] - origin) * 0.125);
            [c.x / cell.x, c.y / cell.y, c.z / cell.z].map(|x| x.floor() as i64)
        })
        .collect();
    assert_eq!(voxels.len(), v.report.voxel_count);
    let exposed = |axis: usize| {
        let mut count = 0;
        for &voxel in &voxels {
            for step in [-1, 1] {
                let mut next = voxel;
                next[axis] += step;
                count += usize::from(!voxels.contains(&next));
            }
        }
        count as f64
    };
    for (got, want) in [
        (boundary_area.x, exposed(0) * cell.y * cell.z),
        (boundary_area.y, exposed(1) * cell.z * cell.x),
        (boundary_area.z, exposed(2) * cell.x * cell.y),
    ] {
        assert!((got - want).abs() < 1e-9 * want, "area {got} vs {want}");
    }
    mesh.validate().unwrap();
}

fn solve(
    mesh: &TetMesh,
    dirichlet: &[(usize, f64)],
    tractions: &[TractionFace],
) -> TetElasticSolution {
    let cfg = FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let problem = TetElasticProblem {
        mesh,
        materials: &[STEEL],
        element_material: &vec![0; mesh.tets.len()],
        dirichlet,
        nodal_forces: &[],
        tractions,
        thermal: None,
    };
    solve_tet3d_elasticity_general(&problem, &cfg).unwrap()
}

#[test]
fn sphere_volume_converges_to_the_surface_volume() {
    let r = 0.7;
    let s = sphere(r, Vec3::new(0.3, -0.2, 5.0));
    let check = |n: usize| {
        let v = mesh_of(&s, longest(n));
        let report = &v.report;
        // The faceted sphere is inscribed: slightly smaller than the round one.
        let round = 4.0 / 3.0 * std::f64::consts::PI * r.powi(3);
        assert!(report.surface_volume < round && report.surface_volume > 0.98 * round);
        assert_eq!(
            report.absolute_volume_error,
            (report.voxel_volume - report.surface_volume).abs()
        );
        assert_eq!(
            report.relative_volume_error,
            report.absolute_volume_error / report.surface_volume
        );
        assert_eq!(report.grid, [n; 3]);
        assert_eq!(report.connected_components, 1);
        assert!(report.surface_stress_approximate);
        assert!(report.note.contains("surface stress is approximate"));
        report.relative_volume_error
    };
    // Centre sampling makes the error of a single grid fluctuate, so compare the worst error
    // over each doubling of the resolution.
    let worst = |resolutions: &[usize]| {
        let errors = resolutions.iter().map(|&n| check(n));
        errors.fold(0.0, f64::max)
    };
    let errors = [
        worst(&[4, 5, 6, 7]),
        worst(&[8, 9, 10, 11, 12, 13, 14, 15]),
        worst(&[16, 18, 21, 24, 27, 30]),
        worst(&[32, 37]),
    ];
    println!("worst relative volume error per octave: {errors:?}");
    assert!(errors.windows(2).all(|w| w[1] < w[0]), "{errors:?}");
    assert!(errors[3] < 0.005, "{errors:?}");
}

#[test]
fn curved_and_multiply_connected_meshes_conform() {
    for (s, n) in [(sphere(1.0, Vec3::ZERO), 13), (torus(1.0, 0.35), 20)] {
        let v = mesh_of(&s, longest(n));
        assert_conforming(&v);
        assert!(v.report.relative_volume_error < 0.05, "{:?}", v.report);
        assert_eq!(v.report.connected_components, 1);
    }
}

#[test]
fn box_mesh_equals_structured_box() {
    let (lx, ly, lz) = (0.2, 0.1, 0.05);
    let s = box_surface(Vec3::ZERO, Vec3::new(lx, ly, lz));
    for resolution in [longest(8), VoxelResolution::CellSize(0.025)] {
        let v = mesh_of(&s, resolution);
        assert_conforming(&v);
        assert_eq!(v.report.grid, [8, 4, 2]);
        assert_eq!(v.report.repaired_voxels, 0);
        assert!(v.report.relative_volume_error < 1e-12);
        let reference = TetMesh::structured_box(lx, ly, lz, 8, 4, 2);
        assert_eq!(v.mesh.tets, reference.tets);
        for (a, b) in v.mesh.nodes.iter().zip(&reference.nodes) {
            assert!((*a - *b).length() < 1e-15);
        }
    }
    // Extents that are not multiples of the cell size are still spanned exactly.
    let v = mesh_of(&s, VoxelResolution::CellSize(0.03));
    assert_eq!(v.report.grid, [7, 4, 2]);
    assert!(v.report.relative_volume_error < 1e-12);
}

#[test]
fn cantilever_agrees_with_structured_box() {
    let (lx, ly, lz) = (0.2, 0.05, 0.05);
    let voxel = mesh_of(&box_surface(Vec3::ZERO, Vec3::new(lx, ly, lz)), longest(8)).mesh;
    let reference = TetMesh::structured_box(lx, ly, lz, 8, 2, 2);
    let run = |mesh: &TetMesh| {
        let dirichlet: Vec<(usize, f64)> = (0..mesh.nodes.len())
            .filter(|&n| mesh.nodes[n].x < 1e-9)
            .flat_map(|n| (0..3).map(move |axis| (3 * n + axis, 0.0)))
            .collect();
        let tractions: Vec<TractionFace> = boundary_faces(mesh)
            .into_iter()
            .filter(|f| f.iter().all(|&n| mesh.nodes[n].x > lx - 1e-9))
            .map(|nodes| TractionFace {
                nodes,
                traction_pa: Vec3::new(2e6, 0.0, -1e6),
            })
            .collect();
        solve(mesh, &dirichlet, &tractions)
    };
    let (a, b) = (run(&voxel), run(&reference));
    let force = Vec3::new(2e6, 0.0, -1e6) * (ly * lz);
    assert!((a.applied_force - force).length() < 1e-9 * force.length());
    assert!(a.relative_force_residual < 1e-9);

    let peak = b.displacements.iter().fold(0.0_f64, |m, u| m.max(u.abs()));
    assert!(peak > 1e-6);
    for (n, p) in voxel.nodes.iter().enumerate() {
        let twin = (0..reference.nodes.len())
            .find(|&m| (reference.nodes[m] - *p).length() < 1e-12)
            .unwrap();
        assert!((a.displacement(n) - b.displacement(twin)).length() < 1e-9 * peak);
    }
    let peak_stress = b.element_von_mises_pa.iter().copied().fold(0.0, f64::max);
    for (x, y) in a.element_von_mises_pa.iter().zip(&b.element_von_mises_pa) {
        assert!((x - y).abs() < 1e-9 * peak_stress);
    }
}

/// A linear displacement field prescribed on the boundary must be reproduced with constant
/// stress in every element. Gaps between non-matching faces would break this.
#[test]
fn stair_stepped_mesh_passes_the_patch_test() {
    let mesh = mesh_of(&sphere(0.05, Vec3::new(0.05, 0.05, 0.05)), longest(7)).mesh;
    let field = |p: Vec3| {
        Vec3::new(
            1e-4 * p.x + 3e-5 * p.y,
            -2e-5 * p.y + 5e-5 * p.z,
            4e-5 * p.x + 6e-5 * p.z,
        )
    };
    let on_boundary: HashSet<usize> = boundary_faces(&mesh).into_iter().flatten().collect();
    assert!(on_boundary.len() < mesh.nodes.len());
    let mut dirichlet = Vec::new();
    for &n in &on_boundary {
        let u = field(mesh.nodes[n]);
        dirichlet.extend([(3 * n, u.x), (3 * n + 1, u.y), (3 * n + 2, u.z)]);
    }
    let sol = solve(&mesh, &dirichlet, &[]);
    for (n, &p) in mesh.nodes.iter().enumerate() {
        assert!((sol.displacement(n) - field(p)).length() < 1e-9 * 1e-5);
    }
    let mu = STEEL.youngs_pa / (2.0 * (1.0 + STEEL.poisson));
    let lambda = 2.0 * mu * STEEL.poisson / (1.0 - 2.0 * STEEL.poisson);
    let trace = lambda * (1e-4 - 2e-5 + 6e-5);
    let expected = [
        trace + 2.0 * mu * 1e-4,
        trace - 2.0 * mu * 2e-5,
        trace + 2.0 * mu * 6e-5,
        mu * 3e-5,
        mu * 5e-5,
        mu * 4e-5,
    ];
    for stress in &sol.element_stress_pa {
        for (got, want) in stress.iter().zip(expected) {
            assert!((got - want).abs() < 1e-6 * expected[0], "{got} vs {want}");
        }
    }
}

#[test]
fn open_surfaces_are_refused() {
    let mut s = unit_box();
    s.1.drain(..2);
    let e = refusal(&s, longest(4));
    assert!(matches!(e, VoxelMeshError::OpenSurface { .. }), "{e:?}");
    assert!(e.to_string().contains("not closed"));

    let single = (unit_box().0, vec![[0, 1, 2]]);
    let e = refusal(&single, longest(4));
    assert_eq!(e, VoxelMeshError::OpenSurface { edge: [0, 1] });

    // A closed box with a dangling extra triangle.
    let mut s = unit_box();
    s.0.push(Vec3::new(2.0, 2.0, 2.0));
    s.1.push([0, 1, 8]);
    let e = refusal(&s, longest(4));
    assert!(matches!(e, VoxelMeshError::OpenSurface { .. }), "{e:?}");
}

#[test]
fn malformed_surfaces_are_refused() {
    let vertices = unit_box().0;
    let empty = VoxelMeshError::EmptySurface;
    assert_eq!(refusal(&(vec![], vec![]), longest(4)), empty);
    assert_eq!(refusal(&(vertices.clone(), vec![]), longest(4)), empty);

    for bad in [f64::NAN, f64::INFINITY] {
        let mut s = unit_box();
        s.0[3].y = bad;
        let e = refusal(&s, longest(4));
        assert_eq!(e, VoxelMeshError::NonFiniteVertex { vertex: 3 });
    }

    let mut s = unit_box();
    s.1[5][2] = 8;
    assert_eq!(
        refusal(&s, longest(4)),
        VoxelMeshError::IndexOutOfRange {
            triangle: 5,
            vertex: 8
        }
    );

    let mut s = unit_box();
    s.1[4].swap(0, 1);
    let e = refusal(&s, longest(4));
    assert!(
        matches!(e, VoxelMeshError::InconsistentOrientation { .. }),
        "{e:?}"
    );

    // Closed but flat, and closed only because every triangle collapses.
    let flat = (vertices.clone(), vec![[0, 1, 2], [0, 2, 1]]);
    assert_eq!(refusal(&flat, longest(4)), VoxelMeshError::ZeroVolume);
    let collapsed = (vertices, vec![[0, 0, 1]]);
    assert_eq!(refusal(&collapsed, longest(4)), VoxelMeshError::ZeroVolume);
}

#[test]
fn bad_resolutions_are_refused() {
    let s = unit_box();
    for h in [0.0, -0.1, f64::NAN, f64::INFINITY] {
        let e = refusal(&s, VoxelResolution::CellSize(h));
        assert_eq!(e, VoxelMeshError::InvalidResolution);
    }
    assert_eq!(refusal(&s, longest(0)), VoxelMeshError::InvalidResolution);
    for resolution in [
        VoxelResolution::CellSize(1e-6),
        VoxelResolution::CellSize(f64::MIN_POSITIVE),
        longest(1000),
        longest(usize::MAX),
    ] {
        let e = refusal(&s, resolution);
        assert!(matches!(e, VoxelMeshError::TooManyCells { .. }), "{e:?}");
    }
    let e = refusal(&s, longest(100));
    assert_eq!(e, VoxelMeshError::TooManyVoxels { voxels: 1_000_000 });

    // The only cell centre is in the torus' hole.
    let e = refusal(&torus(1.0, 0.3), longest(1));
    assert_eq!(e, VoxelMeshError::NoInteriorVoxels);
}

#[test]
fn cells_below_coordinate_precision_are_refused() {
    let far = Vec3::new(1e15, 0.0, 0.0);
    let s = box_surface(far, far + Vec3::new(1.0, 1.0, 1.0));
    let e = refusal(&s, longest(32));
    assert!(
        matches!(e, VoxelMeshError::Mesh(MeshError::DegenerateTet { .. })),
        "{e:?}"
    );
}

#[test]
fn unindexed_and_inward_surfaces_give_the_same_mesh() {
    let s = sphere(1.0, Vec3::ZERO);
    let expected = mesh_of(&s, longest(9));
    assert_eq!(mesh_of(&flip(s.clone()), longest(9)), expected);

    let soup: Vec<Vec3> = s.1.iter().flatten().map(|&v| s.0[v]).collect();
    let triangles = (0..s.1.len()).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]);
    assert_eq!(mesh_of(&(soup, triangles.collect()), longest(9)), expected);
}

#[test]
fn cavities_stay_empty_and_overlaps_are_refused() {
    let inner = || box_surface(Vec3::new(0.25, 0.25, 0.25), Vec3::new(0.75, 0.75, 0.75));
    let hollow = mesh_of(&join(unit_box(), flip(inner())), longest(4));
    assert_eq!(hollow.report.voxel_count, 64 - 8);
    assert!((hollow.report.surface_volume - 0.875).abs() < 1e-12);
    assert!(hollow.report.relative_volume_error < 1e-12);
    assert_conforming(&hollow);

    let nested = join(unit_box(), inner());
    let e = refusal(&nested, longest(4));
    assert_eq!(e, VoxelMeshError::OverlappingSurface);
}

/// Faces, edges and vertices of the surface pass exactly through rays and cell centres.
#[test]
fn surfaces_through_cell_centres_are_classified_consistently() {
    // Two boxes abutting at x = 0.5, the middle of the centre cell of a 5-cell grid.
    let left = box_surface(Vec3::ZERO, Vec3::new(0.5, 1.0, 1.0));
    let right = box_surface(Vec3::new(0.5, 0.0, 0.0), Vec3::new(1.0, 1.0, 1.0));
    let v = mesh_of(&join(left, right), longest(5));
    assert_eq!(v.report.voxel_count, 125);
    assert_eq!(v.report.connected_components, 1);

    // A slab two cells thick with both faces through cell centres keeps its thickness on
    // every axis. The corner boxes only pin the grid to unit cells.
    let corners = join(
        unit_box(),
        box_surface(Vec3::new(5.0, 5.0, 5.0), Vec3::new(6.0, 6.0, 6.0)),
    );
    for axis in 0..3 {
        let at = |c: f64, other: f64| {
            let mut p = [other; 3];
            p[axis] = c;
            Vec3::new(p[0], p[1], p[2])
        };
        let slab = box_surface(at(1.5, 2.0), at(3.5, 3.0));
        let v = mesh_of(&join(corners.clone(), slab), longest(6));
        assert_eq!((v.report.voxel_count, v.report.repaired_voxels), (4, 0));
        assert_eq!(v.report.connected_components, 3);
        assert!(v.report.relative_volume_error < 1e-12);
    }

    // An octahedron whose vertices and edges lie on the central rows of cells.
    let vertices = vec![
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, -1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(0.0, 0.0, -1.0),
    ];
    let mut triangles = Vec::new();
    for [a, b] in [[0, 2], [2, 1], [1, 3], [3, 0]] {
        triangles.push([a, b, 4]);
        triangles.push([b, a, 5]);
    }
    let v = mesh_of(&(vertices, triangles), longest(41));
    assert!((v.report.surface_volume - 4.0 / 3.0).abs() < 1e-12);
    assert!(v.report.relative_volume_error < 0.03, "{:?}", v.report);
    assert_conforming(&v);
}

#[test]
fn edge_and_corner_contacts_are_joined_and_reported() {
    let a = unit_box();
    let edge_mate = box_surface(Vec3::new(1.0, 1.0, 0.0), Vec3::new(2.0, 2.0, 1.0));
    let v = mesh_of(&join(a.clone(), edge_mate), longest(2));
    assert_eq!((v.report.voxel_count, v.report.repaired_voxels), (3, 1));
    assert_eq!(v.report.connected_components, 1);
    assert!((v.report.absolute_volume_error - 1.0).abs() < 1e-12);
    assert!((v.report.relative_volume_error - 0.5).abs() < 1e-12);
    assert_conforming(&v);

    let corner_mate = box_surface(Vec3::new(1.0, 1.0, 1.0), Vec3::new(2.0, 2.0, 2.0));
    let v = mesh_of(&join(a.clone(), corner_mate), longest(2));
    assert_eq!((v.report.voxel_count, v.report.repaired_voxels), (4, 2));
    assert_eq!(v.report.connected_components, 1);
    assert_conforming(&v);

    let apart = box_surface(Vec3::new(2.0, 0.0, 0.0), Vec3::new(3.0, 1.0, 1.0));
    let v = mesh_of(&join(a, apart), longest(6));
    assert_eq!(v.report.repaired_voxels, 0);
    assert_eq!(v.report.connected_components, 2);
    assert_conforming(&v);
}
