//! A built surface as bytes: magic, version, length, contents and the SHA-256
//! of all of it. Numbers are little-endian. Damaged or unknown data is refused.

use std::collections::BTreeSet;

use foundation::sha256::sha256;
use foundation::vec::Vec3;
use threads::Pool;

use crate::mesh::NavMesh;
use crate::tile::{BORDER, Detail, MAX_CORNERS, NO_NEIGHBOR, Poly, TileData};
use crate::types::{AREA_COUNT, AgentShape, BuildSettings, Error, Link, Method, usable_point};

const MAGIC: &[u8; 4] = b"FGNV";
const VERSION: u32 = 3;
const HEADER: usize = 16;
const DIGEST: usize = 32;

pub(crate) struct Writer(pub Vec<u8>);

impl Writer {
    pub fn u8(&mut self, value: u8) {
        self.0.push(value);
    }
    pub fn u16(&mut self, value: u16) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }
    pub fn point(&mut self, value: Vec3) {
        self.f32(value.x);
        self.f32(value.y);
        self.f32(value.z);
    }
}

pub(crate) struct Reader<'a>(pub &'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (value, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(Error::Load("the data ends too early"))?;
        self.0 = rest;
        Ok(*value)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn point(&mut self) -> Result<Vec3, Error> {
        let point = Vec3::new(self.f32()?, self.f32()?, self.f32()?);
        if usable_point(point) {
            Ok(point)
        } else {
            Err(Error::Load("a point is not finite or too far"))
        }
    }
    /// A number of items of at least `size` bytes each that can still follow.
    fn count(&mut self, size: usize) -> Result<usize, Error> {
        let count = self.u32()? as usize;
        if count > self.0.len() / size {
            return Err(Error::Load("a count is larger than the data"));
        }
        Ok(count)
    }
}

impl NavMesh {
    /// The built tiles and the links. Geometry, volumes and tiles still waiting
    /// to be built are not in it.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Writer(Vec::new());
        out.0.extend_from_slice(MAGIC);
        out.u32(VERSION);
        out.u64(0);
        let (shape, settings) = (self.shape, &self.settings);
        for value in [shape.radius, shape.height, shape.max_climb, shape.max_slope] {
            out.f32(value);
        }
        out.f32(settings.cell_size);
        out.f32(settings.cell_height);
        out.u16(settings.tile_cells);
        out.u16(settings.min_region_cells);
        out.u16(settings.merge_region_cells);
        for value in [
            settings.max_edge_length,
            settings.max_simplification_error,
            settings.detail_sample_distance,
            settings.detail_max_error,
        ] {
            out.f32(value);
        }
        out.u8(settings.method as u8);
        out.u32(self.coords.len() as u32);
        for &coord in self.coords.keys() {
            let Some(tile) = self.tile(coord) else {
                continue;
            };
            out.u32(coord.0 as u32);
            out.u32(coord.1 as u32);
            out.u64(tile.input_hash);
            write_tile(&mut out, &tile.data);
        }
        out.u32(self.links.len() as u32);
        for (&id, state) in &self.links {
            let link = state.link;
            out.u64(id);
            out.point(link.start);
            out.point(link.end);
            out.f32(link.snap_radius);
            out.u8(u8::from(link.bidirectional));
            out.u8(link.area);
            out.f32(link.extra_cost);
            out.u8(u8::from(state.enabled));
        }
        let length = (out.0.len() - HEADER) as u64;
        out.0[8..HEADER].copy_from_slice(&length.to_le_bytes());
        let digest = sha256(&out.0);
        out.0.extend_from_slice(&digest);
        out.0
    }

    /// A surface saved by [`NavMesh::to_bytes`], built by `pool` from then
    /// on.
    pub fn from_bytes(bytes: &[u8], pool: Pool) -> Result<Self, Error> {
        if bytes.len() < HEADER + DIGEST || &bytes[..4] != MAGIC {
            return Err(Error::Load("this is not a saved surface"));
        }
        let mut header = Reader(&bytes[4..HEADER]);
        if header.u32()? != VERSION {
            return Err(Error::Load("saved by another version"));
        }
        let (body, digest) = bytes.split_at(bytes.len() - DIGEST);
        if header.u64()? != (body.len() - HEADER) as u64 || sha256(body) != digest {
            return Err(Error::Load("the data is damaged"));
        }
        let mut input = Reader(&body[HEADER..]);
        let shape = AgentShape {
            radius: input.f32()?,
            height: input.f32()?,
            max_climb: input.f32()?,
            max_slope: input.f32()?,
        };
        let settings = BuildSettings {
            cell_size: input.f32()?,
            cell_height: input.f32()?,
            tile_cells: input.u16()?,
            min_region_cells: input.u16()?,
            merge_region_cells: input.u16()?,
            max_edge_length: input.f32()?,
            max_simplification_error: input.f32()?,
            detail_sample_distance: input.f32()?,
            detail_max_error: input.f32()?,
            method: match input.u8()? {
                0 => Method::Recast,
                1 => Method::Own,
                _ => return Err(Error::Load("an unknown way of building")),
            },
            pool,
        };
        let mut mesh = NavMesh::new(shape, settings)?;
        let mut coords = BTreeSet::new();
        for _ in 0..input.count(28)? {
            let coord = (input.u32()? as i32, input.u32()? as i32);
            let hash = input.u64()?;
            let data = read_tile(&mut input)?;
            if !coords.insert(coord) {
                return Err(Error::Load("a tile is there twice"));
            }
            mesh.install(coord, hash, data);
        }
        mesh.reconnect(&coords);
        for _ in 0..input.count(43)? {
            let id = input.u64()?;
            let link = Link {
                start: input.point()?,
                end: input.point()?,
                snap_radius: input.f32()?,
                bidirectional: input.u8()? != 0,
                area: input.u8()?,
                extra_cost: input.f32()?,
            };
            let enabled = input.u8()? != 0;
            mesh.set_link(id, link)?;
            mesh.set_link_enabled(id, enabled);
        }
        if !input.0.is_empty() {
            return Err(Error::Load("there is more data than expected"));
        }
        Ok(mesh)
    }
}

