//! What a mark looks like, and its file.

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, Types};
use foundation::json_record;

/// Value of `format` in a saved decal.
pub const DECAL_FORMAT: &str = "decal";
/// Version that [`DecalDef::to_json`] writes and [`DecalDef::from_json`] reads.
pub const DECAL_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 1 << 20;
/// Marks of one kind at a time.
pub const MAX_MARKS: u32 = 4096;

/// What takes a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct On {
    /// The ground, buildings and everything that is none of the others.
    pub world: bool,
    /// What has a skeleton.
    pub characters: bool,
    pub vehicles: bool,
}

impl On {
    pub const WORLD: u8 = 1;
    pub const CHARACTERS: u8 = 2;
    pub const VEHICLES: u8 = 4;

    /// One bit for each.
    pub fn bits(self) -> u8 {
        let bit = |on: bool, bit: u8| if on { bit } else { 0 };
        bit(self.world, Self::WORLD)
            | bit(self.characters, Self::CHARACTERS)
            | bit(self.vehicles, Self::VEHICLES)
    }
}

/// How one kind of mark looks and how long it stays.
#[derive(Clone, Debug, PartialEq)]
pub struct DecalDef {
    /// Pictures by their path from the folder of the file. The opacity of the colour
    /// picture is that of the mark, also for the other pictures. With others but without it the
    /// colour below stays, and without any picture the tint fills the whole mark.
    pub color: Option<String>,
    pub normal: Option<String>,
    /// Roughness in green and metal in blue, as in glTF.
    pub surface: Option<String>,
    pub glow: Option<String>,
    /// Columns and rows of pictures in each file. Every mark takes one of them.
    pub grid: [u32; 2],
    /// Width and height in metres. For a track the width only.
    pub size: [f32; 2],
    /// How much larger or smaller a mark can be: 0.2 is from 80 to 120 percent.
    pub size_spread: f32,
    /// How far it reaches through the surface, in metres, half of it on each side.
    pub depth: f32,
    /// Whether each lies another way round.
    pub turned: bool,
    pub tint: [f32; 3],
    pub opacity: f32,
    /// How much of the metal and roughness of what is below it changes. Without a surface picture
    /// these are the values that it changes to.
    pub metallic: f32,
    pub roughness: f32,
    /// How strong the normal picture is.
    pub relief: f32,
    pub glow_strength: f32,
    /// Degrees between the mark and a surface at which it begins to fade, and is gone.
    pub angle_fade: [f32; 2],
    /// Share of the depth over which it fades at either end, up to 0.5.
    pub end_fade: f32,
    /// Those with a higher number are on top.
    pub order: i32,
    pub on: On,
    /// How long it stays, without the fading. 0 is for ever.
    pub seconds: f32,
    /// How long it takes to go.
    pub fade: f32,
    /// How many there can be. The oldest makes room.
    pub most: u32,
    /// Metres of a track after which its picture starts again.
    pub repeat: f32,
}

impl Default for DecalDef {
    fn default() -> Self {
        Self {
            color: None,
            normal: None,
            surface: None,
            glow: None,
            grid: [1, 1],
            size: [1.0, 1.0],
            size_spread: 0.0,
            depth: 0.5,
            turned: false,
            tint: [1.0; 3],
            opacity: 1.0,
            metallic: 0.0,
            roughness: 0.8,
            relief: 1.0,
            glow_strength: 1.0,
            angle_fade: [60.0, 80.0],
            end_fade: 0.2,
            order: 0,
            on: On {
                world: true,
                characters: false,
                vehicles: true,
            },
            seconds: 0.0,
            fade: 2.0,
            most: 256,
            repeat: 1.0,
        }
    }
}

