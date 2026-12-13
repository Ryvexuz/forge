//! Editable single-card titles over an existing timeline. The caller owns
//! project and font files. Scripts cannot access files or start processes.
mod render;
use crate::{ExprContext, eval_expression};
use foundation::sha256::sha256_hex;
use reflect::{
    change::{Change, ChangeSink},
    desc::Reflect,
    limits::Limits,
    macros::Field,
    script::{ScriptReport, run_script},
    text::{load_text, save_text},
};
use text::font::FontFace;
use timeline::{
    curve::Curve,
    time::{TICKS_PER_SECOND, Time},
    track::{Interp, Keyframe},
};

const LIMITS: Limits = Limits {
    max_text_file_bytes: 8192,
    max_list_length: 32,
    max_path_length: 128,
    max_nesting_depth: 8,
};
const MAX_TIME: i64 = 600 * TICKS_PER_SECOND;

reflect::reflect! {
    #[reflect(version=1)]
    pub struct TitleKey{pub tick:i64,pub amount:f64}
}

reflect::reflect! {
    #[reflect(version=1)]
    pub struct TitleSpec{
        pub heading:String,pub caption:String,pub font_sha256:String,
        pub start_tick:i64,pub keys:Vec<TitleKey>,pub orbit:String
    }
}

/// One Latin title with a lower-third background, a vector sun and a scripted orbit.
pub struct Title {
    spec: TitleSpec,
    face: FontFace,
    motion: Curve,
}

struct Sink;
impl ChangeSink for Sink {
    fn changed(&mut self, _: &Change) {}
}

impl Title {
    /// The keys are relative to start and use common timeline ticks.
    /// The last key is the exclusive end of the card.
    pub fn new(
        font: &[u8],
        heading: &str,
        caption: &str,
        start: Time,
        keys: Vec<TitleKey>,
    ) -> Result<Self, String> {
        let face = Self::font(font)?;
        let spec = TitleSpec {
            heading: heading.into(),
            caption: caption.into(),
            font_sha256: sha256_hex(font),
            start_tick: start.0,
            keys,
            orbit: "sin(2*pi*t/duration)".into(),
        };
        Self::validated(face, spec)
    }
    fn font(bytes: &[u8]) -> Result<FontFace, String> {
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("title font exceeds 4 MiB".into());
        }
        FontFace::from_bytes(bytes.to_vec(), 0).map_err(|e| e.to_string())
    }
    fn validated(face: FontFace, spec: TitleSpec) -> Result<Self, String> {
        if spec.font_sha256 != sha256_hex(face.raw_bytes()) {
            return Err("title font changed".into());
        }
        if spec.start_tick < 0
            || !(2..=32).contains(&spec.keys.len())
            || spec.keys[0].tick != 0
            || spec.orbit.len() > 96
        {
            return Err("invalid start, key count, first key or expression length".into());
        }
        for (label, max) in [(&spec.heading, 32), (&spec.caption, 48)] {
            if label.trim().is_empty()
                || label.len() > max
                || !label
                    .chars()
                    .all(|c| c == ' ' || c.is_ascii_graphic() && face.glyph_index(c).is_some())
            {
                return Err("expected supported printable Latin text".into());
            }
        }
        let mut keys = Vec::new();
        for k in &spec.keys {
            if !(0..=MAX_TIME).contains(&k.tick)
                || !(0.0..=1.0).contains(&k.amount)
                || spec.start_tick > MAX_TIME - k.tick
            {
                return Err("title keys must lie within ten minutes and [0,1]".into());
            }
            keys.push(Keyframe {
                time: Time(k.tick),
                value: k.amount,
                interp: Interp::Hermite,
                handles: Some([(-1., 0.), (1., 0.)]),
            });
        }
        let motion = Curve::new(keys).map_err(|e| format!("title curve: {e:?}"))?;
        let title = Self { spec, face, motion };
        for k in &title.spec.keys {
            title.phase(k.tick)?;
        }
        Ok(title)
    }
    pub fn spec(&self) -> &TitleSpec {
        &self.spec
    }
    pub fn duration(&self) -> Time {
        Time(self.spec.keys.last().unwrap().tick)
    }
    fn phase(&self, local: i64) -> Result<f64, String> {
        let s = TICKS_PER_SECOND as f64;
        let ctx = ExprContext {
            t: local as f64 / s,
            index: 0.,
            duration: self.duration().0 as f64 / s,
        };
        let v = eval_expression(&self.spec.orbit, ctx, 48).map_err(|e| e.to_string())?;
        if !(-1.0..=1.0).contains(&v) {
            return Err("orbit must stay within [-1,1]".into());
        }
        Ok(v)
    }

    /// Apply a bounded reflection script against a candidate, committing only
    /// after all commands and final settings validate.
    pub fn script(&mut self, text: &str) -> Result<ScriptReport, String> {
        if text.lines().count() > 64 {
            return Err("too many title commands".into());
        }
        let mut spec = self.spec.clone();
        let report =
            run_script(text, "title", &mut spec, &LIMITS, &mut Sink).map_err(|e| e.to_string())?;
        if !report.errors.is_empty() {
            return Err("title command failed".into());
        }
        *self = Self::validated(self.face.clone(), spec)?;
        Ok(report)
    }
    /// Preserve every key exactly. A duration that needs fractional ticks is refused.
    pub fn retime(&mut self, start: Time, duration: Time) -> Result<(), String> {
        if duration.0 <= 0 {
            return Err("expected positive duration".into());
        }
        let old = i128::from(self.duration().0);
        let mut spec = self.spec.clone();
        spec.start_tick = start.0;
        for k in &mut spec.keys {
            let n = i128::from(k.tick) * i128::from(duration.0);
            if n % old != 0 {
                return Err("retime needs fractional ticks".into());
            }
            k.tick = i64::try_from(n / old).map_err(|_| "retime out of range")?;
        }
        *self = Self::validated(self.face.clone(), spec)?;
        Ok(())
    }
    pub fn save(&self) -> Result<String, String> {
        save_text(&TitleSpec::desc(), &self.spec.to_value(), &LIMITS).map_err(|e| e.to_string())
    }
    pub fn load(text: &str, font: &[u8]) -> Result<Self, String> {
        let record = load_text(&TitleSpec::desc(), text, &LIMITS).map_err(|e| e.to_string())?;
        if !record.notes.is_empty() {
            return Err("unsupported title fields".into());
        }
        let spec = TitleSpec::from_value(record.value).ok_or("invalid title document")?;
        Self::validated(Self::font(font)?, spec)
    }
}
