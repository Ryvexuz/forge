//! What a tyre, a foot or a sledge leaves behind: a band that grows along its way.
//!
//! A track is made of pieces, each of which goes on its own once it is old enough. A piece only
//! grows at its end, so that a renderer needs to take in no more than what is new. The pieces
//! meet where the picture starts again, so nobody sees where one ends.

use foundation::vec::Vec3;

use crate::DecalDef;

/// Points of a piece after which another one follows.
const LONG: usize = 64;
/// Metres between two points on a straight way.
const APART: f32 = 0.3;
/// Whatever goes further at once has been put somewhere else.
const JUMP: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackPoint {
    pub at: Vec3,
    pub normal: Vec3,
    pub width: f32,
    pub opacity: f32,
}

/// A stretch of a track that comes and goes as one.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// Its place in the track, which stays when those before it are gone.
    pub number: u32,
    /// All but the last stay as they are.
    pub points: Vec<TrackPoint>,
    /// Metres from its first point to the last but one.
    length: f32,
    /// Seconds on the clock of the caller at which it stopped growing.
    pub done: Option<f64>,
}

impl Piece {
    fn new(number: u32, first: TrackPoint) -> Self {
        Self {
            number,
            points: vec![first],
            length: 0.0,
            done: None,
        }
    }

    /// What is left of it, from 1 to 0. None once it is gone.
    pub fn opacity(&self, def: &DecalDef, now: f64) -> Option<f32> {
        match self.done {
            Some(done) if def.seconds > 0.0 => {
                crate::left(now - done - f64::from(def.seconds), def.fade)
            }
            _ => Some(1.0),
        }
    }
}

/// A track that something is still leaving behind, or has left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub pieces: Vec<Piece>,
    /// How many pieces there have been.
    count: u32,
    finished: bool,
}

impl Track {
    /// Goes on to a point. Its ends are soft: the first point and the last cannot be seen.
    pub fn extend(&mut self, def: &DecalDef, point: TrackPoint, now: f64) {
        if self.finished {
            return;
        }
        let gone = |piece: &Piece| {
            let last = piece.points.last().map_or(point.at, |last| last.at);
            (point.at - last).length() > JUMP
        };
        if self.pieces.last().is_some_and(gone) {
            self.close(now);
        }
        let growing = self.pieces.last_mut().filter(|piece| piece.done.is_none());
        let Some(piece) = growing else {
            let unseen = TrackPoint {
                opacity: 0.0,
                ..point
            };
            self.pieces.push(Piece::new(self.count, unseen));
            self.count += 1;
            return;
        };
        // The last point follows until it is far enough from the one before.
        let count = piece.points.len();
        if count == 1 {
            piece.points.push(point);
            return;
        }
        let (before, last) = (piece.points[count - 2], piece.points[count - 1]);
        let step = (last.at - before.at).length();
        if !(step >= APART.min(last.width) || bends(before.at, last.at, point.at)) {
            piece.points[count - 1] = point;
            return;
        }
        if count >= LONG {
            // The next place where the picture starts again.
            let end = piece.length + step;
            let left = ((end / def.repeat).ceil() * def.repeat - end).max(0.0);
            let way = (point.at - last.at).length();
            if left <= way {
                let cut = between(last, point, if way > 0.0 { left / way } else { 0.0 });
                piece.points.push(cut);
                piece.done = Some(now);
                let mut next = Piece::new(self.count, cut);
                self.count += 1;
                next.points.push(point);
                self.pieces.push(next);
                return;
            }
        }
        piece.length += step;
        piece.points.push(point);
    }

    /// Ends it. What comes later is not part of it.
    pub fn finish(&mut self, now: f64) {
        self.close(now);
        self.finished = true;
    }

    fn close(&mut self, now: f64) {
        if let Some(piece) = self.pieces.last_mut().filter(|piece| piece.done.is_none()) {
            piece.done = Some(now);
            if let Some(last) = piece.points.last_mut() {
                last.opacity = 0.0;
            }
        }
    }

    /// Drops what is gone. False once nothing is left and nothing can follow.
    pub fn age(&mut self, def: &DecalDef, now: f64) -> bool {
        self.pieces
            .retain(|piece| piece.opacity(def, now).is_some());
        !(self.finished && self.pieces.is_empty())
    }
}