impl Form for On {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let mut on = Self {
            world: false,
            characters: false,
            vehicles: false,
        };
        for word in Vec::<String>::read(value)? {
            match word.as_str() {
                "world" => on.world = true,
                "characters" => on.characters = true,
                "vehicles" => on.vehicles = true,
                _ => return Err("needs some of world characters vehicles".into()),
            }
        }
        Ok(on)
    }
    fn write(&self) -> JsonValue {
        let words = [
            (self.world, "world"),
            (self.characters, "characters"),
            (self.vehicles, "vehicles"),
        ];
        let words = words.into_iter().filter(|(on, _)| *on);
        JsonValue::Array(words.map(|(_, w)| JsonValue::String(w.into())).collect())
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("What it can lie on.", |_| {
            "{ \"world\" | \"characters\" | \"vehicles\" }".to_owned()
        })
    }
}

impl Record for DecalDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::default();
        f.needed("format", &mut String::from(DECAL_FORMAT))?;
        f.needed("version", &mut { DECAL_VERSION })?;
        f.field("color", &mut self.color, &None)?;
        f.field("normal", &mut self.normal, &None)?;
        f.field("surface", &mut self.surface, &None)?;
        f.field("glow", &mut self.glow, &None)?;
        f.field("grid", &mut self.grid, &usual.grid)?;
        f.field("size", &mut self.size, &usual.size)?;
        f.field("size_spread", &mut self.size_spread, &usual.size_spread)?;
        f.field("depth", &mut self.depth, &usual.depth)?;
        f.field("turned", &mut self.turned, &usual.turned)?;
        f.field("tint", &mut self.tint, &usual.tint)?;
        f.field("opacity", &mut self.opacity, &usual.opacity)?;
        f.field("metallic", &mut self.metallic, &usual.metallic)?;
        f.field("roughness", &mut self.roughness, &usual.roughness)?;
        f.field("relief", &mut self.relief, &usual.relief)?;
        let glow = &usual.glow_strength;
        f.field("glow_strength", &mut self.glow_strength, glow)?;
        f.field("angle_fade", &mut self.angle_fade, &usual.angle_fade)?;
        f.field("end_fade", &mut self.end_fade, &usual.end_fade)?;
        f.field("order", &mut self.order, &usual.order)?;
        f.field("on", &mut self.on, &usual.on)?;
        f.field("seconds", &mut self.seconds, &usual.seconds)?;
        f.field("fade", &mut self.fade, &usual.fade)?;
        f.field("most", &mut self.most, &usual.most)?;
        f.field("repeat", &mut self.repeat, &usual.repeat)
    }
}
json_record!(DecalDef, DecalDef::default());

