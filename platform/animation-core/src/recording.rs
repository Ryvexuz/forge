//! Long and evenly timed movement in little memory.
//!
//! Tracks with a key in every moment, as recordings and most tools have them, are packed by
//! [`clip_pack`] once a figure is loaded: about a tenth of a millimetre from where they were, in a
//! tenth of the memory and less, and faster to read. What moves the figure itself stays exact.

use crate::AnimError;
use crate::clip::{SampledClip, SampledJointTrack, TrackKeys};
use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::Skeleton;
use clip_pack::{Joint, Moments, Packed};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// Metres that the skin may be away from where it was.
const PRECISION: f64 = 0.0001;
/// Metres from a joint in which skin hangs on it at least.
const REACH: f64 = 0.05;
/// So many moments and tracks are worth it.
const MOMENTS: usize = 24;
const TRACKS: usize = 4;
/// Moments are even if none is further from its place than this part of a step. Files have times
/// as single numbers, which are a quarter of a millisecond apart after an hour.
const UNEVEN: f64 = 0.02;
/// Steps in one piece, so that several can be packed at once.
const PIECE: usize = 1800;

/// What tracks of a joint are packed. The others are in the clip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Has {
    place: bool,
    turn: bool,
    size: bool,
}

/// Movement of a skeleton. Skeletons with the same joints can share it.
#[derive(Clone, Debug)]
pub struct Recording {
    /// For each joint in the recording: which one it is in the skeleton, if it has that, and what
    /// the recording knows of it.
    joints: Box<[(Option<usize>, Has)]>,
    /// How many joints the skeleton has.
    all: usize,
    taken: Arc<Taken>,
}

impl PartialEq for Recording {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.taken, &other.taken) && self.joints == other.joints
    }
}

#[derive(Debug)]
struct Taken {
    /// The time of the first moment.
    first: f64,
    /// Seconds from one moment to the next.
    step: f64,
    moments: usize,
    /// Each begins with the moment that the one before ends with.
    pieces: Vec<Packed>,
}

thread_local! {
    static ROOM: RefCell<Vec<Joint<f64>>> = const { RefCell::new(Vec::new()) };
}

fn linear<T>(keys: Option<&TrackKeys<T>>) -> Option<&[(f64, T)]> {
    match keys? {
        TrackKeys::Linear(keys) if keys.len() >= MOMENTS => Some(keys),
        _ => None,
    }
}

/// The time of the first key and the step between two, if they are even.
fn even<T>(keys: &[(f64, T)]) -> Option<(f64, f64)> {
    let first = keys.first()?.0;
    let step = (keys.last()?.0 - first) / (keys.len() - 1) as f64;
    let near =
        |(at, key): (usize, &(f64, T))| (key.0 - (first + step * at as f64)).abs() <= UNEVEN * step;
    (step > 0.0 && step.is_finite() && keys.iter().enumerate().all(near)).then_some((first, step))
}

/// The tracks of a clip that can be packed together.
struct Plan<'a> {
    first: f64,
    step: f64,
    moments: usize,
    /// For each joint of the skeleton.
    places: Vec<Option<&'a [(f64, Vec3)]>>,
    turns: Vec<Option<&'a [(f64, Quat)]>>,
    sizes: Vec<Option<&'a [(f64, Vec3)]>>,
}

impl<'a> Plan<'a> {
    fn new(clip: &'a SampledClip, skeleton: &Skeleton, count: usize) -> Option<Self> {
        if clip.recording.is_some() {
            return None;
        }
        // Only tracks for joints that hang on something: a root carries the figure.
        let tracks = clip.tracks.iter().filter_map(|track| {
            let joint = skeleton
                .joint_index(&track.joint_name)
                .filter(|joint| *joint < count)?;
            skeleton.joints[joint].parent.map(|_| (joint, track))
        });
        let tracks: Vec<(usize, &SampledJointTrack)> = tracks.collect();
        // Most tracks have the same times. Those are the ones.
        let mut kinds: Vec<((usize, f64, f64), usize)> = Vec::new();
        let mut note = |kind: Option<(usize, f64, f64)>| {
            let Some(kind) = kind else { return };
            match kinds.iter_mut().find(|(known, _)| *known == kind) {
                Some((_, number)) => *number += 1,
                None => kinds.push((kind, 1)),
            }
        };
        fn kind<T>(keys: Option<&TrackKeys<T>>) -> Option<(usize, f64, f64)> {
            let keys = linear(keys)?;
            let (first, step) = even(keys)?;
            Some((keys.len(), first, step))
        }
        for (_, track) in &tracks {
            note(kind(track.translation.as_ref()));
            note(kind(track.rotation.as_ref()));
            note(kind(track.scale.as_ref()));
        }
        let (common, number) = kinds.into_iter().max_by_key(|(_, number)| *number)?;
        if number < TRACKS {
            return None;
        }
        let mut plan = Self {
            first: common.1,
            step: common.2,
            moments: common.0,
            places: vec![None; count],
            turns: vec![None; count],
            sizes: vec![None; count],
        };
        let fits = |kind: Option<(usize, f64, f64)>| kind == Some(common);
        for (joint, track) in tracks {
            if fits(kind(track.translation.as_ref())) {
                plan.places[joint] = linear(track.translation.as_ref());
            }
            if fits(kind(track.rotation.as_ref())) {
                plan.turns[joint] = linear(track.rotation.as_ref());
            }
            if fits(kind(track.scale.as_ref())) {
                plan.sizes[joint] = linear(track.scale.as_ref());
            }
        }
        Some(plan)
    }

