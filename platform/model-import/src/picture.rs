//! Pictures: finds them, and makes of them what glTF wants.
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage};
use serde_json::json;
use ufbx::{Texture, WrapMode};

use crate::glb::File;

/// A picture in the source.
#[derive(Clone, Copy)]
pub struct Slot<'a>(pub &'a Texture);

/// What shows of what is behind something with this picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holes {
    None,
    /// All or nothing.
    Cut,
    Soft,
}

/// The bytes of a file, and the picture in them.
struct Loaded {
    bytes: Vec<u8>,
    format: ImageFormat,
    image: DynamicImage,
}

#[derive(PartialEq, Eq, Hash)]
enum Use {
    Color(String, Option<String>),
    Mask(String),
    Surface(Option<(String, bool)>, Option<String>),
    Shine(String),
    Bumps(String),
    Plain(String),
}

pub struct Pictures {
    folder: PathBuf,
    side: u32,
    loaded: HashMap<String, Option<Rc<Loaded>>>,
    /// What is in the new file: the place, and its holes.
    made: HashMap<Use, (Option<usize>, Holes)>,
    samplers: HashMap<[u32; 2], usize>,
    missing: BTreeSet<String>,
    unread: BTreeSet<String>,
    turned: BTreeSet<String>,
}

impl Pictures {
    pub fn new(path: &Path, side: u32) -> Self {
        Self {
            folder: path.parent().map(Path::to_owned).unwrap_or_default(),
            side: side.max(1),
            loaded: HashMap::new(),
            made: HashMap::new(),
            samplers: HashMap::new(),
            missing: BTreeSet::new(),
            unread: BTreeSet::new(),
            turned: BTreeSet::new(),
        }
    }

    pub fn tell(&self, notes: &mut Vec<String>) {
        for name in &self.missing {
            notes.push(format!(
                "the picture {name} was not found: put it next to the model and bring it in again"
            ));
        }
        for name in &self.unread {
            notes.push(format!("the picture {name} cannot be read"));
        }
        for name in &self.turned {
            notes.push(format!(
                "{name}: green was turned around, as bumps pointed down in it"
            ));
        }
    }

    fn load(&mut self, slot: Slot) -> Option<Rc<Loaded>> {
        let key = key_of(slot);
        if let Some(known) = self.loaded.get(&key) {
            return known.clone();
        }
        let shown = last_part(&slot.0.filename).to_owned();
        let bytes = if slot.0.content.is_empty() {
            let found = self.find(slot.0).and_then(|path| std::fs::read(path).ok());
            if found.is_none() {
                self.missing.insert(shown.clone());
            }
            found
        } else {
            Some(slot.0.content.to_vec())
        };
        let read = bytes.and_then(|bytes| {
            // Such files do not say at their start what they are.
            let named = ImageFormat::from_path(&shown).ok();
            let format = image::guess_format(&bytes).ok().or(named);
            let image = format.and_then(|format| decode_picture(&bytes, format));
            let (Some(format), Some(image)) = (format, image) else {
                self.unread.insert(shown);
                return None;
            };
            Some(Rc::new(Loaded {
                bytes,
                format,
                image,
            }))
        });
        self.loaded.insert(key, read.clone());
        read
    }

    /// Files say where a picture was on the computer that made them. So it is looked for there, and by its name around
    /// the model.
    fn find(&self, texture: &Texture) -> Option<PathBuf> {
        for name in [
            &texture.relative_filename,
            &texture.filename,
            &texture.absolute_filename,
        ] {
            let path = self.folder.join(name.replace('\\', "/"));
            if !name.is_empty() && path.is_file() {
                return Some(path);
            }
        }
        let name = last_part(&texture.filename).to_lowercase();
        if name.is_empty() {
            return None;
        }
        let stem = |name: &str| {
            name.rsplit_once('.')
                .map_or(name.to_owned(), |it| it.0.to_owned())
        };
        let mut folders = vec![self.folder.clone()];
        let mut around = below(&self.folder);
        if let Some(above) = self
            .folder
            .canonicalize()
            .ok()
            .and_then(|it| it.parent().map(Path::to_owned))
        {
            around.extend(below(&above).into_iter().filter(|it| is_for_pictures(it)));
            folders.push(above);
        }
        folders.extend(around);
        let files: Vec<PathBuf> = folders.iter().flat_map(|it| files_in(it)).collect();
        let named = |path: &PathBuf| {
            path.file_name()
                .and_then(|it| it.to_str())
                .unwrap_or_default()
                .to_lowercase()
        };
        // The same picture is often there in another format.
        let other = |path: &&PathBuf| {
            stem(&named(path)) == stem(&name) && ImageFormat::from_path(path).is_ok()
        };
        files
            .iter()
            .find(|path| named(path) == name)
            .or_else(|| files.iter().find(other))
            .cloned()
    }

