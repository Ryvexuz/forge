//! CPU 4-view preview: a pure software rasterizer (no GPU, no window) that draws `front`, `top`,
//! `right` and `iso` orthographic views of the session's parts into one PNG sheet.
//!
//! Each view gets one cell of a grid (2x2 for three or four views). Triangles are flat shaded with
//! a headlight plus an ambient term and depth tested per pixel; silhouette and crease lines come
//! from depth, normal and coverage discontinuities between neighbouring pixels. All views share one
//! scale derived from the scene bounding box, and every step is sequential `f64` arithmetic over
//! triangles in kernel order, so the same scene always encodes to the same PNG bytes.

use mesh_kernel::halfedge::Mesh;

use crate::error::{ErrorCode, ModelError};
use crate::kernel::{Body, mesh_triangles};
use crate::prov::{V3, cross, dot, sub};

/// Default sheet edge (px).
pub const DEFAULT_SIZE: u32 = 512;
/// Smallest accepted sheet edge (px).
pub const MIN_SIZE: u32 = 64;
/// Largest accepted sheet edge (px); bounds the buffers to ~64 MiB.
pub const MAX_SIZE: u32 = 2048;
/// Most triangles one preview may rasterize.
pub const MAX_TRIANGLES: usize = 4_000_000;

const BACKGROUND: [u8; 3] = [246, 246, 244];
const BORDER: [u8; 3] = [196, 198, 204];
const LABEL: [u8; 3] = [96, 100, 110];
const EDGE: [u8; 3] = [32, 34, 42];
const AMBIENT: f64 = 0.28;
/// Per-part base colors (cycled by part index).
const PALETTE: [[f64; 3]; 6] = [
    [0.55, 0.66, 0.80],
    [0.80, 0.62, 0.45],
    [0.56, 0.76, 0.56],
    [0.78, 0.56, 0.70],
    [0.82, 0.78, 0.50],
    [0.52, 0.74, 0.76],
];
/// Neighbouring pixels whose normals differ by more than this angle draw a crease line.
const CREASE_COS: f64 = 0.819_152; // cos 35 deg

/// One orthographic view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    Front,
    Top,
    Right,
    Iso,
}

impl View {
    /// All views in sheet order.
    pub const ALL: [View; 4] = [View::Front, View::Top, View::Right, View::Iso];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "front" => Some(Self::Front),
            "top" => Some(Self::Top),
            "right" => Some(Self::Right),
            "iso" => Some(Self::Iso),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Front => "front",
            Self::Top => "top",
            Self::Right => "right",
            Self::Iso => "iso",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Front => "FRONT",
            Self::Top => "TOP",
            Self::Right => "RIGHT",
            Self::Iso => "ISO",
        }
    }

    /// `(screen right, screen up, toward the viewer)`, an orthonormal right-handed frame.
    /// Front looks along +Y (XZ plane), top along -Z (XY plane), right along -X (YZ plane), iso
    /// from the front-right-top octant.
    fn basis(self) -> (V3, V3, V3) {
        match self {
            Self::Front => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]),
            Self::Top => ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
            Self::Right => ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
            Self::Iso => {
                let r = std::f64::consts::FRAC_1_SQRT_2;
                let u = 1.0 / 6f64.sqrt();
                let v = 1.0 / 3f64.sqrt();
                ([r, r, 0.0], [-u, u, 2.0 * u], [v, -v, v])
            }
        }
    }
}

/// Parses a `views` list: known names, no duplicates, 1-4 entries. `None` means all four.
pub fn parse_views(names: Option<&[String]>) -> Result<Vec<View>, ModelError> {
    let Some(names) = names else {
        return Ok(View::ALL.to_vec());
    };
    let bad = |msg: String| {
        ModelError::new(ErrorCode::BadArgument, msg)
            .with_hint("views is a list drawn from front, top, right, iso")
    };
    if names.is_empty() || names.len() > View::ALL.len() {
        return Err(bad(format!("views needs 1-4 entries, got {}", names.len())));
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        let v = View::parse(n).ok_or_else(|| bad(format!("unknown view `{n}`")))?;
        if out.contains(&v) {
            return Err(bad(format!("view `{n}` is listed twice")));
        }
        out.push(v);
    }
    Ok(out)
}

