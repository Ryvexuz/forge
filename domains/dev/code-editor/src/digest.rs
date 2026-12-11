use crate::error::EditorError;
use std::path::Path;

pub use foundation::sha256::{
    Sha256Hasher as Sha256, bytes_to_hex as to_hex, sha256 as sha256_bytes, sha256_hex,
    sha256_reader,
};

pub fn sha256_file(path: &Path) -> Result<String, EditorError> {
    let mut file = std::fs::File::open(path)?;
    let (_, hex) = sha256_reader(&mut file)?;
    Ok(hex)
}