    fn joints(&self) -> Box<[(Option<usize>, Has)]> {
        let has = |joint: usize| {
            let has = Has {
                place: self.places[joint].is_some(),
                turn: self.turns[joint].is_some(),
                size: self.sizes[joint].is_some(),
            };
            (Some(joint), has)
        };
        (0..self.places.len()).map(has).collect()
    }

    fn pieces(&self) -> usize {
        (self.moments - 1).div_ceil(PIECE).max(1)
    }

    fn piece(&self, piece: usize, frame: &Frame) -> Result<Packed, String> {
        let from = piece * PIECE;
        let to = (from + PIECE).min(self.moments - 1);
        let mut values = Vec::with_capacity((to + 1 - from) * frame.rest.len());
        for moment in from..=to {
            for (joint, rest) in frame.rest.iter().enumerate() {
                let place = self.places[joint].map_or(rest.translation, |keys| keys[moment].1);
                let turn = self.turns[joint].map_or(rest.rotation, |keys| keys[moment].1);
                let size = self.sizes[joint].map_or(rest.scale, |keys| keys[moment].1);
                let q = turn.normalized();
                let all = [
                    place.x, place.y, place.z, q.x, q.y, q.z, q.w, size.x, size.y, size.z,
                ];
                values.push(all.map(|v| v as f32));
            }
        }
        let of = Moments {
            parents: &frame.parents,
            reach: &frame.reach,
            rate: (1.0 / self.step) as f32,
            values: &values,
        };
        Packed::new(of, PRECISION as f32)
    }
}

/// What is the same for all clips of a skeleton.
struct Frame {
    rest: Vec<Transform>,
    parents: Vec<Option<usize>>,
    reach: Vec<f32>,
}

impl Frame {
    fn new(joints: &[crate::skeleton::Joint]) -> Self {
        // How many metres one is in the space of each joint.
        let mut sizes: Vec<f64> = Vec::with_capacity(joints.len());
        // How far the furthest joint is that hangs on it, in metres.
        let mut far = vec![REACH; joints.len()];
        for joint in joints {
            let above = joint.parent.map_or(1.0, |parent| sizes[parent]);
            let long = joint.rest.translation.length() * above;
            if let Some(parent) = joint.parent {
                far[parent] = far[parent].max(long);
            }
            let scale = joint.rest.scale;
            let most = scale.x.abs().max(scale.y.abs()).max(scale.z.abs());
            sizes.push(above * most);
        }
        let own = far.iter().zip(&sizes);
        let reach = own.map(|(far, size)| (far / size.max(1e-6)) as f32);
        Self {
            rest: joints.iter().map(|joint| joint.rest).collect(),
            parents: joints.iter().map(|joint| joint.parent).collect(),
            reach: reach.collect(),
        }
    }
}

impl Recording {
    /// Bytes in memory.
    pub fn size(&self) -> usize {
        self.taken.pieces.iter().map(Packed::size).sum()
    }

    /// Whether it is for a skeleton with so many joints.
    pub(crate) fn fits(&self, joints: usize) -> bool {
        self.all == joints
    }

    /// The same movement for another skeleton, by the names of the joints.
    pub(crate) fn over(&self, from: &Skeleton, to: &Skeleton) -> Self {
        let joint = |(joint, has): &(Option<usize>, Has)| {
            let name = joint
                .and_then(|joint| from.joints.get(joint))
                .map(|joint| &joint.name);
            (name.and_then(|name| to.joint_index(name)), *has)
        };
        Self {
            joints: self.joints.iter().map(joint).collect(),
            all: to.joints.len(),
            taken: self.taken.clone(),
        }
    }

