use foundation::path::Canonical as _;
use color::linear::srgb_to_linear_f32;
use compositor::ImageRgba;
use foundation::{
    json::{JsonValue, parse_json},
    sha256::sha256_hex,
};
use mediaio::{
    ffmpeg_native,
    limits::DecodeLimits,
    png::{PngColorType, decode_png_raw},
    video::VideoFrame,
    yuv::{YuvSpec, yuv420_to_rgba8},
};
use raster::{
    mask::{Mask, compose_alpha},
    tile::{TILE_PIXEL_COUNT, TILE_SIZE},
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};
use timeline::time::Rate;

const LIMITS: DecodeLimits = DecodeLimits {
    max_bytes: 32 * 1024 * 1024,
    max_frames: 32,
    max_width: 1280,
    max_height: 720,
    max_pixels: 1280 * 720,
    ..DecodeLimits::standard_4k()
};

pub(super) fn directory(root: &Path) -> Result<PathBuf, String> {
    let root = std::path::absolute(root).map_err(|e| e.to_string())?;
    if !root.is_dir() {
        return Err("missing project folder".into());
    }
    Ok(root)
}

pub(super) fn sibling(root: &Path, name: &str, extension: &str) -> Result<PathBuf, String> {
    if name.len() > 150
        || name.starts_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || !Path::new(name)
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.eq_ignore_ascii_case(extension))
    {
        return Err(format!("expected a sibling .{extension} file"));
    }
    // DOS device aliases can also have extensions and do not name regular files.
    let stem = name.split('.').next().unwrap().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            stem.as_bytes(),
            [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
        )
    {
        return Err("expected a regular file name".into());
    }
    let path = root.join(name);
    if path.try_exists().map_err(|e| e.to_string())? {
        let resolved = path.canonical().map_err(|e| e.to_string())?;
        if resolved.parent() != Some(root.canonical().map_err(|e| e.to_string())?.as_path())
            || !path
                .symlink_metadata()
                .map_err(|e| e.to_string())?
                .is_file()
        {
            return Err("expected a regular file in the project directory".into());
        }
    }
    Ok(path)
}

pub(super) fn read(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(max as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > max {
        return Err(format!("{} exceeds size limit", path.display()));
    }
    Ok(bytes)
}

#[derive(Debug)]
pub(super) struct Asset {
    pub name: String,
    pub hash: String,
}

impl Asset {
    pub fn open(root: &Path, name: &str, ext: &str) -> Result<Self, String> {
        let bytes = read(&sibling(root, name, ext)?, LIMITS.max_bytes)?;
        Ok(Self {
            name: name.into(),
            hash: sha256_hex(&bytes),
        })
    }
    pub fn checked(&self, root: &Path, ext: &str) -> Result<Vec<u8>, String> {
        let bytes = read(&sibling(root, &self.name, ext)?, LIMITS.max_bytes)?;
        if sha256_hex(&bytes) != self.hash {
            return Err(format!("media changed: {}", self.name));
        }
        Ok(bytes)
    }
}

fn ratio(stream: &JsonValue, key: &str) -> Result<(i64, i64), String> {
    let (a, b) = stream
        .get(key)
        .and_then(JsonValue::as_str)
        .and_then(|s| s.split_once('/'))
        .ok_or("missing stream ratio")?;
    let positive = |s: &str| {
        s.parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .map(i64::from)
            .ok_or("invalid stream ratio")
    };
    Ok((positive(a)?, positive(b)?))
}

pub(super) fn movie(root: &Path, source: &Asset) -> Result<(Rate, Vec<VideoFrame>), String> {
    let path = sibling(root, &source.name, "mp4")?;
    if source.checked(root, "mp4")?.get(4..8) != Some(b"ftyp") {
        return Err("expected MP4 file".into());
    }
    let tool = crate::resolve_studio_ffmpeg()?.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let fields = "stream=codec_name,pix_fmt,width,height,avg_frame_rate,time_base,start_pts,nb_frames,duration_ts,color_range,color_primaries,color_transfer,color_space";
    let out = Command::new(tool)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-select_streams",
            "v",
            "-show_entries",
            fields,
            "-of",
            "json",
            "-i",
        ])
        .arg(&path)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() || out.stdout.len() > 65536 {
        return Err("invalid MP4 metadata".into());
    }
    let meta = parse_json(std::str::from_utf8(&out.stdout).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let [stream] = meta
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("missing video stream")?
    else {
        return Err("expected a single video stream".into());
    };
    for (name, value) in [
        ("codec_name", "h264"),
        ("pix_fmt", "yuv420p"),
        ("color_range", "tv"),
        ("color_primaries", "bt709"),
        ("color_transfer", "iec61966-2-1"),
        ("color_space", "bt709"),
    ] {
        if stream.get(name).and_then(JsonValue::as_str) != Some(value) {
            return Err(format!("expected {name}={value}"));
        }
    }
    let field = |k: &str| {
        stream
            .get(k)
            .and_then(JsonValue::as_u32)
            .ok_or_else(|| format!("missing video field {k}"))
    };
    let (w, h) = (field("width")?, field("height")?);
    LIMITS.check_dimensions(w, h, 4)?;
    let count = stream
        .get("nb_frames")
        .and_then(JsonValue::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| (2..=LIMITS.max_frames).contains(n))
        .ok_or("expected 2 to 32 frames")?;
    let (n, d) = ratio(stream, "avg_frame_rate")?;
    let rate = Rate::new(n, d).map_err(|e| format!("unsupported rate: {e:?}"))?;
    if n < d || n > 240 * d {
        return Err("expected 1 to 240 fps".into());
    }
    let (tb_n, tb_d) = ratio(stream, "time_base")?;
    let steps = u128::from(d as u32) * u128::from(tb_d as u32);
    let divisor = u128::from(n as u32) * u128::from(tb_n as u32);
    let step = i64::try_from(steps / divisor).map_err(|_| "bad video time base")?;
    let duration = step
        .checked_mul(count as i64)
        .ok_or("video duration overflow")?;
    if field("start_pts")? != 0
        || step <= 0
        || steps % divisor != 0
        || Some(duration) != stream.get("duration_ts").and_then(JsonValue::as_i64)
    {
        return Err("expected zero-based constant-rate footage".into());
    }
    let limits = DecodeLimits {
        max_width: w,
        max_height: h,
        max_frames: count,
        ..LIMITS
    };
    let movie =
        ffmpeg_native::demux_decode_yuv420_from_file(&path, &limits).map_err(|e| e.to_string())?;
    if movie.len() != count as usize
        || !movie.iter().enumerate().all(|(i, f)| {
            f.width == w
                && f.height == h
                && f.is_valid_layout()
                && step.checked_mul(i as i64) == Some(f.pts)
        })
    {
        return Err("unexpected video layout or PTS".into());
    }
    source.checked(root, "mp4")?;
    Ok((rate, movie))
}

