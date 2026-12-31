//! Builds one tile: voxels from triangles, then polygons from voxels, by the
//! stages of Recast. A tile depends on nothing but what is handed in here, so
//! tiles can be built in any order and on any thread.

use std::sync::Arc;

use foundation::vec::Vec3;
use glam::{Vec2 as GVec2, Vec3 as GVec3, Vec3A};
use rerecast::{
    Aabb3d, AreaType, BuildContoursFlags, CompactHeightfield, ConvexVolume, DetailNavmesh,
    Heightfield, HeightfieldBuilder, PolygonNavmesh,
};

use crate::again::{self, Part, Workings};
use crate::erode::erode;
use crate::field::Field;
use crate::geom::{cross, flat};
use crate::outline::{Frame, Outlines, UNIT};
use crate::polygons::{Relief, surface};
use crate::room::Room;
use crate::tile::{BORDER, Detail, MAX_CORNERS, NO_NEIGHBOR, Poly, TileData};
use crate::types::{AgentShape, BuildSettings, Method, Volume};

/// A triangle with the area type it gives to the ground on it.
#[derive(Clone, Copy)]
pub(crate) struct Triangle {
    pub corners: [Vec3; 3],
    pub area: u8,
    /// Which of the tile's solid bodies it closes, counted from 1. 0 is none of them.
    pub solid: u32,
}

/// The settings in voxels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Grid {
    pub cell: f32,
    pub cell_height: f32,
    pub tile_cells: u16,
    pub border: u16,
    /// The agent's radius in metres.
    pub agent_radius: f32,
    pub height: u16,
    pub climb: u16,
    /// How far apart in height the neighbours of a voxel can be before it is a ledge.
    pub ledge: u16,
    pub min_slope_normal: f32,
    /// The highest step and the height of the agent in metres.
    pub max_climb: f32,
    pub tall: f32,
    /// Whether several steps of a stair may lie in one column.
    pub coarse: bool,
}

impl Grid {
    pub(crate) fn new(shape: &AgentShape, settings: &BuildSettings) -> Self {
        let radius = (shape.radius / settings.cell_size - 1.0e-3).ceil().max(0.0) as u16;
        let climb = (shape.max_climb / settings.cell_height + 1.0e-3).floor() as u16;
        Self {
            cell: settings.cell_size,
            cell_height: settings.cell_height,
            tile_cells: settings.tile_cells,
            // As far as what is in the way of somebody at the edge can be, and a column each for the
            // outline beside it and for the faces that reach into that.
            border: radius + 2,
            agent_radius: shape.radius,
            height: ((shape.height / settings.cell_height - 1.0e-3).ceil() as u16).max(3),
            climb,
            ledge: climb,
            min_slope_normal: libm::cosf(shape.max_slope),
            max_climb: shape.max_climb,
            tall: shape.height,
            coarse: false,
        }
    }

    pub(crate) fn tile_size(&self) -> f32 {
        f32::from(self.tile_cells) * self.cell
    }

    /// How far outside itself a tile looks.
    pub(crate) fn margin(&self) -> f32 {
        f32::from(self.border) * self.cell
    }
}

