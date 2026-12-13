//! Editable tracked overlays for short Studio reels. Uses the same limited-range
//! BT.709 matrix, BT.709 primaries and sRGB transfer as Studio's MP4 exporter.
//! Plate and mask are static straight RGBA8 PNGs at the video's resolution.
//! Plate colors are sRGB (untagged or sRGB). Other color profiles are rejected.
//! Mask alpha is coverage in the plate's coordinates. The selected key and
//! grade nodes process that plate before the translation and source-over.
//! Files are sibling assets, fingerprinted on import and checked on reopen.
//! Rendering reads a snapshot and never executes project-supplied commands.
mod format;
mod source;

use color::linear::linear_to_srgb_u8;
use compositor::{
    ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, ImageRgba, TrackBox, TrackMatch,
    track_patch_ncc,
};
use mediaio::video::VideoFrame;
use std::path::{Path, PathBuf};
use timeline::time::{Rate, Time};

/// Straight sRGB8 output and linear, screen-aligned foreground coverage.
#[derive(Debug, PartialEq)]
pub struct CompositeFrame {
    /// Measured translation before any manual offset.
    pub track: TrackMatch,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub matte: Vec<f32>,
}

#[derive(Debug)]
pub struct CompositeProject {
    root: PathBuf,
    assets: [source::Asset; 3],
    movie: Vec<VideoFrame>,
    rate: Rate,
    reference: ImageRgba,
    foreground: ImageRgba,
    roi: TrackBox,
    radius: isize,
    offset: (f64, f64),
    key: Option<ChromaKeyParams>,
    grade: Option<ColorWheelsGrade>,
    grade_first: bool,
}

impl CompositeProject {
    /// Import 2–32 constant-rate frames up to 1280 × 720, from one tagged H.264
    /// video track. Asset names are file names relative to the project directory.
    pub fn create(
        root: &Path,
        footage: &str,
        plate: &str,
        mask: &str,
        roi: TrackBox,
        radius: isize,
    ) -> Result<Self, String> {
        let root = source::directory(root)?;
        let assets = [
            source::Asset::open(&root, footage, "mp4")?,
            source::Asset::open(&root, plate, "png")?,
            source::Asset::open(&root, mask, "png")?,
        ];
        Self::from_assets(root, assets, roi, radius)
    }

    fn from_assets(
        root: PathBuf,
        assets: [source::Asset; 3],
        roi: TrackBox,
        radius: isize,
    ) -> Result<Self, String> {
        let (rate, movie) = source::movie(&root, &assets[0])?;
        let reference = source::linear_video(&movie[0])?;
        let foreground = source::masked_plate(
            &root,
            &assets[1],
            &assets[2],
            reference.width,
            reference.height,
        )?;
        let mut project = Self {
            root,
            assets,
            movie,
            rate,
            reference,
            foreground,
            roi,
            radius,
            offset: (0., 0.),
            key: Some(ChromaKeyParams::default()),
            grade: Some(ColorWheelsGrade::default()),
            grade_first: false,
        };
        project.set_tracker(roi, radius)?;
        Ok(project)
    }

    pub fn rate(&self) -> Rate {
        self.rate
    }
    pub fn frame_count(&self) -> usize {
        self.movie.len()
    }

    pub fn set_tracker(&mut self, roi: TrackBox, radius: isize) -> Result<(), String> {
        track_patch_ncc(&self.reference, &self.reference, roi, radius)
            .filter(|hit| hit.dx == 0.0 && hit.dy == 0.0)
            .ok_or(
                "invalid, ambiguous, or textureless tracking region, or search exceeds bounds",
            )?;
        self.roi = roi;
        self.radius = radius;
        Ok(())
    }

    pub fn set_offset(&mut self, dx: f64, dy: f64) -> Result<(), String> {
        if !(dx.abs() <= self.reference.width as f64 && dy.abs() <= self.reference.height as f64) {
            return Err("offset must be finite and within one frame".into());
        }
        self.offset = (dx, dy);
        Ok(())
    }

    /// None disconnects the keyer. Revalidate before replacing the prior operation.
    pub fn set_key(&mut self, key: Option<ChromaKeyParams>) -> Result<(), String> {
        if let Some(params) = key {
            CompOp::ChromaKey { input: 1, params }
                .validate()
                .map_err(|e| e.to_string())?;
        }
        self.key = key;
        Ok(())
    }
    /// None disconnects grading.
    pub fn set_grade(&mut self, grade: Option<ColorWheelsGrade>) -> Result<(), String> {
        if let Some(grade) = grade {
            CompOp::ColorGrade { input: 1, grade }
                .validate()
                .map_err(|e| e.to_string())?;
        }
        self.grade = grade;
        Ok(())
    }
    pub fn set_grade_first(&mut self, enabled: bool) {
        self.grade_first = enabled;
    }

    /// Sample the frame containing this tick, independently of prior renders.
    pub fn render(&self, at: Time) -> Result<CompositeFrame, String> {
        if at.0 < 0 {
            return Err("negative composite time".into());
        }
        let index = at
            .to_frames(self.rate)
            .map_err(|e| format!("timeline: {e:?}"))? as usize;
        let frame = self
            .movie
            .get(index)
            .ok_or("composite time beyond footage")?;
        let bg = source::linear_video(frame)?;
        let track = track_patch_ncc(&self.reference, &bg, self.roi, self.radius)
            .filter(|v| v.score >= 0.90)
            .ok_or("tracking failed or correlation below 0.90")?;
        let (dx, dy) = (track.dx + self.offset.0, track.dy + self.offset.1);
        let mut graph = CompGraph::new(5);
        let mut add = |op| graph.add_node(op).map_err(|e| e.to_string());
        let background = add(CompOp::Source(bg))?;
        let mut plate = add(CompOp::Source(self.foreground.clone()))?;
        for grading in [self.grade_first, !self.grade_first] {
            if grading {
                if let Some(grade) = self.grade {
                    plate = add(CompOp::ColorGrade {
                        input: plate,
                        grade,
                    })?;
                }
            } else if let Some(params) = self.key {
                plate = add(CompOp::ChromaKey {
                    input: plate,
                    params,
                })?;
            }
        }
        let root = add(CompOp::TransformOver {
            fg: plate,
            bg: background,
            dx,
            dy,
        })?;
        let keyed = graph.eval(plate).map_err(|e| e.to_string())?;
        let output = graph.eval(root).map_err(|e| e.to_string())?;
        let mut rgba = Vec::with_capacity(output.pixels.len() * 4);
        let mut matte = Vec::with_capacity(output.pixels.len());
        for (i, p) in output.pixels.iter().enumerate() {
            let x = (i % output.width) as f64 - dx;
            let y = (i / output.width) as f64 - dy;
            matte.push(keyed.sample_bilinear(x, y)[3]);
            rgba.extend_from_slice(&[
                linear_to_srgb_u8(p[0]),
                linear_to_srgb_u8(p[1]),
                linear_to_srgb_u8(p[2]),
                (255. * p[3]).round() as u8,
            ]);
        }
        Ok(CompositeFrame {
            track,
            width: frame.width,
            height: frame.height,
            rgba,
            matte,
        })
    }
}