pub(super) fn linear_video(frame: &VideoFrame) -> Result<ImageRgba, String> {
    let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED).map_err(|e| e.to_string())?;
    linear(frame.width as usize, frame.height as usize, &rgba)
}
fn linear(w: usize, h: usize, rgba: &[u8]) -> Result<ImageRgba, String> {
    let channel = |v: u8| srgb_to_linear_f32(v as f32 / 255.);
    let pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            [
                channel(p[0]),
                channel(p[1]),
                channel(p[2]),
                p[3] as f32 / 255.,
            ]
        })
        .collect();
    ImageRgba::from_pixels(w, h, LIMITS.max_width as usize, pixels).map_err(|e| e.to_string())
}

// mediaio returns the first raw frame without ancillary color or animation
// metadata. Limit this adapter to static sRGB, so no profile is silently lost.
fn check_png_profile(bytes: &[u8]) -> Result<(), String> {
    let mut chunks = bytes.get(8..).ok_or("missing PNG header")?;
    while chunks.len() >= 12 {
        let size = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
        let kind = &chunks[4..8];
        if matches!(
            kind,
            b"acTL" | b"fcTL" | b"fdAT" | b"gAMA" | b"cHRM" | b"iCCP" | b"cICP"
        ) {
            return Err("expected a static untagged or sRGB PNG".into());
        }
        chunks = chunks[12..].get(size..).ok_or("invalid PNG chunk length")?;
        if kind == b"IEND" {
            return if size == 0 && chunks.is_empty() {
                Ok(())
            } else {
                Err("invalid PNG end".into())
            };
        }
    }
    Err("incomplete PNG".into())
}

pub(super) fn masked_plate(
    root: &Path,
    plate: &Asset,
    mask_file: &Asset,
    w: usize,
    h: usize,
) -> Result<ImageRgba, String> {
    let png = |src: &Asset| -> Result<Vec<u8>, String> {
        let bytes = src.checked(root, "png")?;
        check_png_profile(&bytes)?;
        let pixels = decode_png_raw(&bytes, &LIMITS).map_err(|e| e.to_string())?;
        if pixels.bit_depth != 8
            || pixels.color_type != PngColorType::Rgba
            || pixels.width as usize != w
            || pixels.height as usize != h
        {
            return Err(format!("{} must be {w}x{h} RGBA8", src.name));
        }
        Ok(pixels.data)
    };
    let mut foreground = linear(w, h, &png(plate)?)?;
    let raw = png(mask_file)?;
    let mut mask = Mask::new();
    for y0 in (0..h).step_by(TILE_SIZE) {
        for x0 in (0..w).step_by(TILE_SIZE) {
            let mut tile = vec![0.; TILE_PIXEL_COUNT];
            let rows = TILE_SIZE.min(h - y0);
            let cols = TILE_SIZE.min(w - x0);
            for y in 0..rows {
                for x in 0..cols {
                    tile[y * TILE_SIZE + x] = raw[((y0 + y) * w + x0 + x) * 4 + 3] as f32 / 255.;
                }
            }
            mask.write_tile((x0 / TILE_SIZE) as i32, (y0 / TILE_SIZE) as i32, tile)
                .map_err(|e| e.to_string())?;
        }
    }
    for (i, p) in foreground.pixels.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let alpha = mask
            .tile_at((x / TILE_SIZE) as i32, (y / TILE_SIZE) as i32)
            .map_or(0., |tile| tile[(y % TILE_SIZE) * TILE_SIZE + x % TILE_SIZE]);
        p[3] = compose_alpha(p[3], alpha, 1.).map_err(|e| e.to_string())?;
    }
    Ok(foreground)
}