    /// Writes what it knows of a pose at a time of the clip.
    pub(crate) fn sample(&self, time: f64, out: &mut [Transform]) {
        let Taken {
            first,
            step,
            moments,
            pieces,
        } = &*self.taken;
        let at = ((time - first) / step).clamp(0.0, (moments - 1) as f64);
        let piece = ((at / PIECE as f64) as usize).min(pieces.len() - 1);
        let seconds = (at - (piece * PIECE) as f64) * step;
        ROOM.with_borrow_mut(|room| {
            room.resize(self.joints.len(), [0.0; 10]);
            pieces[piece].sample(seconds as f32, room);
            for ((joint, has), values) in self.joints.iter().zip(room.iter()) {
                let Some(out) = joint.and_then(|joint| out.get_mut(joint)) else {
                    continue;
                };
                let [x, y, z, qx, qy, qz, qw, sx, sy, sz] = *values;
                if has.place {
                    out.translation = Vec3::new(x, y, z);
                }
                if has.turn {
                    out.rotation = Quat::new(qx, qy, qz, qw);
                }
                if has.size {
                    out.scale = Vec3::new(sx, sy, sz);
                }
            }
        });
    }
}

/// Packs what can be packed in clips for a skeleton, with half of the processor at most. Only the
/// first `bones` joints count, those that come after them are none.
pub fn pack_clips(
    clips: &mut [SampledClip],
    skeleton: &Skeleton,
    bones: usize,
) -> Result<(), AnimError> {
    let frame = Frame::new(&skeleton.joints[..bones]);
    let plan = |clip| Plan::new(clip, skeleton, bones);
    let plans: Vec<Option<Plan<'_>>> = clips.iter().map(plan).collect();
    let jobs = plans.iter().enumerate().flat_map(|(clip, plan)| {
        let pieces = plan.as_ref().map_or(0, Plan::pieces);
        (0..pieces).map(move |piece| (clip, piece))
    });
    let jobs: Vec<(usize, usize)> = jobs.collect();
    if jobs.is_empty() {
        return Ok(());
    }
    let done: Vec<Mutex<Option<Result<Packed, String>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some((at, (clip, piece))) = {
            let at = next.fetch_add(1, Ordering::Relaxed);
            jobs.get(at).map(|job| (at, *job))
        } {
            let made = plans[clip].as_ref().map(|plan| plan.piece(piece, &frame));
            *done[at].lock().unwrap_or_else(PoisonError::into_inner) = made;
        }
    };
    let half = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    std::thread::scope(|scope| {
        for _ in 1..half.min(jobs.len()) {
            scope.spawn(work);
        }
        work();
    });

    let begin = |plan: &Option<Plan<'_>>| {
        let plan = plan.as_ref()?;
        let taken = Taken {
            first: plan.first,
            step: plan.step,
            moments: plan.moments,
            pieces: Vec::with_capacity(plan.pieces()),
        };
        Some((plan.joints(), taken))
    };
    let mut made: Vec<_> = plans.iter().map(begin).collect();
    drop(plans);
    for ((clip, _), done) in jobs.iter().zip(done) {
        let piece = done.into_inner().unwrap_or_else(PoisonError::into_inner);
        let piece = piece.unwrap_or_else(|| Err("it was not packed".to_owned()));
        let piece = piece.map_err(|why| {
            AnimError::InvalidInput(format!("clip '{}': {why}", clips[*clip].name))
        })?;
        if let Some((_, taken)) = &mut made[*clip] {
            taken.pieces.push(piece);
        }
    }
    for (clip, recording) in clips.iter_mut().zip(made) {
        let Some((joints, taken)) = recording else {
            continue;
        };
        clip.tracks.retain_mut(|track| {
            let joint = skeleton.joint_index(&track.joint_name);
            if let Some((_, has)) = joint.and_then(|joint| joints.get(joint)) {
                track.translation.take_if(|_| has.place);
                track.rotation.take_if(|_| has.turn);
                track.scale.take_if(|_| has.size);
            }
            track.translation.is_some() || track.rotation.is_some() || track.scale.is_some()
        });
        clip.recording = Some(Recording {
            joints,
            all: skeleton.joints.len(),
            taken: Arc::new(taken),
        });
    }
    Ok(())
}