/// Whether the way from `a` over `b` to `c` turns by more than 4 degrees.
fn bends(a: Vec3, b: Vec3, c: Vec3) -> bool {
    let (one, two) = (b - a, c - b);
    let lengths = one.length() * two.length();
    // Too close together to tell.
    lengths > 0.0025 && one.dot(two) < lengths * 0.9976
}

fn between(a: TrackPoint, b: TrackPoint, share: f32) -> TrackPoint {
    let mix = |a: f32, b: f32| a + (b - a) * share;
    TrackPoint {
        at: a.at + (b.at - a.at) * share,
        normal: (a.normal + (b.normal - a.normal) * share)
            .try_normalize(1e-6)
            .unwrap_or(b.normal),
        width: mix(a.width, b.width),
        opacity: mix(a.opacity, b.opacity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(at: Vec3) -> TrackPoint {
        TrackPoint {
            at,
            normal: Vec3::Y,
            width: 0.2,
            opacity: 0.8,
        }
    }

    fn length(piece: &Piece) -> f32 {
        let steps = piece.points.windows(2);
        steps.map(|pair| (pair[1].at - pair[0].at).length()).sum()
    }

    #[test]
    fn a_long_way_gets_pieces_that_meet_where_the_picture_starts() {
        let def = DecalDef {
            repeat: 0.7,
            seconds: 1.0,
            fade: 1.0,
            ..DecalDef::default()
        };
        let mut track = Track::default();
        for n in 0..4000 {
            let before = track.clone();
            let now = f64::from(n) / 60.0;
            track.extend(&def, point(Vec3::X * (n as f32 * 0.05)), now);
            // Nothing changes but the last point.
            for (old, new) in before.pieces.iter().zip(&track.pieces) {
                let kept = old.points.len() - 1;
                assert_eq!(old.points[..kept], new.points[..kept]);
            }
        }
        track.finish(4000.0 / 60.0);
        let pieces = &track.pieces;
        assert!((10..20).contains(&pieces.len()), "{}", pieces.len());
        for pair in pieces.windows(2) {
            assert_eq!(pair[0].number + 1, pair[1].number);
            assert_eq!(pair[0].points.last(), pair[1].points.first());
            let pictures = length(&pair[0]) / def.repeat;
            assert!((pictures - pictures.round()).abs() < 0.01, "{pictures}");
        }
        let all: f32 = pieces.iter().map(length).sum();
        assert!((all - 3999.0 * 0.05).abs() < 0.05, "{all}");
        assert_eq!(pieces[0].points[0].opacity, 0.0);
        assert_eq!(pieces.last().unwrap().points.last().unwrap().opacity, 0.0);
        assert_eq!(pieces[1].points[0].opacity, 0.8);

        let count = pieces.len();
        assert!(track.age(&def, 4000.0 / 60.0));
        assert!(track.pieces.len() < count);
        assert!(!track.age(&def, 4000.0 / 60.0 + 2.1));
    }

    #[test]
    fn bends_get_more_points_than_straight_ways() {
        let def = DecalDef::default();
        let wide = |at| TrackPoint {
            width: 1.0,
            ..point(at)
        };
        let [mut straight, mut round] = [Track::default(), Track::default()];
        for n in 0..=100 {
            let way = n as f32 * 0.06;
            straight.extend(&def, wide(Vec3::X * way), 0.0);
            round.extend(&def, wide(Vec3::new(way.sin(), 0.0, way.cos())), 0.0);
        }
        let count = |track: &Track| track.pieces.iter().map(|p| p.points.len()).sum::<usize>();
        assert!(count(&straight) < 25, "{}", count(&straight));
        assert!(count(&round) > count(&straight), "{}", count(&round));
    }

    #[test]
    fn a_jump_leaves_a_gap() {
        let def = DecalDef::default();
        let mut track = Track::default();
        for x in [0.0, 0.5, 1.0, 50.0, 50.5, 51.0] {
            track.extend(&def, point(Vec3::X * x), 0.0);
        }
        track.finish(1.0);
        track.extend(&def, point(Vec3::X * 51.5), 1.0);
        let [first, second] = &track.pieces[..] else {
            panic!("{track:?}");
        };
        assert_eq!((length(first), length(second)), (1.0, 1.0));
        assert_eq!(first.points.last().unwrap().opacity, 0.0);
    }
}