/// Sheet size and views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewOptions {
    pub width: u32,
    pub height: u32,
    pub views: Vec<View>,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            width: DEFAULT_SIZE,
            height: DEFAULT_SIZE,
            views: View::ALL.to_vec(),
        }
    }
}

impl PreviewOptions {
    /// Rejects sizes outside [`MIN_SIZE`]..=[`MAX_SIZE`] and empty or duplicate view lists.
    pub fn validate(&self) -> Result<(), ModelError> {
        for (name, v) in [("width", self.width), ("height", self.height)] {
            if !(MIN_SIZE..=MAX_SIZE).contains(&v) {
                return Err(ModelError::new(
                    ErrorCode::BadArgument,
                    format!("preview {name} {v} px is outside [{MIN_SIZE}, {MAX_SIZE}]"),
                )
                .with_hint("use the default 512 or a size within the bounds"));
            }
        }
        let names: Vec<String> = self.views.iter().map(|v| v.as_str().to_string()).collect();
        parse_views(Some(&names)).map(|_| ())
    }
}

/// Triangles to draw, tagged with a part index (selects the color).
#[derive(Debug, Clone, Default)]
pub struct Scene {
    tris: Vec<[V3; 3]>,
    part: Vec<usize>,
    parts: usize,
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn triangle_count(&self) -> usize {
        self.tris.len()
    }

    /// Adds one part's world-space triangles (non-finite triangles are skipped).
    pub fn add_triangles(&mut self, tris: &[[V3; 3]]) -> Result<(), ModelError> {
        if self.tris.len().saturating_add(tris.len()) > MAX_TRIANGLES {
            return Err(ModelError::new(
                ErrorCode::BadArgument,
                format!("preview needs more than {MAX_TRIANGLES} triangles"),
            )
            .with_hint("preview fewer parts or coarsen mesh parts"));
        }
        let id = self.parts;
        self.parts += 1;
        for t in tris {
            if t.iter().flatten().all(|c| c.is_finite()) {
                self.tris.push(*t);
                self.part.push(id);
            }
        }
        Ok(())
    }

    /// Adds a `mesh_kernel` half-edge mesh as one part.
    pub fn add_mesh(&mut self, m: &Mesh) -> Result<(), ModelError> {
        self.add_triangles(&mesh_triangles(m))
    }

    /// Adds an OCCT tessellation as one part.
    pub fn add_tessellation(
        &mut self,
        t: &brep_kernel::occt_native::OcctTessellation,
    ) -> Result<(), ModelError> {
        let p = |i: usize| t.vertices.get(i).map(|v| [v.x, v.y, v.z]);
        let tris: Vec<[V3; 3]> = t
            .triangles
            .iter()
            .filter_map(|tri| Some([p(tri[0])?, p(tri[1])?, p(tri[2])?]))
            .collect();
        self.add_triangles(&tris)
    }

    /// Adds a body as one part, tessellating OCCT bodies at a deflection scaled to its size.
    pub fn add_body(&mut self, body: &Body, bbox_diag_mm: f64) -> Result<(), ModelError> {
        let defl = (bbox_diag_mm * 1e-3).clamp(0.01, 1.0);
        self.add_triangles(&body.triangle_soup(defl)?)
    }

    fn bounds(&self) -> Option<(V3, V3)> {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in self.tris.iter().flatten() {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        (lo[0] <= hi[0]).then_some((lo, hi))
    }
}

/// A rendered sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    /// PNG bytes (`mediaio` encoder, 8-bit RGBA).
    pub fn to_png(&self) -> Result<Vec<u8>, ModelError> {
        mediaio::png::export_rgba_png_bytes(self.width, self.height, &self.rgba)
            .map_err(|e| ModelError::new(ErrorCode::ExportError, format!("PNG encode: {e}")))
    }
}

