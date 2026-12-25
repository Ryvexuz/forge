use foundation::path::Canonical as _;
use super::{
    CompositeProject,
    source::{Asset, directory, read, sibling},
};
use compositor::{ChromaKeyParams, ColorWheelsGrade, TrackBox};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

fn location(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let root = directory(absolute.parent().ok_or("missing project directory")?)?;
    let name = absolute
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid project name")?;
    let file = sibling(&root, name, "comp")?;
    Ok((root, file))
}

fn setting<const N: usize>(line: &str) -> Result<Option<[f32; N]>, String> {
    if line == "off" {
        return Ok(None);
    }
    let mut it = line.split_ascii_whitespace();
    let mut result = [0.; N];
    for x in &mut result {
        *x = it
            .next()
            .ok_or("incomplete value")?
            .parse()
            .map_err(|_| "invalid value")?;
    }
    if it.next().is_some() {
        return Err("extra value".into());
    }
    Ok(Some(result))
}

impl CompositeProject {
    /// Persist the editable graph and the SHA-256 identities of its sibling assets.
    /// Save to a .comp file in the same project folder. Outputs are recomputed on demand.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let (root, file) = location(path)?;
        if root.canonical().map_err(|e| e.to_string())?
            != self.root.canonical().map_err(|e| e.to_string())?
        {
            return Err("save beside the source assets".into());
        }
        let mut text = String::from("schema=tracked-composite-v1\n");
        for ((field, ext), asset) in [("movie", "mp4"), ("plate", "png"), ("mask", "png")]
            .into_iter()
            .zip(&self.assets)
        {
            asset.checked(&root, ext)?;
            text.push_str(&format!("{field}={} {}\n", asset.name, asset.hash));
        }
        let TrackBox {
            x0,
            y0,
            width,
            height,
        } = self.roi;
        let (dx, dy) = self.offset;
        let order = if self.grade_first {
            "grade-key"
        } else {
            "key-grade"
        };
        text.push_str(&format!(
            "track={x0} {y0} {width} {height} {}\noffset={dx} {dy}\norder={order}\n",
            self.radius
        ));
        if let Some(p) = self.key {
            let [r, g, b] = p.screen_rgb;
            text.push_str(&format!(
                "key={r} {g} {b} {} {} {}\n",
                p.tolerance_low, p.tolerance_high, p.spill_suppress
            ));
        } else {
            text.push_str("key=off\n");
        }
        if let Some(g) = self.grade {
            let [a, b, c] = g.lift;
            let [d, e, f] = g.gamma;
            let [x, y, z] = g.gain;
            text.push_str(&format!(
                "grade={a} {b} {c} {d} {e} {f} {x} {y} {z} {} {}\n",
                g.saturation, g.exposure_stops
            ));
        } else {
            text.push_str("grade=off\n");
        }
        let temp = file.with_extension("comp.partial");
        let mut out = fs::File::create_new(&temp).map_err(|e| e.to_string())?;
        let written = out.write_all(text.as_bytes()).and_then(|_| out.sync_all());
        drop(out);
        written.and_then(|_| fs::rename(&temp, file)).map_err(|e| {
            let _ = fs::remove_file(temp);
            e.to_string()
        })
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let (root, file) = location(path)?;
        let bytes = read(&file, 8192)?;
        let mut lines = std::str::from_utf8(&bytes)
            .map_err(|e| e.to_string())?
            .lines();
        let mut field = |name: &str| {
            lines
                .next()
                .and_then(|line| line.strip_prefix(name))
                .ok_or_else(|| format!("expected {name}"))
        };
        if field("schema=")? != "tracked-composite-v1" {
            return Err("unsupported project version".into());
        }
        let asset = |line: &str| -> Result<Asset, String> {
            let (name, hash) = line.split_once(' ').ok_or("missing source hash")?;
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid source hash".into());
            }
            Ok(Asset {
                name: name.into(),
                hash: hash.into(),
            })
        };
        let assets = [
            asset(field("movie=")?)?,
            asset(field("plate=")?)?,
            asset(field("mask=")?)?,
        ];
        let mut track = field("track=")?.split_ascii_whitespace();
        let mut next = || {
            track
                .next()
                .ok_or("missing tracker field")?
                .parse::<usize>()
                .map_err(|_| "bad tracker field")
        };
        let roi = TrackBox {
            x0: next()?,
            y0: next()?,
            width: next()?,
            height: next()?,
        };
        let radius = isize::try_from(next()?).map_err(|_| "invalid search radius")?;
        if track.next().is_some() {
            return Err("too many tracker fields".into());
        }
        let (dx, dy) = field("offset=")?.split_once(' ').ok_or("missing offset")?;
        let dx = dx.parse().map_err(|_| "invalid X offset")?;
        let dy = dy.parse().map_err(|_| "invalid Y offset")?;
        let grade_first = match field("order=")? {
            "key-grade" => false,
            "grade-key" => true,
            _ => return Err("unsupported graph order".into()),
        };
        let key = setting::<6>(field("key=")?)?.map(
            |[r, g, b, tolerance_low, tolerance_high, spill_suppress]| ChromaKeyParams {
                screen_rgb: [r, g, b],
                tolerance_low,
                tolerance_high,
                spill_suppress,
            },
        );
        let grade = setting::<11>(field("grade=")?)?.map(
            |[a, b, c, d, e, f, x, y, z, saturation, exposure_stops]| ColorWheelsGrade {
                lift: [a, b, c],
                gamma: [d, e, f],
                gain: [x, y, z],
                saturation,
                exposure_stops,
            },
        );
        if lines.next().is_some() {
            return Err("trailing project data".into());
        }
        let mut project = Self::from_assets(root, assets, roi, radius)?;
        project.set_key(key)?;
        project.set_grade(grade)?;
        project.set_grade_first(grade_first);
        project.set_offset(dx, dy)?;
        Ok(project)
    }
}