/// The open voxels over a square of `width` columns a side whose low corner is at `corner`,
/// with everything marked in which an agent cannot stand. `None` where there is nothing to
/// stand on.
pub(crate) fn voxels(
    corner: (f32, f32),
    width: u16,
    grid: &Grid,
    triangles: &[Triangle],
    volumes: &[&Volume],
) -> Result<Option<CompactHeightfield>, String> {
    let (cell, cell_height) = (grid.cell, grid.cell_height);
    let mut low = f32::MAX;
    let mut high = f32::MIN;
    for triangle in triangles {
        for corner in triangle.corners {
            low = low.min(corner.y);
            high = high.max(corner.y);
        }
    }
    if low > high {
        return Ok(None);
    }
    // Voxel floors sit half a voxel off the multiples of their height, so that
    // ground at a round height always lands in the same voxel.
    let bottom = ((low / cell_height).floor() - 0.5) * cell_height;
    let top = high + f32::from(grid.height) * cell_height;
    if (top - bottom) / cell_height > 60_000.0 {
        return Err("the geometry over one tile is too tall for the voxel height".into());
    }

    let min = GVec3::new(corner.0, bottom, corner.1);
    let max = GVec3::new(
        min.x + f32::from(width) * cell,
        top,
        min.z + f32::from(width) * cell,
    );
    let mut heights = HeightfieldBuilder {
        aabb: Aabb3d { min, max },
        cell_size: cell,
        cell_height,
    }
    .build()
    .map_err(|error| error.to_string())?;

    for triangle in triangles {
        let [a, b, c] = triangle.corners;
        let normal = cross3(b - a, c - a);
        let length = normal.length();
        if length <= 1.0e-12 {
            continue;
        }
        let area = if normal.y / length > grid.min_slope_normal {
            AreaType(triangle.area + 1)
        } else {
            AreaType::NOT_WALKABLE
        };
        let corners = triangle.corners.map(|at| Vec3A::new(at.x, at.y, at.z));
        heights
            .rasterize_triangle(corners, area, grid.climb)
            .map_err(|error| error.to_string())?;
    }

    fill_solids(&mut heights, grid, width, min, triangles)?;
    heights.filter_low_hanging_walkable_obstacles(grid.climb);
    heights.filter_ledge_spans(grid.height, grid.ledge);
    heights.filter_walkable_low_height_spans(grid.height);
    let mut open = heights
        .into_compact(grid.height, grid.climb)
        .map_err(|error| error.to_string())?;
    if open.spans.is_empty() {
        return Ok(None);
    }

    let convex = |volume: &Volume, area: AreaType| ConvexVolume {
        vertices: volume
            .outline
            .iter()
            .map(|&[x, z]| GVec2::new(x, z))
            .collect(),
        min_y: volume.min_y,
        max_y: volume.max_y,
        area,
    };
    // Blocked ground goes first, so that agents keep their radius away from it.
    let blocked: Vec<&Volume> = volumes
        .iter()
        .copied()
        .filter(|volume| volume.area.is_none())
        .collect();
    for volume in &blocked {
        open.mark_convex_poly_area(&convex(volume, AreaType::NOT_WALKABLE));
    }
    erode(&mut open, grid, grid.agent_radius, triangles, &blocked);
    for volume in volumes {
        if let Some(area) = volume.area {
            open.mark_convex_poly_area(&convex(volume, AreaType(area + 1)));
        }
    }
    Ok(Some(open))
}

/// For a tile that play changes: how it was built before, if that is known, and then how it was
/// built now.
pub(crate) struct Remembered<'a> {
    /// The sources that the triangles come from, one after the other.
    pub parts: &'a [Part],
    pub workings: &'a mut Option<Arc<Workings>>,
}

pub(crate) fn build_tile(
    coord: (i32, i32),
    grid: &Grid,
    settings: &BuildSettings,
    triangles: &[Triangle],
    volumes: &[&Volume],
    remembered: Option<Remembered>,
) -> Result<TileData, String> {
    let cell = grid.cell;
    let origin_x = coord.0 as f32 * grid.tile_size();
    let origin_z = coord.1 as f32 * grid.tile_size();
    let corner = (origin_x - grid.margin(), origin_z - grid.margin());
    let width = grid.tile_cells + 2 * grid.border;
    if settings.method == Method::Own {
        let origin = [origin_x, origin_z];
        return own_tile(origin, grid, settings, triangles, volumes, remembered);
    }
    let Some(mut open) = voxels(corner, width, grid, triangles, volumes)? else {
        return Ok(TileData::default());
    };

    open.build_distance_field();
    open.build_regions(
        grid.border,
        settings.min_region_cells,
        settings.merge_region_cells,
    )
    .map_err(|error| error.to_string())?;
    let max_edge = (settings.max_edge_length / cell).clamp(0.0, f32::from(u16::MAX)) as u16;
    let contours = open.build_contours(
        settings.max_simplification_error,
        max_edge,
        BuildContoursFlags::default(),
    );
    if contours.contours.iter().all(|c| c.vertices.len() < 3) {
        return Ok(TileData::default());
    }
    let polygons = contours
        .into_polygon_mesh(MAX_CORNERS as u16)
        .map_err(|error| error.to_string())?;
    if polygons.polygon_count() == 0 {
        return Ok(TileData::default());
    }
    if polygons.polygon_count() >= usize::from(BORDER) {
        return Err("too many polygons in one tile".into());
    }
    let detail = DetailNavmesh::new(
        &polygons,
        &open,
        settings.detail_sample_distance,
        settings.detail_max_error,
    )
    .map_err(|error| error.to_string())?;
    convert(&polygons, &detail, grid, (origin_x, origin_z))
}

