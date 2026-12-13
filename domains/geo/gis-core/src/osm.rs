//! Minimal zero-dependency OpenStreetMap XML loader (`node`, `way`, `nd`, `tag`).

use std::collections::HashMap;

use crate::proj::{LonLat, vincenty_distance_m};

#[derive(Debug, Clone, PartialEq)]
pub struct OsmNode {
    pub id: u64,
    pub coord: LonLat,
    pub tags: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsmWay {
    pub id: u64,
    pub node_refs: Vec<u64>,
    pub tags: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct OsmDataset {
    pub nodes: Vec<OsmNode>,
    pub ways: Vec<OsmWay>,
    node_index: HashMap<u64, usize>,
    way_index: HashMap<u64, usize>,
}

impl OsmDataset {
    pub fn from_xml(xml: &str) -> Result<Self, String> {
        let mut ds = Self::default();
        let mut cur_node: Option<OsmNode> = None;
        let mut cur_way: Option<OsmWay> = None;

        let mut rest = xml;
        while let Some((_, chunk)) = rest.split_once('<') {
            if chunk.starts_with("!--") {
                rest = chunk.split_once("-->").ok_or("unterminated comment")?.1;
                continue;
            }
            if chunk.starts_with('?') {
                rest = chunk.split_once("?>").ok_or("unterminated instruction")?.1;
                continue;
            }
            let (tag_body, tail) = chunk.split_once('>').ok_or("unterminated XML tag")?;
            if tag_body.contains('<') || tag_body.starts_with('!') {
                return Err("malformed or unsupported XML tag".into());
            }
            rest = tail;
            let self_closing = tag_body.ends_with('/');
            let body = tag_body.trim_end_matches('/').trim();

            if body == "/node" {
                ds.push_node(cur_node.take().ok_or("unexpected </node>")?);
                continue;
            }
            if body == "/way" {
                ds.push_way(cur_way.take().ok_or("unexpected </way>")?);
                continue;
            }
            if body.starts_with('/') {
                continue;
            }

            let name = body.split_whitespace().next().ok_or("empty XML tag")?;
            if !matches!(name, "node" | "way" | "nd" | "tag") {
                continue;
            }
            if matches!(name, "node" | "way") && (cur_node.is_some() || cur_way.is_some()) {
                return Err("nested OSM node or way".into());
            }
            let attrs = attributes(&body[name.len()..])?;
            match name {
                "node" => {
                    let id: u64 = attrs
                        .get("id")
                        .ok_or("node missing id")?
                        .parse()
                        .map_err(|_| "invalid node id")?;
                    if ds.node_index.contains_key(&id) {
                        return Err(format!("duplicate node id {id}"));
                    }
                    let lat: f64 = attrs
                        .get("lat")
                        .ok_or("node missing lat")?
                        .parse()
                        .map_err(|_| "invalid node lat")?;
                    let lon: f64 = attrs
                        .get("lon")
                        .ok_or("node missing lon")?
                        .parse()
                        .map_err(|_| "invalid node lon")?;
                    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                        return Err(format!("node {id} outside WGS84 latitude/longitude range"));
                    }
                    let node = OsmNode {
                        id,
                        coord: LonLat::new(lon, lat),
                        tags: HashMap::new(),
                    };
                    if self_closing {
                        ds.push_node(node);
                    } else {
                        cur_node = Some(node);
                    }
                }
                "way" => {
                    let id: u64 = attrs
                        .get("id")
                        .ok_or("way missing id")?
                        .parse()
                        .map_err(|_| "invalid way id")?;
                    if ds.way_index.contains_key(&id) {
                        return Err(format!("duplicate way id {id}"));
                    }
                    let way = OsmWay {
                        id,
                        node_refs: Vec::new(),
                        tags: HashMap::new(),
                    };
                    if self_closing {
                        ds.push_way(way);
                    } else {
                        cur_way = Some(way);
                    }
                }
                "nd" => {
                    if let Some(way) = cur_way.as_mut() {
                        let r: u64 = attrs
                            .get("ref")
                            .ok_or("nd missing ref")?
                            .parse()
                            .map_err(|_| "invalid nd ref")?;
                        way.node_refs.push(r);
                    }
                }
                "tag" => {
                    let k = attrs.get("k").ok_or("tag missing k")?.to_string();
                    let v = attrs.get("v").ok_or("tag missing v")?.to_string();
                    if let Some(node) = cur_node.as_mut() {
                        node.tags.insert(k, v);
                    } else if let Some(way) = cur_way.as_mut() {
                        way.tags.insert(k, v);
                    }
                }
                _ => {}
            }
        }

        if cur_node.is_some() || cur_way.is_some() {
            return Err("unterminated OSM node or way".into());
        }
        Ok(ds)
    }

    fn push_node(&mut self, node: OsmNode) {
        let idx = self.nodes.len();
        self.node_index.insert(node.id, idx);
        self.nodes.push(node);
    }

    fn push_way(&mut self, way: OsmWay) {
        let idx = self.ways.len();
        self.way_index.insert(way.id, idx);
        self.ways.push(way);
    }

    pub fn node(&self, id: u64) -> Option<&OsmNode> {
        self.node_index.get(&id).map(|&i| &self.nodes[i])
    }

    pub fn way(&self, id: u64) -> Option<&OsmWay> {
        self.way_index.get(&id).map(|&i| &self.ways[i])
    }

    /// Geodesic WGS84 length of a way in meters.
    pub fn way_length_m(&self, way_id: u64) -> Option<f64> {
        let w = self.way(way_id)?;
        if w.node_refs.len() < 2 {
            return Some(0.0);
        }
        let mut total = 0.0;
        for pair in w.node_refs.windows(2) {
            let a = self.node(pair[0])?.coord;
            let b = self.node(pair[1])?.coord;
            total += vincenty_distance_m(a, b);
        }
        Some(total)
    }
}

// Consume complete quoted values. Substring searches can mistake uid or text inside
// another attribute for the feature id.
fn attributes(mut rest: &str) -> Result<HashMap<&str, &str>, String> {
    let mut attrs = HashMap::new();
    while !rest.is_empty() {
        if !rest.starts_with(char::is_whitespace) {
            return Err("missing space before XML attribute".into());
        }
        let (key, value) = rest.split_once('=').ok_or("missing attribute value")?;
        let key = key.trim();
        let value = value.trim_start();
        let Some(quote @ ('"' | '\'')) = value.chars().next() else {
            return Err("unquoted XML attribute".into());
        };
        let (text, tail) = value[1..]
            .split_once(quote)
            .ok_or("unterminated attribute")?;
        if key.is_empty() || key.contains(char::is_whitespace) || attrs.insert(key, text).is_some()
        {
            return Err(format!("invalid or duplicate XML attribute '{key}'"));
        }
        rest = tail;
    }
    Ok(attrs)
}
