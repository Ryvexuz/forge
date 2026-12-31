//! Lengths and times that the whole engine agrees on, in metres and seconds. They are those of
//! Box3D, which was tuned with them; change one only with the benchmark's judgement before and
//! after.

/// No length, speed, frequency or anything else that comes in may be larger than this, or two of them multiplied
/// and squared are more than a number can hold. At so many metres places are a metre apart.
pub const MOST_GIVEN: f32 = 1e7;
/// The same for forces, pushes and twists, and how light and heavy a body can be, in kilograms.
pub const MOST_FORCE: f32 = 1e25;
pub const MASSES: [f32; 2] = [1e-15, 1e15];
/// How long a step can be, in seconds.
pub const STEPS: [f32; 2] = [1e-6, 1e3];
/// Overlap that is left alone.
pub const SLOP: f32 = 0.005;
/// Contacts exist from this far apart, so that nothing arrives unseen between two steps.
pub const SPECULATIVE: f32 = 4.0 * SLOP;
/// How far above a surface of triangles things rest, which hides the edges between them. Without any
/// boxes trip over them. With 5 mm coins and cups were seen to float, and small things on waves came to rest
/// no sooner.
pub const SURFACE_REST: f32 = 0.05 * SLOP;
/// A contact is not worked out anew while its bodies moved less than this against each other…
pub const RECYCLE_DISTANCE: f32 = 10.0 * SLOP;
/// …or than this if both are slow, as only the points that it has are followed. What creeps on for
/// centimetres would lie down without knowing how deep it is in something, and never get out.
pub const RECYCLE_SLOW: f32 = 2.0 * SLOP;
/// …and turned less than 10°: the square of the cosine of half of it.
pub const RECYCLE_TURN: f32 = 0.992_403_9;
/// Most that boxes in the tree are larger than what is in them.
pub const BOX_MARGIN: f32 = 0.05;
/// The same as a part of the size of the shape. The smaller of the two counts.
pub const BOX_MARGIN_PART: f32 = 0.125;
/// Most turning in one substep, in radians, other than about an axle: a whole turn in four of them.
/// Contacts are followed through a step as if points moved straight on in each.
pub const MOST_TURN: f32 = 0.5 * std::f32::consts::PI;
/// What turns by more than this in a substep is not pushed as if it still lay as it did when the step
/// began: that would give long things energy from nowhere.
pub const FAR_TURN: f32 = 0.05;
/// The same for what pushes a thing in a heap. There pushes have to add up from one substep to the next, or
/// whatever is below gets squeezed. Sticks that spin faster would gain energy even there.
pub const FAR_TURN_IN_HEAP: f32 = 0.15;
/// What touches so many things is held by them, and what falls on it falls on a heap.
pub const HEAP: usize = 3;
/// What rolls by more than this in a step has the arms of its contacts worked out anew in each
/// substep. How fast its ends come down depends on where its axle points times how fast it rolls, and
/// what steers by where that pointed half a turn ago steers the wrong way: thin barrels began to
/// wobble from three radians in a step.
pub const ROLL_TURN: f32 = 1.0;
/// Fastest spin about an axle, in radians per second: that of a grain rolling at [`MOST_SPEED`].
/// Beyond it numbers no longer tell how far it turned.
pub const MOST_SPIN: f32 = 1e5;
/// A hull that is nearly round counts as round if it turns by more than this in a step: at sixteen
/// sides by one of them.
pub const SIDES_BLUR: f32 = 0.4;
/// Something is swept in several parts if it turns by more than this in a step.
pub const SWEEP_TURN: f32 = 0.25 * std::f32::consts::PI;
/// Fastest that anything moves unless a world says otherwise, in metres per second.
pub const MOST_SPEED: f32 = 400.0;
/// What hangs on a carried body that starts or stops faster than this in one step, in metres and radians per
/// second, takes part in that: nobody goes so suddenly, it was put there.
pub const JUMP_SPEED: f32 = 20.0;
pub const JUMP_SPIN: f32 = 20.0;
/// Fastest that a joint pulls its ends together where they are apart, in metres per second, and most that
/// it turns one of the two by that in a substep, in radians. See `joint::Common::ease`.
pub const CLOSING_SPEED: f32 = 15.0;
pub const CLOSING_TURN: f32 = 0.1;
/// Joints of what was put somewhere are closed by moving if they are open further than this, or a tenth
/// of what hangs on them.
pub const JUMP_WAY: f32 = 0.1;
/// How often the solver goes once more over the points of two loose bodies that met hard, to and fro. After
/// one pass the first points have pushed too much: two cars that met a little askew turned by 0.22 or 0.43
/// radians per second, by which corner was listed first, where 0.33 is right. After eight more both are
/// within a thirtieth of that. What gives way to nothing needs none: there the points push alike.
pub const PASSES: usize = 8;
/// Slower impacts than this do not bounce. Heaps of bouncy things come to rest as soon with 0 as with 1 m/s,
/// so it only keeps numbers that are too small to see from being worked on.
pub const BOUNCE_SPEED: f32 = 0.01;
/// Slow is what moves less than so many times the speed below which it sleeps. With less, pushing apart
/// what was found to be deep would make it fast again, it would sink back unseen, and so on: of
/// 192 heaps eight took more than ten seconds to rest, instead of one.
pub const SLOW: f32 = 8.0;
/// What rests while others of its heap move gets up once a contact pushes it this much differently from
/// when it lay down: as a part of what would give it the speed below which it sleeps.
pub const REST_LOAD: f32 = 0.5;
/// How many contacts away from what is hit or pushed others get up in the same step.
pub const REST_REACH: usize = 8;
/// What reaches no farther than this from its centre is held as firmly as the substeps can follow. Gravity
/// presses a contact in by the same length whatever lies on it, and a tower of ten dice that are pressed
/// into each other by a tenth of their size bends and falls like a column that is too thin.
pub const SMALL: f32 = 0.05;
/// Two edges count as parallel below this part of their lengths' product.
pub const PARALLEL_EDGES: f32 = 0.005;
/// Points between two shapes that touch face to face.
pub const POINTS: usize = 4;
/// Faces of a surface that one body can rest on at once; the least useful go first.
pub const MOST_MANIFOLDS: usize = 8;
/// Corners, faces and edges that a hull may have, so that their indices fit into a byte.
pub const MOST_HULL: usize = 128;
/// Edges of a large hull, so that the numbers of its corners and faces fit into two bytes.
pub const MOST_LARGE: usize = 65_535;
/// Colours of the constraint graph. The last one takes what fits in no other and is solved by one
/// thread.
pub const COLOURS: usize = 24;
/// What a joint carries in a substep would never make one of the two this fast, in metres or radians per second:
/// a link of one kilogram that carries a hundred tons is at 4000.
pub const MOST_CARRIED: f32 = 1e5;
/// A joint whose ends were put apart has so many seconds to close them gently.
pub const CLOSING_TIME: f32 = 2.0;
/// A light link between heavy bodies whirls like a skipping rope if it hangs by balls alone, and faster than the
/// substeps can follow. It turns at most so far in a step, in radians. Box3D holds everything to that.
/// Heavy is what weighs so many times as much as the link.
pub const LINK_RATIO: f32 = 4.0;
pub const LINK_TURN: f32 = 0.25 * std::f32::consts::PI;