pub(crate) fn write_tile(out: &mut Writer, data: &TileData) {
    out.u32(data.vertices.len() as u32);
    for &vertex in &data.vertices {
        out.point(vertex);
    }
    out.u32(data.polys.len() as u32);
    for (poly, detail) in data.polys.iter().zip(&data.details) {
        for value in poly.corners.iter().chain(&poly.neighbors) {
            out.u16(*value);
        }
        out.u8(poly.count);
        out.u8(poly.area);
        out.u32(detail.count);
    }
    out.u32(data.detail_triangles.len() as u32);
    for triangle in &data.detail_triangles {
        for &corner in triangle {
            out.u16(corner);
        }
    }
}

pub(crate) fn read_tile(input: &mut Reader<'_>) -> Result<TileData, Error> {
    let mut data = TileData::default();
    for _ in 0..input.count(12)? {
        data.vertices.push(input.point()?);
    }
    let polys = input.count(30)?;
    if polys >= usize::from(BORDER) {
        return Err(Error::Load("too many polygons in one tile"));
    }
    let mut triangles = 0u64;
    for _ in 0..polys {
        let mut poly = Poly {
            corners: [0; MAX_CORNERS],
            neighbors: [NO_NEIGHBOR; MAX_CORNERS],
            count: 0,
            area: 0,
        };
        for corner in &mut poly.corners {
            *corner = input.u16()?;
        }
        for neighbor in &mut poly.neighbors {
            *neighbor = input.u16()?;
        }
        poly.count = input.u8()?;
        poly.area = input.u8()?;
        let count = input.u32()?;
        let usable = (3..=MAX_CORNERS).contains(&poly.count())
            && poly.area < AREA_COUNT
            && poly.corners[..poly.count()]
                .iter()
                .all(|&corner| usize::from(corner) < data.vertices.len())
            && poly.neighbors[..poly.count()].iter().all(|&behind| {
                behind == NO_NEIGHBOR
                    || (behind & BORDER != 0 && behind & !BORDER < 4)
                    || usize::from(behind) < polys
            });
        if !usable {
            return Err(Error::Load("a polygon is not usable"));
        }
        data.details.push(Detail {
            first: u32::try_from(triangles).map_err(|_| Error::Load("too many triangles"))?,
            count,
        });
        triangles += u64::from(count);
        data.polys.push(poly);
    }
    if data.vertices.len() > usize::from(u16::MAX) {
        return Err(Error::Load("too many points in one tile"));
    }
    let stored = input.count(6)?;
    if stored as u64 != triangles {
        return Err(Error::Load("the triangles do not add up"));
    }
    for _ in 0..stored {
        let corners = [input.u16()?, input.u16()?, input.u16()?];
        if corners
            .iter()
            .any(|&at| usize::from(at) >= data.vertices.len())
        {
            return Err(Error::Load("a triangle is not usable"));
        }
        data.detail_triangles.push(corners);
    }
    Ok(data)
}
