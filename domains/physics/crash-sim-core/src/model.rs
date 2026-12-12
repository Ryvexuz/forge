use crate::vec3::Vec3;
use crate::Beam;
use std::collections::BTreeMap;

/// The newest version this parser reads. Every older version still loads: version 2 only adds
/// the car sections, version 3 only the `solid` and `tet` lines, and version 4 the `weld`,
/// `cut`, `seam`, and `voronoi` lines, so one parser reads all four, and a file may not use a line
/// newer than its version (docs/FORMAT.md, "Versions").
pub const VERSION: u32 = 4;

/// The most `weld` lines a body may have. A car's spot welds are numbered in the thousands;
/// 100 000 leaves room for a full body and bounds a hostile file. The next line is refused.
pub const MAX_WELDS: usize = 100_000;

/// The most `cut` lines a body may have. A blade is a scene tool, not a mesh element.
/// The next line past this is refused.
pub const MAX_CUTS: usize = 10_000;

/// How many Voronoi seeds one `voronoi` line may ask for. Three is the smallest count the
/// line accepts. Sixteen keeps the half-space clip cheap. A body has at most one such line.
pub const MAX_VORONOI_SEEDS: u32 = 16;

/// The smallest rest volume (m^3) a `tet` may have: 1 mm^3 (inclusive). A tet below it is
/// refused by name, which also refuses four coplanar or collinear nodes (volume 0).
pub const TET_MIN_VOLUME: f64 = 1e-9;

/// The smallest shape ratio a `tet` may have: its rest volume over the cube of its longest
/// edge. A regular tet has 0.118 and each of the 6 tets of a cube cut along its diagonal 0.032;
/// below this a tet is a sliver, which also catches four nodes that are coplanar in decimal
/// but whose rounded coordinates leave a volume above `TET_MIN_VOLUME` at a large size.
pub const TET_MIN_SHAPE: f64 = 1e-6;

/// The most `solid` lines a body may have. A solid is the material of one zone; m5 uses one
/// (`crush_solid`, docs/M5-SOLVER.md section 8), and 1 000 leaves room for a body with a solid
/// per part while bounding a hostile file. The 1 001st `solid` line is refused by name.
pub const MAX_SOLIDS: usize = 1000;

/// The most `tet` lines a body may have. The m5 solver takes at most `m5_max_tets` = 300
/// (docs/M5-SOLVER.md section 8), but that is the solver's cap, not the format's: the format
/// should also hold a finer crush zone for a mesh study, or a whole car in tets (about 60 000
/// at 10 cm cells, 480 000 at 5 cm), and a 1e6-tet body that the solver itself must refuse
/// (n20-11 R10). At the cap a parse holds of the order of 100 MB of tet records (an estimate
/// from the record sizes, not measured), which bounds a hostile file.
/// The 1 000 001st `tet` line is refused by name.
pub const MAX_TETS: usize = 1_000_000;


#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: String,
    /// Spring stiffness (N/m), > 0.
    pub stiffness: f64,
    /// Axial damping (N*s/m), >= 0.
    pub damping: f64,
    /// Strain beyond which a beam deforms permanently (used from nb-34 on).
    pub yield_strain: Option<f64>,
    /// Strain beyond which a beam breaks (used from nb-35 on).
    pub break_strain: Option<f64>,
    /// Fraction of stored elastic energy returned on unloading, finite and in (0, 1].
    pub unload_return: Option<f64>,
    /// Elastic axial force (N) past which a beam of this material fractures. None
    /// leaves the beam unbreakable by force. Must be > 0 when set.
    pub fail_force: Option<f64>,
}

/// A solid (version 3): the material of a set of tets. Units in docs/FORMAT.md; the law that
/// uses them is m5's (docs/M5-SOLVER.md section 8). `Body::build` and `Sim` do not read it.
#[derive(Clone, Debug, PartialEq)]
pub struct Solid {
    pub name: String,
    /// Crush stress of the solid at zero compaction (Pa), > 0.
    pub plateau_stress: f64,
    /// Elastic strain at which the solid starts crushing (1), > 0 and < 1.
    pub yield_strain: f64,
    /// Damping ratio (1), >= 0 and <= 1.
    pub damping_ratio: f64,
}

/// A linear tetrahedron (version 3) on four nodes of the body. Its rest shape is the nodes'
/// positions in the file, oriented so that its rest volume
/// `(b - a) . ((c - a) x (d - a)) / 6` is positive. `Body::build` and `Sim` do not read it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tet {
    /// Node ids, in file order: four distinct declared nodes.
    pub nodes: [u32; 4],
    /// Name of a solid of the body.
    pub solid: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: u32,
    pub pos: Vec3,
    /// kg, > 0.
    pub mass: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BodyBeam {
    /// Node ids.
    pub a: u32,
    pub b: u32,
    /// Name of a material of the body.
    pub material: String,
    /// Rest length (m), > 0. The distance between the two nodes unless the file gave it.
    pub rest: f64,
}

