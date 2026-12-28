//! Writes GLB files.
use std::path::Path;

use serde_json::{Map, Value, json};

/// What an accessor has for each of its elements.
#[derive(Clone, Copy)]
pub enum Of {
    One = 1,
    Two = 2,
    Three = 3,
    Four = 4,
    Matrix = 16,
}

impl Of {
    fn name(self) -> &'static str {
        match self {
            Self::One => "SCALAR",
            Self::Two => "VEC2",
            Self::Three => "VEC3",
            Self::Four => "VEC4",
            Self::Matrix => "MAT4",
        }
    }
}

/// A file that grows.
#[derive(Default)]
pub struct File {
    lists: Map<String, Value>,
    bin: Vec<u8>,
}

impl File {
    /// One that has something already.
    pub fn of(lists: Map<String, Value>, bin: Vec<u8>) -> Self {
        Self { lists, bin }
    }

    /// Adds something to one of the lists of the file, and says where it is.
    pub fn push(&mut self, list: &str, value: Value) -> usize {
        let list = self.lists.entry(list).or_insert_with(|| json!([]));
        let list = list.as_array_mut().expect("all of them are lists");
        list.push(value);
        list.len() - 1
    }

    /// What is in one of the lists so far.
    pub fn list(&mut self, name: &str) -> &mut [Value] {
        let list = self.lists.get_mut(name).and_then(Value::as_array_mut);
        list.map_or(&mut [], |list| &mut list[..])
    }

    pub fn count(&self, list: &str) -> usize {
        self.lists
            .get(list)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    }

    /// Some bytes, in a view of their own.
    pub fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let mut view =
            json!({"buffer": 0, "byteOffset": self.bin.len(), "byteLength": bytes.len()});
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        self.bin.extend_from_slice(bytes);
        self.push("bufferViews", view)
    }

    /// Numbers for corners, or for movements when `corners` is not set.
    pub fn floats(&mut self, values: &[f32], of: Of, corners: bool) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, corners.then_some(34962));
        let wide = of as usize;
        let mut accessor = json!({"bufferView": view, "componentType": 5126, "count": values.len() / wide,
            "type": of.name()});
        // Places and times have to say how far they reach.
        if matches!(of, Of::One | Of::Three) && !values.is_empty() {
            let (mut low, mut high) = (vec![f32::MAX; wide], vec![f32::MIN; wide]);
            for element in values.chunks(wide) {
                for (k, v) in element.iter().enumerate() {
                    low[k] = low[k].min(*v);
                    high[k] = high[k].max(*v);
                }
            }
            accessor["min"] = json!(low);
            accessor["max"] = json!(high);
        }
        self.push("accessors", accessor)
    }

    pub fn indices(&mut self, values: &[u32]) -> usize {
        let small = values.iter().all(|v| *v < 65535);
        let bytes: Vec<u8> = if small {
            values
                .iter()
                .flat_map(|v| (*v as u16).to_le_bytes())
                .collect()
        } else {
            values.iter().flat_map(|v| v.to_le_bytes()).collect()
        };
        let view = self.view(&bytes, Some(34963));
        let kind = if small { 5123 } else { 5125 };
        self.push("accessors", json!({"bufferView": view, "componentType": kind, "count": values.len(), "type": "SCALAR"}))
    }

    /// Four numbers from 0 to 1, or four places in a list, for each corner.
    pub fn fours(&mut self, values: &[[u16; 4]], share: bool) -> usize {
        let bytes: Vec<u8> = values
            .as_flattened()
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let view = self.view(&bytes, Some(34962));
        self.push(
            "accessors",
            json!({"bufferView": view, "componentType": 5123, "normalized": share,
            "count": values.len(), "type": "VEC4"}),
        )
    }

    /// Everything in one piece.
    pub fn finish(mut self, from: &Path) -> Result<Vec<u8>, String> {
        let name = from
            .file_name()
            .and_then(|it| it.to_str())
            .unwrap_or_default();
        let used: std::collections::BTreeSet<String> =
            (self.lists.get("materials").and_then(Value::as_array))
                .into_iter()
                .flatten()
                .filter_map(|it| it.get("extensions")?.as_object())
                .flat_map(|it| it.keys().cloned())
                .collect();
        self.lists.insert(
            "asset".to_owned(),
            json!({"version": "2.0", "generator": format!("Broadsword, from {name}")}),
        );
        self.lists.insert("scene".to_owned(), json!(0));
        if !used.is_empty() {
            self.lists.insert("extensionsUsed".to_owned(), json!(used));
        }
        self.write()
    }

    /// The file with what it has and nothing more. Its first buffer is what was added.
    pub fn write(mut self) -> Result<Vec<u8>, String> {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let own = json!({"byteLength": self.bin.len()});
        match self.lists.get_mut("buffers").and_then(Value::as_array_mut) {
            Some(buffers) if !buffers.is_empty() => buffers[0] = own,
            _ => {
                self.lists.insert("buffers".to_owned(), json!([own]));
            }
        }
        let mut text = Value::Object(self.lists).to_string().into_bytes();
        text.resize(text.len().next_multiple_of(4), b' ');
        let whole = 12 + 8 + text.len() + 8 + self.bin.len();
        let size = |bytes: usize| {
            u32::try_from(bytes).map_err(|_| "the model is larger than 4 GB".to_owned())
        };
        let mut out = Vec::with_capacity(whole);
        out.extend_from_slice(b"glTF");
        for number in [2, size(whole)?, size(text.len())?] {
            out.extend_from_slice(&number.to_le_bytes());
        }
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&text);
        out.extend_from_slice(&size(self.bin.len())?.to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&self.bin);
        Ok(out)
    }
}