    fn put(&mut self, slot: Slot, bytes: &[u8], kind: &str, out: &mut File) -> usize {
        let view = out.view(bytes, None);
        let source = out.push(
            "images",
            json!({"bufferView": view, "mimeType": kind, "name": last_part(&slot.0.filename)}),
        );
        let wrap = [slot.0.wrap_u, slot.0.wrap_v]
            .map(|it| if it == WrapMode::Clamp { 33071 } else { 10497 });
        let sampler = *self.samplers.entry(wrap).or_insert_with(|| {
            out.push(
                "samplers",
                json!({"magFilter": 9729, "minFilter": 9987, "wrapS": wrap[0], "wrapT": wrap[1]}),
            )
        });
        out.push("textures", json!({"source": source, "sampler": sampler}))
    }

    /// Writes a picture that may have changed.
    fn write(
        &mut self,
        slot: Slot,
        image: &DynamicImage,
        exact: bool,
        out: &mut File,
    ) -> Option<usize> {
        let image = self.fitting(image);
        let (bytes, kind) = encoded(&image, exact)?;
        Some(self.put(slot, &bytes, kind, out))
    }

    /// Writes a picture as it is, in its own bytes where that can be.
    fn keep(&mut self, slot: Slot, loaded: &Loaded, exact: bool, out: &mut File) -> Option<usize> {
        let fits = loaded.image.width().max(loaded.image.height()) <= self.side;
        match loaded.format {
            ImageFormat::Png if fits => Some(self.put(slot, &loaded.bytes, "image/png", out)),
            ImageFormat::Jpeg if fits => Some(self.put(slot, &loaded.bytes, "image/jpeg", out)),
            _ => self.write(slot, &loaded.image, exact, out),
        }
    }

    fn fitting(&self, image: &DynamicImage) -> DynamicImage {
        if image.width().max(image.height()) > self.side {
            image.resize(self.side, self.side, FilterType::Triangle)
        } else {
            image.clone()
        }
    }

    /// The colour, with holes where a second picture has them.
    pub fn color(
        &mut self,
        slot: Slot,
        holes: Option<Slot>,
        out: &mut File,
    ) -> (Option<usize>, Holes) {
        let key = Use::Color(key_of(slot), holes.map(key_of));
        if let Some(known) = self.made.get(&key) {
            return *known;
        }
        let mut made = (None, Holes::None);
        if let Some(loaded) = self.load(slot) {
            let mask = holes.and_then(|it| self.load(it));
            made = match mask {
                Some(mask) => {
                    let mut image = self.fitting(&loaded.image).to_rgba8();
                    let mask = openness(&mask.image, image.dimensions());
                    for (pixel, open) in image.pixels_mut().zip(mask) {
                        pixel.0[3] = open;
                    }
                    let kind = kind_of(&image);
                    if kind == Holes::None {
                        (self.keep(slot, &loaded, false, out), kind)
                    } else {
                        (self.write(slot, &image.into(), true, out), kind)
                    }
                }
                // Alpha that nobody asked for says something else in many files, such as how much it shines.
                None if loaded.image.color().has_alpha() => {
                    let plain = DynamicImage::from(loaded.image.to_rgb8());
                    (self.write(slot, &plain, false, out), Holes::None)
                }
                None => (self.keep(slot, &loaded, false, out), Holes::None),
            };
        }
        self.made.insert(key, made);
        made
    }

    fn once(&mut self, key: Use, make: impl FnOnce(&mut Self) -> Option<usize>) -> Option<usize> {
        if let Some(known) = self.made.get(&key) {
            return known.0;
        }
        let place = make(self);
        self.made.insert(key, (place, Holes::None));
        place
    }

    /// White with holes.
    pub fn mask(&mut self, slot: Slot, out: &mut File) -> Option<usize> {
        self.once(Use::Mask(key_of(slot)), |own| {
            let loaded = own.load(slot)?;
            let mask = own.fitting(&loaded.image);
            let size = (mask.width(), mask.height());
            let mut image = RgbaImage::from_pixel(size.0, size.1, image::Rgba([255; 4]));
            for (pixel, open) in image.pixels_mut().zip(openness(&mask, size)) {
                pixel.0[3] = open;
            }
            own.write(slot, &image.into(), true, out)
        })
    }