/// A spot weld (version 4): an axial joint between two nodes. The rest length is the
/// distance between those nodes. It tears in tension at `strength` (N).
#[derive(Clone, Debug, PartialEq)]
pub struct SpotWeld {
    /// Node ids.
    pub a: u32,
    pub b: u32,
    /// Tensile force (N) that tears the weld. > 0.
    pub strength: f64,
    /// Spring stiffness (N/m), > 0.
    pub stiffness: f64,
    /// Axial damping (N s/m), >= 0. Zero is omitted by `write`.
    pub damping: f64,
}

/// A cutting blade (version 4): the capsule of radius `radius` (m) around the segment
/// from `p0` to `p1`. `energy` is the fracture energy (J) a beam must pay to be severed.
#[derive(Clone, Debug, PartialEq)]
pub struct Blade {
    pub p0: Vec3,
    pub p1: Vec3,
    /// Metres, > 0.
    pub radius: f64,
    /// Joules, > 0.
    pub energy: f64,
}

/// How a version-4 seam halves a body. The numbers are the file's. See docs/physics/halve.md.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeamMode {
    /// Tensile section force pulls the two sides apart.
    Pull,
    /// Lateral impact spends kinetic energy along the seam normal.
    Side,
    /// A narrow pole severs the members that cross the seam.
    Pole,
    /// Tension after the two sides have rolled at least a right angle.
    Roll,
}

impl SeamMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SeamMode::Pull => "pull",
            SeamMode::Side => "side",
            SeamMode::Pole => "pole",
            SeamMode::Roll => "roll",
        }
    }
}

/// One seam (version 4). `through` and `normal` are stored as written. Pole fields
/// are zero unless `mode` is `Pole`. `strength` is zero for side and pole; `energy`
/// is zero for pull and roll.
#[derive(Clone, Debug, PartialEq)]
pub struct SeamLine {
    pub mode: SeamMode,
    pub through: Vec3,
    pub normal: Vec3,
    /// Newtons, > 0 for pull and roll. Zero otherwise.
    pub strength: f64,
    /// Joules, > 0 for side and pole. Zero otherwise.
    pub energy: f64,
    pub pole0: Vec3,
    pub pole1: Vec3,
    /// Metres, > 0 for a pole. Zero otherwise.
    pub radius: f64,
}

/// The most `seam` lines a body may have.
pub const MAX_SEAMS: usize = 16;

/// One opt-in Voronoi fracture of a named group. Absent on `Body` means the body never
/// shatters into debris. See docs/physics/voronoi.md.
#[derive(Clone, Debug, PartialEq)]
pub struct VoronoiRegion {
    pub group: String,
    /// Seed count, 3..=`MAX_VORONOI_SEEDS`.
    pub seeds: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    /// Node ids, in file order, at least one, no repeats.
    pub nodes: Vec<u32>,
}

/// Start velocity (m/s) of every node of a group.
#[derive(Clone, Debug, PartialEq)]
pub struct Velocity {
    pub group: String,
    pub velocity: Vec3,
}

/// A collider plane: the side the normal points to is free space.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    pub point: Vec3,
    pub normal: Vec3,
}

/// A wheel (version 2). It hangs from the centroid of its mount nodes: at the start its centre
/// is that centroid minus its suspension's rest length along y (`Body::wheel_start_center`).
#[derive(Clone, Debug, PartialEq)]
pub struct Wheel {
    pub name: String,
    /// Chassis node ids the suspension acts on, in file order, at least one, no repeats.
    pub mount: Vec<u32>,
    /// Tyre outer radius (m), > 0.
    pub radius: f64,
    /// Tyre width (m), > 0.
    pub width: f64,
    /// Unsprung mass (kg), > 0.
    pub mass: f64,
    /// Moment of inertia about the axle (kg m^2), > 0.
    pub inertia: f64,
    pub steerable: bool,
    pub driven: bool,
    pub braked: bool,
}

/// The spring-damper between a wheel centre and its mount point, along the chassis' up axis.
/// Lengths are mount point to wheel centre (m).
#[derive(Clone, Debug, PartialEq)]
pub struct Suspension {
    pub wheel: String,
    /// Spring rate (N/m), > 0.
    pub spring: f64,
    /// Damper rate (N s/m), >= 0.
    pub damper: f64,
    /// Length at which the spring carries no force, and the length at the start (m).
    pub rest: f64,
    /// Shortest length (bump stop), >= 0 (m).
    pub travel_min: f64,
    /// Longest length (droop stop) (m). travel_min < rest < travel_max.
    pub travel_max: f64,
}

/// A wheel's tyre. Units in docs/FORMAT.md; the model that uses them is nb-39's
/// (docs/PHYSICS.md).
#[derive(Clone, Debug, PartialEq)]
pub struct Tyre {
    pub wheel: String,
    /// Friction coefficient: the largest horizontal force is mu times the normal load. > 0.
    pub mu: f64,
    /// Radial (vertical) spring rate (N/m), > 0.
    pub radial_stiffness: f64,
    /// Radial damping (N s/m), >= 0.
    pub radial_damping: f64,
    /// Longitudinal force per unit normal load per unit slip ratio (1), > 0.
    pub long_stiffness: f64,
    /// Lateral force per unit normal load per radian of slip angle (1/rad), > 0.
    pub lat_stiffness: f64,
}