/// The surface of a tile whose low corner is at `origin`, by our own stages.
fn own_tile(
    origin: [f32; 2],
    grid: &Grid,
    settings: &BuildSettings,
    triangles: &[Triangle],
    volumes: &[&Volume],
    remembered: Option<Remembered>,
) -> Result<TileData, String> {
    let width = usize::from(grid.tile_cells + 2 * grid.border);
    let low = origin.map(|v| v - grid.margin());
    let (mut field, mut room) = if let Some(Remembered { parts, workings }) = remembered {
        let before = workings.take();
        let before = before.as_deref();
        let (field, room, now) = again::lay(low, width, grid, triangles, parts, volumes, before);
        *workings = Some(Arc::new(now));
        (field, room)
    } else {
        let field = Field::new(low, width, grid, triangles, volumes);
        let blocked: Vec<&Volume> = volumes
            .iter()
            .copied()
            .filter(|volume| volume.area.is_none())
            .collect();
        let room = Room::new(&field, grid, grid.agent_radius, triangles, &blocked);
        (field, room)
    };
    if field.spots.is_empty() {
        return Ok(TileData::default());
    }
    room.squeeze(&field, grid.agent_radius, false);
    for volume in volumes {
        if let Some(area) = volume.area {
            field.mark(volume, area + 1, grid);
        }
    }
    // How each side of a line may differ from the outline: hardly any of it may go through what
    // is in the way, while a little free ground is no great loss.
    let stray = settings.max_simplification_error * UNIT as f32;
    let frame = Frame {
        border: usize::from(grid.border),
        cells: usize::from(grid.tile_cells),
        radius: grid.agent_radius,
        least: usize::from(settings.min_region_cells),
        into: 0.15 * stray,
        cut: 0.7 * stray,
        off: 0.5 * stray,
        between: 0.6 * stray,
    };
    let relief = Relief {
        error: settings.detail_max_error,
        spacing: settings.detail_sample_distance,
        step: grid.max_climb + grid.cell_height,
    };
    let outlines = Outlines::new(&field, &room, &frame);
    surface(&field, &outlines, &frame, &relief, origin)
}