    /// Roughness in green and metal in blue. A roughness that is a gloss gets turned around.
    pub fn surface(
        &mut self,
        rough: Option<(Slot, bool)>,
        metal: Option<Slot>,
        out: &mut File,
    ) -> Option<usize> {
        let key = Use::Surface(
            rough.map(|(slot, glossy)| (key_of(slot), glossy)),
            metal.map(key_of),
        );
        self.once(key, |own| {
            let slot = rough.map(|it| it.0).or(metal)?;
            let rough = rough.and_then(|(slot, glossy)| Some((own.load(slot)?, glossy)));
            let metal = metal.and_then(|slot| own.load(slot));
            // One file for both is packed the way that glTF has it.
            if let (Some((a, false)), Some(b)) = (&rough, &metal)
                && Rc::ptr_eq(a, b)
                && !is_grey(&a.image)
            {
                return own.keep(slot, a, true, out);
            }
            let whole = rough.as_ref().map(|it| &it.0).or(metal.as_ref())?;
            let first = own.fitting(&whole.image);
            let size = (first.width(), first.height());
            let level = |loaded: &Loaded| sized(&loaded.image, size).to_luma8().into_raw();
            let rough_level = rough.as_ref().map(|(loaded, glossy)| {
                let mut level = level(loaded);
                if *glossy {
                    level.iter_mut().for_each(|v| *v = 255 - *v);
                }
                level
            });
            let metal_level = metal.as_ref().map(|loaded| level(loaded));
            let at =
                |level: &Option<Vec<u8>>, k: usize| level.as_ref().map_or(255, |level| level[k]);
            let mut image = RgbImage::new(size.0, size.1);
            for (k, pixel) in image.pixels_mut().enumerate() {
                pixel.0 = [255, at(&rough_level, k), at(&metal_level, k)];
            }
            own.write(slot, &image.into(), true, out)
        })
    }

    /// Roughness from how brightly something shines in files from before there was one.
    pub fn shine(&mut self, slot: Slot, out: &mut File) -> Option<usize> {
        self.once(Use::Shine(key_of(slot)), |own| {
            let loaded = own.load(slot)?;
            let level = own.fitting(&loaded.image).to_luma8();
            let mut image = RgbImage::new(level.width(), level.height());
            for (pixel, level) in image.pixels_mut().zip(level.pixels()) {
                let shine = f32::from(level.0[0]) / 255.0;
                pixel.0 = [255, ((0.95 - 0.6 * shine.sqrt()) * 255.0).round() as u8, 0];
            }
            own.write(slot, &image.into(), true, out)
        })
    }

    /// Which way each place of the surface faces. Pictures of heights become one.
    pub fn bumps(&mut self, slot: Slot, out: &mut File) -> Option<usize> {
        self.once(Use::Bumps(key_of(slot)), |own| {
            let loaded = own.load(slot)?;
            if is_grey(&loaded.image) {
                let image = from_heights(&own.fitting(&loaded.image));
                return own.write(slot, &image.into(), true, out);
            }
            let mut image = loaded.image.to_rgb8();
            if points_down(&image) {
                image
                    .pixels_mut()
                    .for_each(|pixel| pixel.0[1] = 255 - pixel.0[1]);
                own.turned.insert(last_part(&slot.0.filename).to_owned());
                return own.write(slot, &image.into(), true, out);
            }
            own.keep(slot, &loaded, true, out)
        })
    }

    pub fn plain(&mut self, slot: Slot, out: &mut File) -> Option<usize> {
        self.once(Use::Plain(key_of(slot)), |own| {
            let loaded = own.load(slot)?;
            own.keep(slot, &loaded, false, out)
        })
    }
}

fn key_of(slot: Slot) -> String {
    let texture = slot.0;
    let wrap = [texture.wrap_u, texture.wrap_v].map(|it| it == WrapMode::Clamp);
    if texture.filename.is_empty() {
        format!("{} {wrap:?}", texture.element.element_id)
    } else {
        format!("{} {wrap:?}", &*texture.filename)
    }
}

fn last_part(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut paths: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    entries(folder)
        .into_iter()
        .filter(|it| it.is_file())
        .collect()
}

fn below(folder: &Path) -> Vec<PathBuf> {
    entries(folder)
        .into_iter()
        .filter(|it| it.is_dir())
        .collect()
}

/// Next to the folder of a model only these are looked into.
fn is_for_pictures(folder: &Path) -> bool {
    let name = folder
        .file_name()
        .and_then(|it| it.to_str())
        .unwrap_or_default()
        .to_lowercase();
    ["tex", "map", "image", "picture", "material"]
        .iter()
        .any(|part| name.contains(part))
}