/// What full inputs mean. Torques are totals over the driven (braked) wheels.
#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    /// Road-wheel angle of a steerable wheel at full steer (degrees), 0 < a < 90.
    pub max_steer_deg: f64,
    /// Total drive torque at full throttle (N m), > 0.
    pub max_drive_torque: f64,
    /// Total brake torque at full brake (N m), > 0.
    pub max_brake_torque: f64,
    /// Rolling resistance coefficient c_rr (1: newtons of rolling resistance per newton of
    /// normal load), >= 0, from the optional `rolling_resistance` key. None when the line has
    /// no such key, which the vehicle code reads as 0 (no rolling resistance, as before the key
    /// existed).
    pub rolling_resistance: Option<f64>,
    /// Aero drag area CdA (m^2: drag coefficient times frontal area), >= 0, from the optional
    /// `drag_area` key. None when the line has no such key, which the vehicle code reads as 0.
    pub drag_area: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub materials: Vec<Material>,
    /// Version 3: in file order, names unique.
    pub solids: Vec<Solid>,
    pub nodes: Vec<Node>,
    pub beams: Vec<BodyBeam>,
    /// Version 3: in file order, no two on the same set of nodes.
    pub tets: Vec<Tet>,
    /// Version 4: spot welds, in file order.
    pub welds: Vec<SpotWeld>,
    /// Version 4: cutting blades, in file order.
    pub cuts: Vec<Blade>,
    /// Version 4: seams that can halve the body, in file order. Empty unless the file opts in.
    pub seams: Vec<SeamLine>,
    /// Version 4: at most one. The group is shattered into rigid debris after a fracture
    /// in that group. None on every current scenario and both NHTSA cars.
    pub voronoi: Option<VoronoiRegion>,
    pub groups: Vec<Group>,
    pub velocities: Vec<Velocity>,
    /// Version 2: in file order. Every wheel has exactly one suspension and one tyre, and a
    /// body with wheels has `controls`; a body without wheels has none of the four.
    pub wheels: Vec<Wheel>,
    pub suspensions: Vec<Suspension>,
    pub tyres: Vec<Tyre>,
    pub controls: Option<Controls>,
    pub planes: Vec<Plane>,
}

/// A body turned into the arrays a `Sim` is made of, one entry per node in file order.
#[derive(Clone, Debug)]
pub struct Built {
    pub pos: Vec<Vec3>,
    pub vel: Vec<Vec3>,
    pub beams: Vec<Beam>,
    pub mass: Vec<f64>,
}

impl Body {
    /// Index (file order) of the node with this id.
    pub fn node_index(&self, id: u32) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    /// The suspension of the wheel with this name.
    pub fn suspension(&self, wheel: &str) -> Option<&Suspension> {
        self.suspensions.iter().find(|s| s.wheel == wheel)
    }

    /// The tyre of the wheel with this name.
    pub fn tyre(&self, wheel: &str) -> Option<&Tyre> {
        self.tyres.iter().find(|t| t.wheel == wheel)
    }

    /// Where the named wheel's centre is at the start: the centroid of its mount nodes minus
    /// its suspension's rest length along y. None if there is no such wheel, or it has no
    /// suspension or a mount node is missing (a body `parse` produced always has them).
    pub fn wheel_start_center(&self, wheel: &str) -> Option<Vec3> {
        let w = self.wheels.iter().find(|w| w.name == wheel)?;
        let s = self.suspension(wheel)?;
        let mut sum = Vec3::ZERO;
        for id in &w.mount {
            sum += self.nodes[self.node_index(*id)?].pos;
        }
        let c = sum * (1.0 / w.mount.len() as f64);
        Some(Vec3::new(c.x, c.y - s.rest, c.z))
    }

    /// Positions, start velocities, beams (stiffness and damping from the material) and
    /// masses, node indices in file order. The chassis only: wheels are built by the vehicle
    /// code (nb-39). Solids and tets are not built (they add no mass and no beam).
    pub fn build(&self) -> Built {
        let idx: BTreeMap<u32, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i))
            .collect();
        let mut vel = vec![Vec3::ZERO; self.nodes.len()];
        for v in &self.velocities {
            let g = self
                .groups
                .iter()
                .find(|g| g.name == v.group)
                .expect("velocity names an existing group");
            for id in &g.nodes {
                vel[idx[id]] = v.velocity;
            }
        }
        let beams = self
            .beams
            .iter()
            .map(|b| {
                let m = self
                    .materials
                    .iter()
                    .find(|m| m.name == b.material)
                    .expect("beam names an existing material");
                Beam {
                    a: idx[&b.a],
                    b: idx[&b.b],
                    rest: b.rest,
                    stiffness: m.stiffness,
                    damping: m.damping,
                }
            })
            .collect();
        Built {
            pos: self.nodes.iter().map(|n| n.pos).collect(),
            vel,
            beams,
            mass: self.nodes.iter().map(|n| n.mass).collect(),
        }
    }
}
