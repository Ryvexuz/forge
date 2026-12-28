//! The kinds of files, as people call them.

use live_link::level_document::AssetKind;
use studio_ui::Icon;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Picture,
    ColorTable,
    Model,
    Material,
    Sound,
    SoundBank,
    Level,
    Ground,
    Script,
    Animation,
    Effect,
    Decal,
    Mind,
    Sequence,
    Menu,
    Texts,
    Font,
    Part,
    Other,
}

impl FileKind {
    pub const ALL: [Self; 19] = [
        Self::Picture,
        Self::ColorTable,
        Self::Model,
        Self::Material,
        Self::Sound,
        Self::SoundBank,
        Self::Level,
        Self::Ground,
        Self::Script,
        Self::Animation,
        Self::Effect,
        Self::Decal,
        Self::Mind,
        Self::Sequence,
        Self::Menu,
        Self::Texts,
        Self::Font,
        Self::Part,
        Self::Other,
    ];

    /// By the ending of the file, in upper or lower case.
    pub fn of(path: &str) -> Self {
        let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
        let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
        let fits = |kind: &Self| {
            kind.endings()
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ending))
        };
        Self::ALL.into_iter().find(fits).unwrap_or(Self::Other)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Picture => "Picture",
            Self::ColorTable => "Color table",
            Self::Model => "Model",
            Self::Material => "Material",
            Self::Sound => "Sound",
            Self::SoundBank => "Sound bank",
            Self::Level => "Level",
            Self::Ground => "Large ground",
            Self::Script => "Script",
            Self::Animation => "Animation",
            Self::Effect => "Effect",
            Self::Decal => "Decal",
            Self::Mind => "Mind",
            Self::Sequence => "Cutscene",
            Self::Menu => "Menu",
            Self::Texts => "Texts",
            Self::Font => "Font",
            Self::Part => "CAD part",
            Self::Other => "Other",
        }
    }

    pub const fn icon(self) -> Icon {
        match self {
            Self::Picture | Self::ColorTable => Icon::Image,
            Self::Model => Icon::Mesh,
            Self::Material => Icon::Material,
            Self::Sound | Self::SoundBank => Icon::Sound,
            Self::Level => Icon::Grid,
            Self::Ground => Icon::Zone,
            Self::Script => Icon::Script,
            Self::Animation => Icon::Curve,
            Self::Effect => Icon::Sparks,
            Self::Decal => Icon::Image,
            Self::Mind => Icon::Tree,
            Self::Sequence => Icon::Camera,
            Self::Menu => Icon::Select,
            Self::Texts | Self::Font => Icon::Letter,
            Self::Part => Icon::Object,
            Self::Other => Icon::File,
        }
    }

    const fn endings(self) -> &'static [&'static str] {
        match self {
            Self::Picture => &[
                "png", "jpg", "jpeg", "tga", "bmp", "dds", "hdr", "exr", "webp", "ktx2", "tif",
                "tiff", "gif",
            ],
            Self::ColorTable => &["cube"],
            Self::Model => &[
                "glb", "gltf", "fbx", "obj", "stl", "ply", "msh", "usd", "usda", "usdc", "usdz",
            ],
            Self::Material => &["mtl", "mat", "bsmat", "mtlx"],
            Self::Sound => &["wav", "ogg", "flac", "mp3", "opus"],
            Self::SoundBank => &["bsbank"],
            Self::Level => &["bslevel"],
            Self::Ground => &["land"],
            Self::Script => &["luau", "lua"],
            Self::Animation => &["bsanim"],
            Self::Effect => &["bsfx"],
            Self::Decal => &["bsdecal"],
            Self::Mind => &["bsmind"],
            Self::Sequence => &["bsseq"],
            Self::Menu => &["bsui"],
            Self::Texts => &["bswords"],
            Self::Font => &["ttf", "otf", "ttc", "woff2"],
            Self::Part => &["step", "stp", "iges", "igs", "brep"],
            Self::Other => &[],
        }
    }

    /// Finds these files, in the language of [`asset_db::catalog::Query`].
    pub fn query(self) -> String {
        let any = |kinds: &[Self]| {
            let endings = kinds.iter().flat_map(|kind| kind.endings());
            let tests: Vec<String> = endings.map(|ending| format!("ext:{ending}")).collect();
            format!("({})", tests.join(" or "))
        };
        match self {
            Self::Other => format!("-{}", any(&Self::ALL)),
            kind => any(&[kind]),
        }
    }
}

/// How a level uses a file, if it can.
pub fn asset_kind(path: &str) -> Option<AssetKind> {
    let (_, ending) = path.rsplit_once('.')?;
    let fits = |kind: &AssetKind| kind.extensions().contains(&ending);
    AssetKind::ALL.into_iter().find(fits)
}

/// What a dragged file says it is. Slots and the 3D view go by this.
pub fn drag_kind(path: &str) -> &'static str {
    match asset_kind(path) {
        Some(kind) => kind.as_str(),
        None if FileKind::of(path) == FileKind::Level => "level",
        None => "file",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_that_a_level_uses_has_a_name() {
        for kind in AssetKind::ALL {
            for ending in kind.extensions() {
                let found = FileKind::of(&format!("folder.x/a.{ending}"));
                let data = kind == AssetKind::Data;
                assert_eq!(found == FileKind::Other, data, "{ending}");
            }
        }
        assert_eq!(FileKind::of("a/OAK.PNG"), FileKind::Picture);
        assert_eq!(FileKind::of("png"), FileKind::Other);
    }
}