fn decode_picture(bytes: &[u8], format: ImageFormat) -> Option<DynamicImage> {
    match format {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Bmp => {
            let picture = picture_ingress::decode_format(
                bytes,
                match format {
                    ImageFormat::Png => picture_ingress::Format::Png,
                    ImageFormat::Jpeg => picture_ingress::Format::Jpeg,
                    _ => picture_ingress::Format::Bmp,
                },
                &picture_ingress::Limits::textures(),
                false,
            )
            .ok()?;
            picture_to_dynamic(picture)
        }
        _ => image::load_from_memory_with_format(bytes, format).ok(),
    }
}

fn picture_to_dynamic(picture: picture_ingress::Picture) -> Option<DynamicImage> {
    use picture_ingress::{Color, Depth};
    let (w, h) = (picture.width, picture.height);
    match (picture.color, picture.depth) {
        (Color::Grey, Depth::U8) => image::GrayImage::from_raw(w, h, picture.data).map(Into::into),
        (Color::GreyAlpha, Depth::U8) => {
            image::GrayAlphaImage::from_raw(w, h, picture.data).map(Into::into)
        }
        (Color::Rgb, Depth::U8) => image::RgbImage::from_raw(w, h, picture.data).map(Into::into),
        (Color::Rgba, Depth::U8) => image::RgbaImage::from_raw(w, h, picture.data).map(Into::into),
        (Color::Grey, Depth::U16) => {
            image::ImageBuffer::from_raw(w, h, u16s(&picture.data)).map(DynamicImage::ImageLuma16)
        }
        (Color::GreyAlpha, Depth::U16) => {
            image::ImageBuffer::from_raw(w, h, u16s(&picture.data)).map(DynamicImage::ImageLumaA16)
        }
        (Color::Rgb, Depth::U16) => {
            image::ImageBuffer::from_raw(w, h, u16s(&picture.data)).map(DynamicImage::ImageRgb16)
        }
        (Color::Rgba, Depth::U16) => {
            image::ImageBuffer::from_raw(w, h, u16s(&picture.data)).map(DynamicImage::ImageRgba16)
        }
    }
}

fn u16s(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_ne_bytes(c))
        .collect()
}

fn encoded(image: &DynamicImage, exact: bool) -> Option<(Vec<u8>, &'static str)> {
    let mut bytes = Vec::new();
    if exact || image.color().has_alpha() {
        let plain: DynamicImage = if image.color().has_alpha() {
            image.to_rgba8().into()
        } else {
            image.to_rgb8().into()
        };
        plain
            .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
            .ok()?;
        Some((bytes, "image/png"))
    } else {
        JpegEncoder::new_with_quality(&mut bytes, 92)
            .encode_image(&image.to_rgb8())
            .ok()?;
        Some((bytes, "image/jpeg"))
    }
}

fn sized(image: &DynamicImage, (width, height): (u32, u32)) -> DynamicImage {
    if (image.width(), image.height()) == (width, height) {
        image.clone()
    } else {
        image.resize_exact(width, height, FilterType::Triangle)
    }
}

/// How much is there at each pixel: what alpha says if the picture has one, or else how bright it is.
fn openness(image: &DynamicImage, size: (u32, u32)) -> Vec<u8> {
    let image = sized(image, size);
    if image.color().has_alpha() {
        image.to_rgba8().pixels().map(|pixel| pixel.0[3]).collect()
    } else {
        image.to_luma8().into_raw()
    }
}

fn kind_of(image: &RgbaImage) -> Holes {
    let (mut holes, mut between) = (0_usize, 0_usize);
    for pixel in image.pixels() {
        holes += usize::from(pixel.0[3] < 250);
        between += usize::from((26..230).contains(&pixel.0[3]));
    }
    if holes * 1000 < image.pixels().len() {
        Holes::None
    } else if between * 3 > image.pixels().len() {
        Holes::Soft
    } else {
        Holes::Cut
    }
}

fn is_grey(image: &DynamicImage) -> bool {
    if !image.color().has_color() {
        return true;
    }
    let image = image.to_rgb8();
    let step = (image.pixels().len() / 20_000).max(1);
    (image.pixels().step_by(step)).all(|p| p.0[0].abs_diff(p.0[1]).max(p.0[1].abs_diff(p.0[2])) < 8)
}