/// The faces of a solid body leave its inside open, where the ground that it stands on would
/// stay. Each column of voxels that it covers is filled from its lowest face to its highest.
/// The triangles of one body follow each other.
fn fill_solids(
    heights: &mut Heightfield,
    grid: &Grid,
    width: u16,
    min: GVec3,
    triangles: &[Triangle],
) -> Result<(), String> {
    let cell = grid.cell;
    let last = usize::from(width) - 1;
    let column = |at: f32, from: f32| (((at - from) / cell).floor().max(0.0) as usize).min(last);
    let middle = |column: usize, from: f32| from + (column as f32 + 0.5) * cell;
    let mut covered = Vec::new();
    for body in triangles.chunk_by(|a, b| a.solid == b.solid) {
        if body.first().is_none_or(|triangle| triangle.solid == 0) {
            continue;
        }
        let corners = body.iter().flat_map(|triangle| triangle.corners);
        let (low, high) = corners.fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(low, high), at| (low.min(at), high.max(at)),
        );
        let (left, front) = (column(low.x, min.x), column(low.z, min.z));
        let (right, back) = (column(high.x, min.x), column(high.z, min.z));
        let across = right - left + 1;
        covered.clear();
        covered.resize(across * (back - front + 1), (f32::MAX, f32::MIN));
        for triangle in body {
            let [a, b, c] = triangle.corners;
            let (ab, ac) = (b - a, c - a);
            let twice = ab.x * ac.z - ab.z * ac.x;
            // Upright faces cover no column of their own.
            if twice.abs() <= 1.0e-9 {
                continue;
            }
            let (from, to) = (a.min(b).min(c), a.max(b).max(c));
            for z in column(from.z, min.z)..=column(to.z, min.z) {
                for x in column(from.x, min.x)..=column(to.x, min.x) {
                    let (px, pz) = (middle(x, min.x) - a.x, middle(z, min.z) - a.z);
                    let u = (px * ac.z - pz * ac.x) / twice;
                    let v = (ab.x * pz - ab.z * px) / twice;
                    if u >= -1.0e-4 && v >= -1.0e-4 && u + v <= 1.0 + 1.0e-4 {
                        let y = a.y + u * ab.y + v * ac.y;
                        let (low, high) = &mut covered[(z - front) * across + (x - left)];
                        (*low, *high) = (low.min(y), high.max(y));
                    }
                }
            }
        }
        for (index, &(low, high)) in covered.iter().enumerate() {
            if low >= high {
                continue;
            }
            // An upright sliver in the middle of the column fills it from end to end.
            let x = middle(left + index % across, min.x);
            let z = middle(front + index / across, min.z);
            let half = 0.25 * cell;
            let sliver = [
                Vec3A::new(x - half, low, z),
                Vec3A::new(x + half, low, z),
                Vec3A::new(x, high, z),
            ];
            heights
                .rasterize_triangle(sliver, AreaType::NOT_WALKABLE, grid.climb)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(
        a.y * b.z - a.z * b.y,
        a.z * b.x - a.x * b.z,
        a.x * b.y - a.y * b.x,
    )
}

fn convert(
    mesh: &PolygonNavmesh,
    detail: &DetailNavmesh,
    grid: &Grid,
    origin: (f32, f32),
) -> Result<TileData, String> {
    // A voxel's floor is the ground it was filled by, half a voxel up; the
    // detail triangles are one voxel higher still.
    let half = 0.5 * grid.cell_height;
    let vertices: Vec<Vec3> = mesh
        .vertices
        .iter()
        .map(|v| {
            Vec3::new(
                origin.0 + f32::from(v.x) * grid.cell,
                mesh.aabb.min.y + f32::from(v.y) * grid.cell_height - half,
                origin.1 + f32::from(v.z) * grid.cell,
            )
        })
        .collect();
    let stride = usize::from(mesh.max_vertices_per_polygon);
    let mut data = TileData {
        vertices,
        ..TileData::default()
    };
    let mut triangles = Vec::new();
    for index in 0..mesh.polygon_count() {
        let from = &mesh.polygons[index * stride..][..stride];
        let behind = &mesh.polygon_neighbors[index * stride..][..stride];
        let count = from
            .iter()
            .take_while(|&&v| v != PolygonNavmesh::NO_INDEX)
            .count()
            .min(MAX_CORNERS);
        let mut poly = Poly {
            corners: [0; MAX_CORNERS],
            neighbors: [NO_NEIGHBOR; MAX_CORNERS],
            count: count as u8,
            area: mesh.areas[index].0.saturating_sub(1),
        };
        poly.corners[..count].copy_from_slice(&from[..count]);
        poly.neighbors[..count].copy_from_slice(&behind[..count]);
        // From one of its corners, not from the origin: far from there the
        // products of whole coordinates lose the digits that decide the sign.
        let first = data.vertices[usize::from(poly.corners[0])];
        let area: f32 = (0..count)
            .map(|i| {
                let a = data.vertices[usize::from(poly.corners[i])];
                let b = data.vertices[usize::from(poly.corners[(i + 1) % count])];
                cross(flat(a - first), flat(b - first))
            })
            .sum();
        if area < 0.0 {
            let mut turned = poly.clone();
            for i in 0..count {
                turned.corners[i] = poly.corners[count - 1 - i];
                turned.neighbors[i] = poly.neighbors[(2 * count - 2 - i) % count];
            }
            poly = turned;
        }
        data.polys.push(poly);

        let sub = &detail.meshes[index];
        let points =
            &detail.vertices[sub.base_vertex_index as usize..][..sub.vertex_count as usize];
        let first = triangles.len() as u32;
        for triangle in
            &detail.triangles[sub.base_triangle_index as usize..][..sub.triangle_count as usize]
        {
            triangles.push(triangle.map(|corner| {
                let at = points[usize::from(corner)];
                Vec3::new(at.x, at.y - half - grid.cell_height, at.z)
            }));
        }
        data.details.push(Detail {
            first,
            count: sub.triangle_count,
        });
    }
    data.follow(&triangles)?;
    Ok(data)
}