struct Cell {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
}

/// 5x7 glyphs for the view labels (rows top to bottom, bit 4 = leftmost column).
fn glyph(c: char) -> [u8; 7] {
    match c {
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        _ => [0; 7],
    }
}

struct Canvas {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    fn set(&mut self, x: usize, y: usize, c: [u8; 3]) {
        if x < self.w && y < self.h {
            let i = 4 * (y * self.w + x);
            self.rgba[i..i + 3].copy_from_slice(&c);
            self.rgba[i + 3] = 255;
        }
    }

    fn text(&mut self, x: usize, y: usize, s: &str, c: [u8; 3]) {
        for (k, ch) in s.chars().enumerate() {
            for (row, bits) in glyph(ch).iter().enumerate() {
                for col in 0..5 {
                    if bits & (16 >> col) != 0 {
                        self.set(x + 6 * k + col, y + row, c);
                    }
                }
            }
        }
    }
}

/// Renders `scene` into an RGBA sheet.
pub fn render(scene: &Scene, opts: &PreviewOptions) -> Result<Image, ModelError> {
    opts.validate()?;
    let (lo, hi) = scene.bounds().ok_or_else(|| {
        ModelError::new(ErrorCode::BadArgument, "nothing to preview: no triangles")
            .with_hint("create a part with eval first")
    })?;
    let (w, h) = (opts.width as usize, opts.height as usize);
    let n = opts.views.len();
    let cols = if n == 1 { 1 } else { 2 };
    let rows = n.div_ceil(cols);
    let (cw, ch) = (w / cols, h / rows);
    let label_h = if ch >= 96 { 12 } else { 0 };
    let margin = (cw.min(ch) / 16).max(4) as f64;
    let corners: Vec<V3> = (0..8)
        .map(|i| {
            [
                if i & 1 == 0 { lo[0] } else { hi[0] },
                if i & 2 == 0 { lo[1] } else { hi[1] },
                if i & 4 == 0 { lo[2] } else { hi[2] },
            ]
        })
        .collect();
    // One scale for every view, so sizes compare across the sheet.
    let mut scale = f64::INFINITY;
    let mut centers = Vec::with_capacity(n);
    for v in &opts.views {
        let (r, u, _) = v.basis();
        let (mut r0, mut r1, mut u0, mut u1) = (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        );
        for c in &corners {
            r0 = r0.min(dot(*c, r));
            r1 = r1.max(dot(*c, r));
            u0 = u0.min(dot(*c, u));
            u1 = u1.max(dot(*c, u));
        }
        let aw = (cw as f64 - 2.0 * margin).max(1.0);
        let ah = (ch as f64 - 2.0 * margin - label_h as f64).max(1.0);
        scale = scale
            .min(aw / (r1 - r0).max(1e-12))
            .min(ah / (u1 - u0).max(1e-12));
        centers.push((0.5 * (r0 + r1), 0.5 * (u0 + u1)));
    }
    if !scale.is_finite() || scale <= 0.0 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "nothing to preview: degenerate bounds",
        ));
    }
    let normals: Vec<V3> = scene
        .tris
        .iter()
        .map(|t| {
            let c = cross(sub(t[1], t[0]), sub(t[2], t[0]));
            let l = dot(c, c).sqrt();
            if l > 0.0 {
                [c[0] / l, c[1] / l, c[2] / l]
            } else {
                [0.0; 3]
            }
        })
        .collect();
    let mut canvas = Canvas {
        w,
        h,
        rgba: [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255].repeat(w * h),
    };
    let mut depth = vec![f64::NEG_INFINITY; w * h];
    let mut hit = vec![u32::MAX; w * h];
    for (vi, view) in opts.views.iter().enumerate() {
        let cell = Cell {
            x0: (vi % cols) * cw,
            y0: (vi / cols) * ch,
            w: cw,
            h: ch,
        };
        let (r, u, toward) = view.basis();
        let (mr, mu) = centers[vi];
        let cx = cell.x0 as f64 + 0.5 * cell.w as f64;
        let cy = cell.y0 as f64 + label_h as f64 + 0.5 * (cell.h - label_h) as f64;
        let project = |p: V3| {
            (
                cx + scale * (dot(p, r) - mr),
                cy - scale * (dot(p, u) - mu),
                dot(p, toward),
            )
        };
        let (xmin, xmax) = (cell.x0 + 1, cell.x0 + cell.w - 1);
        let (ymin, ymax) = (cell.y0 + 1 + label_h, cell.y0 + cell.h - 1);
        for (ti, t) in scene.tris.iter().enumerate() {
            let [a, b, c] = [project(t[0]), project(t[1]), project(t[2])];
            let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
            if area.abs() < 1e-12 {
                continue;
            }
            let fx0 = a.0.min(b.0).min(c.0).floor().max(xmin as f64);
            let fx1 = a.0.max(b.0).max(c.0).ceil().min(xmax as f64);
            let fy0 = a.1.min(b.1).min(c.1).floor().max(ymin as f64);
            let fy1 = a.1.max(b.1).max(c.1).ceil().min(ymax as f64);
            if fx0 >= fx1 || fy0 >= fy1 {
                continue;
            }
            for py in fy0 as usize..fy1 as usize {
                let y = py as f64 + 0.5;
                for px in fx0 as usize..fx1 as usize {
                    let x = px as f64 + 0.5;
                    let w0 = ((b.0 - x) * (c.1 - y) - (b.1 - y) * (c.0 - x)) / area;
                    let w1 = ((c.0 - x) * (a.1 - y) - (c.1 - y) * (a.0 - x)) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let z = w0 * a.2 + w1 * b.2 + w2 * c.2;
                    let i = py * w + px;
                    if z > depth[i] {
                        depth[i] = z;
                        hit[i] = ti as u32;
                    }
                }
            }
        }
        // Shade.
        for py in ymin..ymax {
            for px in xmin..xmax {
                let i = py * w + px;
                let Some(ti) = tri_at(&hit, i) else { continue };
                let lambert = dot(normals[ti], toward).abs();
                let k = AMBIENT + (1.0 - AMBIENT) * lambert;
                let base = PALETTE[scene.part[ti] % PALETTE.len()];
                let c = base.map(|b| (255.0 * (b * k).clamp(0.0, 1.0)).round() as u8);
                canvas.set(px, py, c);
            }
        }
        // Silhouette and crease lines from coverage, part, normal and depth discontinuities.
        let slope = |ti: usize| {
            let l = dot(normals[ti], toward).abs();
            (1.0 - l * l).max(0.0).sqrt() / l.max(0.05)
        };
        let mut lines = Vec::new();
        for py in ymin..ymax {
            for px in xmin..xmax {
                let i = py * w + px;
                for j in [i + 1, i + w] {
                    if (j == i + 1 && px + 1 >= xmax) || (j == i + w && py + 1 >= ymax) {
                        continue;
                    }
                    match (tri_at(&hit, i), tri_at(&hit, j)) {
                        (Some(_), None) => lines.push(i),
                        (None, Some(_)) => lines.push(j),
                        (Some(a), Some(b)) if a != b => {
                            let dz = depth[i] - depth[j];
                            let limit = (2.0 + 2.0 * (slope(a) + slope(b))) / scale;
                            if scene.part[a] != scene.part[b]
                                || dot(normals[a], normals[b]) < CREASE_COS
                                || dz.abs() > limit
                            {
                                lines.push(if dz >= 0.0 { i } else { j });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for i in lines {
            canvas.set(i % w, i / w, EDGE);
        }
        // Border and label.
        for x in cell.x0..cell.x0 + cell.w {
            canvas.set(x, cell.y0, BORDER);
            canvas.set(x, cell.y0 + cell.h - 1, BORDER);
        }
        for y in cell.y0..cell.y0 + cell.h {
            canvas.set(cell.x0, y, BORDER);
            canvas.set(cell.x0 + cell.w - 1, y, BORDER);
        }
        if label_h > 0 {
            canvas.text(cell.x0 + 4, cell.y0 + 3, view.label(), LABEL);
        }
    }
    Ok(Image {
        width: opts.width,
        height: opts.height,
        rgba: canvas.rgba,
    })
}

fn tri_at(hit: &[u32], i: usize) -> Option<usize> {
    match hit[i] {
        u32::MAX => None,
        t => Some(t as usize),
    }
}

/// Renders `scene` and encodes it as PNG.
pub fn render_png(scene: &Scene, opts: &PreviewOptions) -> Result<Vec<u8>, ModelError> {
    render(scene, opts)?.to_png()
}

/// Renders the named parts of a session (all parts when `names` is empty) as PNG bytes.
pub fn session_png(
    session: &crate::session::ModelSession,
    names: &[String],
    opts: &PreviewOptions,
) -> Result<Vec<u8>, ModelError> {
    opts.validate()?;
    let all = session.part_names();
    let names = if names.is_empty() { &all } else { names };
    let mut scene = Scene::new();
    for name in names {
        let p = session.part(name).ok_or_else(|| {
            ModelError::new(ErrorCode::UnknownName, format!("unknown part `{name}`"))
                .with_hint(format!("parts: {}", all.join(", ")))
        })?;
        let s = &p.summary;
        let diag = crate::prov::dist(s.bbox_min, s.bbox_max);
        scene.add_body(&p.body, diag)?;
    }
    render_png(&scene, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube() -> Scene {
        let m = crate::kernel::mesh::box_mesh([0.0; 3], [10.0, 20.0, 5.0]).unwrap();
        let mut s = Scene::new();
        s.add_mesh(&m).unwrap();
        s
    }

    #[test]
    fn bases_are_orthonormal_and_right_handed() {
        for v in View::ALL {
            let (r, u, t) = v.basis();
            for (a, b) in [(r, u), (u, t), (r, t)] {
                assert!(dot(a, b).abs() < 1e-12, "{v:?}");
            }
            let c = cross(r, u);
            for k in 0..3 {
                assert!((c[k] - t[k]).abs() < 1e-12, "{v:?}");
            }
        }
    }

    #[test]
    fn renders_shaded_pixels_edges_and_is_deterministic() {
        let s = cube();
        let a = render(&s, &PreviewOptions::default()).unwrap();
        let b = render(&s, &PreviewOptions::default()).unwrap();
        assert_eq!(a, b);
        let px = |x: usize, y: usize| {
            let i = 4 * (y * 512 + x);
            [a.rgba[i], a.rgba[i + 1], a.rgba[i + 2]]
        };
        // Center of each cell is covered by the part, a corner pixel is background.
        for (cx, cy) in [(128, 134), (384, 134), (128, 390), (384, 390)] {
            assert_ne!(px(cx, cy), BACKGROUND, "({cx},{cy})");
        }
        assert_eq!(px(10, 200), BACKGROUND);
        assert!(a.rgba.chunks(4).any(|c| c[..3] == EDGE));
    }

    #[test]
    fn sizes_and_views_are_bounded() {
        let s = cube();
        for (w, h) in [(0, 512), (63, 512), (512, 4096), (MAX_SIZE + 1, 64)] {
            let o = PreviewOptions {
                width: w,
                height: h,
                ..PreviewOptions::default()
            };
            assert_eq!(render(&s, &o).unwrap_err().code, ErrorCode::BadArgument);
        }
        let one = PreviewOptions {
            width: 64,
            height: 64,
            views: vec![View::Iso],
        };
        assert_eq!(render(&s, &one).unwrap().rgba.len(), 64 * 64 * 4);
        assert!(parse_views(Some(&["top".into(), "top".into()])).is_err());
        assert!(parse_views(Some(&["side".into()])).is_err());
        assert!(parse_views(Some(&[])).is_err());
        assert_eq!(parse_views(None).unwrap(), View::ALL.to_vec());
        assert!(render(&Scene::new(), &PreviewOptions::default()).is_err());
    }
}