/// How steep a surface is that faces the way a pixel says, across and up.
fn slopes(pixel: [u8; 3]) -> [f64; 2] {
    let [x, y, z] = pixel.map(|v| f64::from(v) / 127.5 - 1.0);
    [x, y].map(|v| -v / z.max(0.2))
}

/// Whether green says down where it should say up. Slopes of real bumps fit together: going across and then up
/// leads as high as going up and then across. With green the wrong way round they do not.
fn points_down(image: &RgbImage) -> bool {
    let (width, height) = image.dimensions();
    let (mut up, mut down) = (0.0, 0.0);
    let step = (width.max(height) / 512).max(1);
    for y in (1..height.saturating_sub(1)).step_by(step as usize) {
        for x in (1..width.saturating_sub(1)).step_by(step as usize) {
            let at = |x: u32, y: u32| slopes(image.get_pixel(x, y).0);
            // Rows go down, and slopes up.
            let across = at(x, y - 1)[0] - at(x, y + 1)[0];
            let along = at(x + 1, y)[1] - at(x - 1, y)[1];
            // Edges between parts of a picture say nothing about bumps.
            if across.abs().max(along.abs()) < 1.0 {
                up += (across - along).powi(2);
                down += (across + along).powi(2);
            }
        }
    }
    down < up * 0.8
}

fn from_heights(image: &DynamicImage) -> RgbImage {
    let heights = image.to_luma16();
    let (width, height) = heights.dimensions();
    let at = |x: u32, y: u32| f64::from(heights.get_pixel(x % width, y % height).0[0]) / 65535.0;
    // The whole range is as high as eight pixels of a picture of 1,024.
    let steep = 4.0 * f64::from(width.max(height)) / 1024.0;
    RgbImage::from_fn(width, height, |x, y| {
        let across = at(x + 1, y) - at(x + width - 1, y);
        let up = at(x, y + height - 1) - at(x, y + 1);
        let normal = [-across * steep, -up * steep, 1.0];
        let long = normal.iter().map(|v| v * v).sum::<f64>().sqrt();
        image::Rgb(normal.map(|v| ((v / long * 0.5 + 0.5) * 255.0).round() as u8))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_pictures_match_the_image_crate() {
        let rgba = image::RgbaImage::from_fn(9, 7, |x, y| {
            image::Rgba([x as u8 * 25, y as u8 * 35, 90, x as u8 * 28])
        });
        let all: DynamicImage = rgba.into();
        for (image, format) in [
            (all.clone(), ImageFormat::Png),
            (all.to_luma8().into(), ImageFormat::Png),
            (all.to_luma_alpha16().into(), ImageFormat::Png),
            (all.to_rgb16().into(), ImageFormat::Png),
            (all.to_rgb8().into(), ImageFormat::Bmp),
            (all.clone(), ImageFormat::Bmp),
            (all.to_rgb8().into(), ImageFormat::Jpeg),
            (all.to_luma8().into(), ImageFormat::Jpeg),
        ] {
            let mut bytes = Vec::new();
            image
                .write_to(&mut std::io::Cursor::new(&mut bytes), format)
                .unwrap();
            let old = image::load_from_memory_with_format(&bytes, format).unwrap();
            let new = decode_picture(&bytes, format).expect("owned decode");
            assert_eq!(new.color(), old.color(), "{format:?}");
            assert_eq!((new.width(), new.height()), (old.width(), old.height()));
            let tol = if format == ImageFormat::Jpeg { 4 } else { 0 };
            assert_eq!(new.as_bytes().len(), old.as_bytes().len());
            assert!(
                new.as_bytes()
                    .iter()
                    .zip(old.as_bytes())
                    .all(|(a, b)| a.abs_diff(*b) <= tol),
                "{format:?} {:?}",
                old.color()
            );
        }
    }

    #[test]
    fn green_that_points_down_is_noticed() {
        let heights = image::GrayImage::from_fn(128, 128, |x, y| {
            let (x, y) = (f64::from(x) * 0.12, f64::from(y) * 0.09);
            image::Luma([(127.0 + 60.0 * (x + (y * 1.3).sin()).sin() * (y - x * 0.4).cos()) as u8])
        });
        let mut bumps = from_heights(&heights.into());
        assert!(!points_down(&bumps));
        bumps
            .pixels_mut()
            .for_each(|pixel| pixel.0[1] = 255 - pixel.0[1]);
        assert!(points_down(&bumps));
        // Where nothing is bumpy it stays as it is.
        assert!(!points_down(&RgbImage::from_pixel(
            64,
            64,
            image::Rgb([128, 128, 255])
        )));
    }
}
