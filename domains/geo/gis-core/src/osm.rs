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

        for raw_tag in xml.split('<') {
            let chunk = raw_tag.trim();
            if chunk.is_empty() || chunk.starts_with('?') || chunk.starts_with('!') {
                continue;
            }
            let Some((tag_body, _rest)) = chunk.split_once('>') else {
                continue;
            };
            let self_closing = tag_body.ends_with('/');
            let body = tag_body.trim_end_matches('/').trim();

            if body == "/node" {
                if let Some(n) = cur_node.take() {
                    ds.push_node(n);
                }
                continue;
            }
            if body == "/way" {
                if let Some(w) = cur_way.take() {
                    ds.push_way(w);
                }
                continue;
            }
            if body.starts_with('/') {
                continue;
            }

            let name = body.split_whitespace().next().unwrap_or("");
            match name {
                "node" => {
                    let id: u64 = attr(body, "id")
                        .ok_or("node missing id")?
                        .parse()
                        .map_err(|_| "invalid node id")?;
                    let lat: f64 = attr(body, "lat")
                        .ok_or("node missing lat")?
                        .parse()
                        .map_err(|_| "invalid node lat")?;
                    let lon: f64 = attr(body, "lon")
                        .ok_or("node missing lon")?
                        .parse()
                        .map_err(|_| "invalid node lon")?;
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
                    let id: u64 = attr(body, "id")
                        .ok_or("way missing id")?
                        .parse()
                        .map_err(|_| "invalid way id")?;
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
                        let r: u64 = attr(body, "ref")
                            .ok_or("nd missing ref")?
                            .parse()
                            .map_err(|_| "invalid nd ref")?;
                        way.node_refs.push(r);
                    }
                }
                "tag" => {
                    let k = attr(body, "k").unwrap_or_default();
                    let v = attr(body, "v").unwrap_or_default();
                    if let Some(node) = cur_node.as_mut() {
                        node.tags.insert(k, v);
                    } else if let Some(way) = cur_way.as_mut() {
                        way.tags.insert(k, v);
                    }
                }
                _ => {}
            }
        }

        if let Some(n) = cur_node.take() {
            ds.push_node(n);
        }
        if let Some(w) = cur_way.take() {
            ds.push_way(w);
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

fn attr(body: &str, key: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{key}={quote}");
        if let Some(pos) = body.find(&needle) {
            let rest = &body[pos + needle.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}