impl DecalDef {
    /// Reads and checks a file.
    pub fn from_json(text: &str) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err(format!("is larger than {MAX_FILE_BYTES} bytes"));
        }
        let value = parse_json_with_options(text, JsonOptions::default())
            .map_err(|error| error.to_string())?;
        let head = value.as_object().ok_or("needs { }")?;
        if head.get("format").and_then(JsonValue::as_str) != Some(DECAL_FORMAT) {
            return Err(format!("`format`: needs \"{DECAL_FORMAT}\""));
        }
        let version = head.get("version").and_then(JsonValue::as_u32);
        if version != Some(DECAL_VERSION) {
            return Err(format!("`version`: needs {DECAL_VERSION}"));
        }
        let def = Self::read(&value)?;
        def.check()?;
        Ok(def)
    }

    /// Only fails for numbers that are none.
    pub fn to_json(&self) -> Result<String, String> {
        to_json_pretty(&self.write()).map_err(|error| error.0)
    }

    /// The pictures it needs.
    pub fn pictures(&self) -> impl Iterator<Item = &str> {
        let all = [&self.color, &self.normal, &self.surface, &self.glow];
        all.into_iter().filter_map(|path| path.as_deref())
    }

    /// Whether all numbers make sense.
    pub fn check(&self) -> Result<(), String> {
        let within = |name: &str, value: f32, low: f32, high: f32| match value {
            v if v >= low && v <= high => Ok(()),
            _ => Err(format!("`{name}`: needs {low} to {high}")),
        };
        let [columns, rows] = self.grid;
        if !(1..=64).contains(&columns) || !(1..=64).contains(&rows) {
            return Err("`grid`: needs 1 to 64 columns and rows".into());
        }
        for side in self.size {
            within("size", side, 0.001, 1000.0)?;
        }
        within("size_spread", self.size_spread, 0.0, 0.9)?;
        within("depth", self.depth, 0.001, 1000.0)?;
        for part in self.tint {
            within("tint", part, 0.0, 1.0)?;
        }
        within("opacity", self.opacity, 0.0, 1.0)?;
        within("metallic", self.metallic, 0.0, 1.0)?;
        within("roughness", self.roughness, 0.0, 1.0)?;
        within("relief", self.relief, 0.0, 8.0)?;
        within("glow_strength", self.glow_strength, 0.0, 1000.0)?;
        let [begins, gone] = self.angle_fade;
        within("angle_fade", begins, 0.0, 90.0)?;
        within("angle_fade", gone, 0.0, 90.0)?;
        if begins > gone {
            return Err("`angle_fade`: the first angle needs to be the smaller one".into());
        }
        within("end_fade", self.end_fade, 0.0, 0.5)?;
        within("seconds", self.seconds, 0.0, 86_400.0)?;
        within("fade", self.fade, 0.0, 3600.0)?;
        within("repeat", self.repeat, 0.01, 1000.0)?;
        if !(1..=MAX_MARKS).contains(&self.most) {
            return Err(format!("`most`: needs 1 to {MAX_MARKS}"));
        }
        if !self.pictures().all(|path| !path.trim().is_empty()) {
            return Err("a picture needs a path".into());
        }
        if self.on.bits() == 0 {
            return Err("`on`: needs some of world characters vehicles".into());
        }
        Ok(())
    }

    /// What such a file can say, for scripts and for people.
    pub fn describe() -> String {
        foundation::json_form::describe(Self::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_keeps_everything_and_leaves_out_what_is_usual() {
        let plain = DecalDef::default();
        assert_eq!(
            plain
                .to_json()
                .unwrap()
                .split_whitespace()
                .collect::<String>(),
            r#"{"format":"decal","version":1}"#
        );
        let full = DecalDef {
            color: Some("hole.png".into()),
            normal: Some("hole_normal.png".into()),
            surface: Some("hole_surface.png".into()),
            glow: Some("hole_glow.png".into()),
            grid: [2, 3],
            size: [0.1, 0.2],
            size_spread: 0.25,
            depth: 0.3,
            turned: true,
            tint: [0.5, 0.25, 0.75],
            opacity: 0.5,
            metallic: 1.0,
            roughness: 0.25,
            relief: 2.0,
            glow_strength: 3.0,
            angle_fade: [30.0, 45.0],
            end_fade: 0.5,
            order: -2,
            on: On {
                world: false,
                characters: true,
                vehicles: true,
            },
            seconds: 20.0,
            fade: 5.0,
            most: 32,
            repeat: 0.5,
        };
        for def in [plain, full] {
            assert_eq!(DecalDef::from_json(&def.to_json().unwrap()), Ok(def));
        }
    }

    #[test]
    fn wrong_values_are_named() {
        for (rest, wrong) in [
            (r#""size":[0,1]"#, "`size`"),
            (r#""grid":[0,1]"#, "`grid`"),
            (r#""on":[]"#, "`on`"),
            (r#""on":["water"]"#, "`on`"),
            (r#""angle_fade":[80,60]"#, "`angle_fade`"),
            (r#""most":0"#, "`most`"),
            (r#""color":"""#, "path"),
            (r#""colour":"a.png""#, "colour"),
        ] {
            let text = format!(r#"{{"format":"decal","version":1,{rest}}}"#);
            let error = DecalDef::from_json(&text).unwrap_err();
            assert!(error.contains(wrong), "{rest}: {error}");
        }
        assert!(DecalDef::from_json(r#"{"format":"decal","version":2}"#).is_err());
        assert!(DecalDef::from_json(r#"{"format":"effect","version":1}"#).is_err());
    }
}
