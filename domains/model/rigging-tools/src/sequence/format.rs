//! Persist authored bind data and controls, never previously evaluated poses.
use super::RigSequence;
use crate::{
    RigProject, Vec3,
    project::{read_clip, write_clip},
};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

const MAX_BYTES: usize = 32 * 1024 * 1024;

impl RigSequence {
    pub fn write(&self) -> Result<String, String> {
        self.driver()?;
        let mut out = format!(
            "RIG_SEQUENCE_V1\nSURFACE {} {}\n",
            self.grade,
            self.vertices.len()
        );
        for v in &self.vertices {
            writeln!(out, "{} {} {}", v.x, v.y, v.z).expect("string");
        }
        out.push_str(&self.rig.to_canonical_string());
        out.push_str("RUN\n");
        write_clip(&mut out, &self.run);
        out.push_str("CONTROLS\n");
        out.push_str(&timeline::format::write(&self.timeline));
        if out.len() > MAX_BYTES {
            return Err("rig sequence too large".into());
        }
        Ok(out)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES
            || text.contains(['\0', '\r'])
            || text.lines().any(|s| s.len() > 8192)
        {
            return Err("invalid rig sequence size or encoding".into());
        }
        let (body, controls) = text.split_once("\nCONTROLS\n").ok_or("missing timeline")?;
        let (body, run) = body.split_once("\nRUN\n").ok_or("missing run clip")?;
        let (surface, rig) = body
            .split_once("\nRIGPROJ_V1\n")
            .ok_or("missing walk rig")?;
        let mut rows = surface.lines();
        if rows.next() != Some("RIG_SEQUENCE_V1") {
            return Err("unknown rig version".into());
        }
        let header: Vec<_> = rows
            .next()
            .ok_or("missing surface")?
            .split_whitespace()
            .collect();
        let ["SURFACE", grade, count] = header.as_slice() else {
            return Err("invalid surface".into());
        };
        let grade = grade.parse().map_err(|_| "invalid grade")?;
        let count: usize = count.parse().map_err(|_| "invalid vertex count")?;
        if !(1..=100_000).contains(&count) {
            return Err("vertex count out of range".into());
        }
        let mut vertices = Vec::new();
        for row in rows {
            let mut coords = row.split_whitespace();
            let mut take = || {
                coords
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("invalid bind vertex")
            };
            vertices.push(Vec3::new(take()?, take()?, take()?));
            if coords.next().is_some() || vertices.len() > count {
                return Err("extra vertex data".into());
            }
        }
        if vertices.len() != count {
            return Err("missing vertices".into());
        }
        let rig = RigProject::from_canonical_string(&format!("RIGPROJ_V1\n{rig}"))
            .map_err(|e| e.to_string())?;
        let run = read_clip(run.lines()).map_err(|e| e.to_string())?;
        if controls
            .lines()
            .filter(|line| line.starts_with("track\t"))
            .count()
            != 1
            || controls.lines().count() > 16400
        {
            return Err("excess timeline data".into());
        }
        let timeline =
            timeline::format::parse(controls).map_err(|e| format!("invalid timeline: {e:?}"))?;
        let seq = Self {
            rig,
            run,
            vertices,
            grade,
            timeline,
        };
        seq.driver()?;
        Ok(seq)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        File::open(path)
            .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = self.write()?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".partial");
        let mut file = File::create_new(&tmp).map_err(|e| e.to_string())?;
        let result = file
            .write_all(bytes.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        result.and_then(|()| fs::rename(&tmp, path)).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            e.to_string()
        })
    }
}
