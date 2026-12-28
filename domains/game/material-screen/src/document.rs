//! Materials as files that are open in an editor.

use asset_db::catalog::resolve_uri;
use materials::{MaterialDef, MaterialFile};
use studio_ui::document::Format;

pub struct MaterialFormat;

pub type Document = studio_ui::document::Document<MaterialFormat>;

impl Format for MaterialFormat {
    type Content = MaterialFile;
    type Error = String;

    fn read(text: &str) -> Result<MaterialFile, String> {
        MaterialFile::from_json(text)
    }

    fn write(material: &MaterialFile) -> Result<String, String> {
        material.to_json()
    }

    fn check(material: &MaterialFile) -> Result<(), String> {
        match material {
            MaterialFile::Nodes(def) => def.check(),
            MaterialFile::Instance(_) => Ok(()),
        }
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        MaterialFile::describe()
    }
}

/// A change of the nodes, for [`Document::edit`] and the like.
pub fn nodes(
    change: impl FnOnce(&mut MaterialDef) -> Result<(), String>,
) -> impl FnOnce(&mut MaterialFile) -> Result<(), String> {
    |material| match material {
        MaterialFile::Nodes(def) => change(def),
        MaterialFile::Instance(_) => Err("an instance has no nodes of its own".to_owned()),
    }
}

pub fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The same material with every file from the project folder instead of from its own.
pub fn placed(mut material: MaterialFile, path: &str) -> Result<MaterialFile, String> {
    let folder = folder_of(path);
    material.files_mut(&mut |_, file| {
        *file = resolve_uri(folder, file)
            .ok_or_else(|| format!("`{file}` points outside the project"))?;
        Ok(())
    })?;
    Ok(material)
}
