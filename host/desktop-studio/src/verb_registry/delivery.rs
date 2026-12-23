//! Registry entry owned by the media delivery handler.

use super::{Destination, Value, VerbArea, VerbSpec, WriteOutput, verb};

pub(super) const MEDIA_DELIVER: VerbSpec = verb(
    "media_deliver",
    "media_deliver <out.mp4|out.mov> [start_frame end_frame]",
    &[Destination, Value],
    "Render the media timeline to a delivery file",
    VerbArea::Media,
    WriteOutput,
);
