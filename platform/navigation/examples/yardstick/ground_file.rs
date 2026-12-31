//! What a surface is made from, as a file, so that real levels can be judged without the game that
//! they belong to. Written by `game-runtime`'s example `walk_ground`, read by the yardstick.

#![allow(dead_code, reason = "the game writes and the yardstick reads")]

use std::io::{Error, ErrorKind, Result};

use foundation::vec::Vec3;
use navigation::{AgentShape, Geometry, NavMesh, Volume};

const MAGIC: &[u8; 8] = b"WALKIN01";

/// All that one surface of a level is made from.
pub struct Ground {
    pub shape: AgentShape,
    pub cell_size: f32,
    pub sources: Vec<(u64, Geometry)>,
    pub volumes: Vec<(u64, Volume)>,
}

pub fn write(mesh: &NavMesh) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let mut word = |value: u32| out.extend_from_slice(&value.to_le_bytes());
    let shape = mesh.shape();
    for value in [
        shape.radius,
        shape.height,
        shape.max_climb,
        shape.max_slope,
        mesh.settings().cell_size,
    ] {
        word(value.to_bits());
    }
    word(mesh.sources().count() as u32);
    for (id, geometry) in mesh.sources() {
        word(id as u32);
        word((id >> 32) as u32);
        word(u32::from(geometry.solid));
        word(geometry.vertices.len() as u32);
        for at in &geometry.vertices {
            at.to_array().iter().for_each(|v| word(v.to_bits()));
        }
        word(geometry.triangles.len() as u32);
        geometry.triangles.iter().flatten().for_each(|&i| word(i));
        word(geometry.areas.len() as u32);
        geometry.areas.iter().for_each(|&a| word(u32::from(a)));
        word(geometry.bodies.len() as u32);
        geometry.bodies.iter().for_each(|&b| word(b));
    }
    word(mesh.volumes().count() as u32);
    for (id, volume) in mesh.volumes() {
        word(id as u32);
        word((id >> 32) as u32);
        word(volume.outline.len() as u32);
        volume
            .outline
            .iter()
            .flatten()
            .for_each(|v| word(v.to_bits()));
        word(volume.min_y.to_bits());
        word(volume.max_y.to_bits());
        word(volume.area.map_or(u32::MAX, u32::from));
    }
    out
}

struct Words<'a>(&'a [u8]);

impl Words<'_> {
    fn word(&mut self) -> Result<u32> {
        let (word, rest) = self
            .0
            .split_first_chunk::<4>()
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedEof, "the file ends too early"))?;
        self.0 = rest;
        Ok(u32::from_le_bytes(*word))
    }
    fn float(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.word()?))
    }
    fn long(&mut self) -> Result<u64> {
        Ok(u64::from(self.word()?) | u64::from(self.word()?) << 32)
    }
    fn list<T>(&mut self, mut read: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let count = self.word()?;
        (0..count).map(|_| read(self)).collect()
    }
}

pub fn read(file: &[u8]) -> Result<Ground> {
    let body = file
        .strip_prefix(MAGIC)
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "no walkable input"))?;
    let mut all = Words(body);
    let shape = AgentShape {
        radius: all.float()?,
        height: all.float()?,
        max_climb: all.float()?,
        max_slope: all.float()?,
    };
    let cell_size = all.float()?;
    let sources = all.list(|all| {
        let id = all.long()?;
        let solid = all.word()? != 0;
        let vertices = all.list(|a| Ok(Vec3::new(a.float()?, a.float()?, a.float()?)))?;
        let triangles = all.list(|a| Ok([a.word()?, a.word()?, a.word()?]))?;
        let areas = all.list(|a| Ok(a.word()? as u8))?;
        let bodies = all.list(Words::word)?;
        let geometry = Geometry {
            vertices,
            triangles,
            areas,
            solid,
            bodies,
        };
        Ok((id, geometry))
    })?;
    let volumes = all.list(|all| {
        let id = all.long()?;
        let volume = Volume {
            outline: all.list(|a| Ok([a.float()?, a.float()?]))?,
            min_y: all.float()?,
            max_y: all.float()?,
            area: u8::try_from(all.word()?).ok(),
        };
        Ok((id, volume))
    })?;
    Ok(Ground {
        shape,
        cell_size,
        sources,
        volumes,
    })
}
