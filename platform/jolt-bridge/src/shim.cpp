// The C interface to Jolt that `lib.rs` uses, and no more than it uses.
//
// Layout of every struct here is repeated in `lib.rs`.

#include <Jolt/Jolt.h>

#include <Jolt/Core/Factory.h>
#include <Jolt/Core/JobSystemSingleThreaded.h>
#include <Jolt/Core/JobSystemThreadPool.h>
#include <Jolt/Core/TempAllocator.h>
#include <Jolt/Physics/Body/BodyCreationSettings.h>
#include <Jolt/Physics/Body/BodyLock.h>
#include <Jolt/Physics/Collision/BroadPhase/BroadPhaseQuery.h>
#include <Jolt/Physics/Collision/CastResult.h>
#include <Jolt/Physics/Collision/CollisionCollectorImpl.h>
#include <Jolt/Physics/Collision/ContactListener.h>
#include <Jolt/Physics/Collision/EstimateCollisionResponse.h>
#include <Jolt/Physics/Collision/NarrowPhaseQuery.h>
#include <Jolt/Physics/Collision/RayCast.h>
#include <Jolt/Physics/Collision/Shape/BoxShape.h>
#include <Jolt/Physics/Collision/Shape/CapsuleShape.h>
#include <Jolt/Physics/Collision/Shape/ConvexHullShape.h>
#include <Jolt/Physics/Collision/Shape/CylinderShape.h>
#include <Jolt/Physics/Collision/Shape/MeshShape.h>
#include <Jolt/Physics/Collision/Shape/OffsetCenterOfMassShape.h>
#include <Jolt/Physics/Collision/Shape/RotatedTranslatedShape.h>
#include <Jolt/Physics/Collision/Shape/SphereShape.h>
#include <Jolt/Physics/Collision/Shape/StaticCompoundShape.h>
#include <Jolt/Physics/Collision/ShapeCast.h>
#include <Jolt/Physics/Constraints/DistanceConstraint.h>
#include <Jolt/Physics/Constraints/FixedConstraint.h>
#include <Jolt/Physics/Constraints/HingeConstraint.h>
#include <Jolt/Physics/Constraints/SliderConstraint.h>
#include <Jolt/Physics/Constraints/SwingTwistConstraint.h>
#include <Jolt/Physics/PhysicsSettings.h>
#include <Jolt/Physics/PhysicsSystem.h>
#include <Jolt/RegisterTypes.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <map>
#include <mutex>
#include <unordered_map>
#include <vector>

JPH_SUPPRESS_WARNINGS

using namespace JPH;

namespace {

// An object layer is the caller's layer (0 to 31) and what kind of body it is.
constexpr ObjectLayer LAYER = 31;
constexpr ObjectLayer MOVING = 32;
constexpr ObjectLayer SENSOR = 64;
constexpr ObjectLayer GROUND = 128;

struct PairFilter final : ObjectLayerPairFilter {
    uint32_t rows[32];
    bool ShouldCollide(ObjectLayer a, ObjectLayer b) const override {
        if ((a | b) & SENSOR || !((a | b) & MOVING)) return false;
        return (rows[a & LAYER] >> (b & LAYER) & 1) && (rows[b & LAYER] >> (a & LAYER) & 1);
    }
};

// Two trees, so that what never moves is not rebuilt with what does.
struct BroadLayers final : BroadPhaseLayerInterface {
    uint GetNumBroadPhaseLayers() const override { return 2; }
    BroadPhaseLayer GetBroadPhaseLayer(ObjectLayer layer) const override {
        return BroadPhaseLayer(uint8((layer & MOVING) ? 1 : 0));
    }
#if defined(JPH_EXTERNAL_PROFILE) || defined(JPH_PROFILE_ENABLED)
    const char *GetBroadPhaseLayerName(BroadPhaseLayer) const override { return "layer"; }
#endif
};

struct BroadFilter final : ObjectVsBroadPhaseLayerFilter {
    bool ShouldCollide(ObjectLayer a, BroadPhaseLayer b) const override {
        if (a & SENSOR) return false;
        return (a & MOVING) || b.GetValue() == 1;
    }
};

constexpr uint32_t WORLD = 0xffffffff;
enum : uint32_t { FIXED, SWING_TWIST, HINGE, SLIDER, DISTANCE };

// Two bodies and the frame of the joint in each, from their centres of mass.
struct JointDesc {
    uint32_t kind;
    uint32_t a, b;
    float point_a[3], axis_a[3], normal_a[3];
    float point_b[3], axis_b[3], normal_b[3];
    float low, high;
    float swing;
    float frequency, damping;
};

struct Contact {
    uint64_t a, b;
    uint32_t sub_a, sub_b;
    float point[3];
    float normal[3];  // from a towards b
    float depth;
    float impulse;
    uint32_t added;
};

// Friction and bounce that differ over the top of a body: points from edge to edge along x and z,
// row by row, mixed between them.
struct Cover {
    float middle[2], size[2];
    uint32_t columns, rows;
    std::vector<float> friction, bounce;

    float at(const std::vector<float> &of, float x, float z) const {
        uint32_t cell[2];
        float part[2];
        const float where[2] = {x, z};
        const uint32_t sides[2] = {columns, rows};
        for (int axis : {0, 1}) {
            const float cells = float(sides[axis] - 1);
            const float along = std::clamp(((where[axis] - middle[axis]) / size[axis] + 0.5f) * cells, 0.0f, cells);
            cell[axis] = std::min(uint32_t(along), sides[axis] - 2);
            part[axis] = along - float(cell[axis]);
        }
        const auto row = [&](uint32_t j) {
            const uint32_t first = j * columns + cell[0];
            return of[first] + (of[first + 1] - of[first]) * part[0];
        };
        return row(cell[1]) + (row(cell[1] + 1) - row(cell[1])) * part[1];
    }
};

struct Listener final : ContactListener {
    // By body. Changed only between steps.
    std::unordered_map<uint32_t, Cover> covers;

    // What a contact with a covered body is like where they touch.
    void cover(const Body &ground, const Body &other, const ContactManifold &manifold, bool first,
               ContactSettings &settings) const {
        const auto found = covers.find(ground.GetID().GetIndexAndSequenceNumber());
        if (found == covers.end()) return;
        const auto &points = first ? manifold.mRelativeContactPointsOn1 : manifold.mRelativeContactPointsOn2;
        if (points.empty()) return;
        Vec3 middle = Vec3::sZero();
        for (Vec3 point : points) middle += point;
        const RVec3 at = manifold.mBaseOffset + middle / float(points.size());
        const Cover &c = found->second;
        const float x = float(at.GetX()), z = float(at.GetZ());
        // Mixed with the other body's as between any two bodies.
        settings.mCombinedFriction = 0.5f * (c.at(c.friction, x, z) + other.GetFriction());
        settings.mCombinedRestitution = 0.5f * (c.at(c.bounce, x, z) + other.GetRestitution());
    }

    // Pairs of bodies that pass through each other, counted. Changed only between steps.
    std::map<uint64_t, uint32_t> ignored;
    static uint64_t key(const BodyID &a, const BodyID &b) {
        const uint32_t x = a.GetIndexAndSequenceNumber(), y = b.GetIndexAndSequenceNumber();
        return uint64_t(std::min(x, y)) << 32 | std::max(x, y);
    }
    ValidateResult OnContactValidate(const Body &one, const Body &two, RVec3Arg, const CollideShapeResult &) override {
        return ignored.count(key(one.GetID(), two.GetID())) ? ValidateResult::RejectAllContactsForThisBodyPair
                                                            : ValidateResult::AcceptAllContactsForThisBodyPair;
    }

    std::vector<Contact> found;
    std::atomic<uint32_t> count{0};
    uint32_t iterations = 10;

    // Whether this is a push from the border of a ground tile on what is past that border. The
    // tile next to it holds it there, and Jolt only smooths over edges within one body: a ball
    // would hop at each one.
    static bool seam(const Body &ground, const Body &other, const ContactManifold &manifold, bool first) {
        const auto &points = first ? manifold.mRelativeContactPointsOn1 : manifold.mRelativeContactPointsOn2;
        if (points.empty()) return false;
        const RVec3 at = manifold.mBaseOffset + points[0];
        const Vec3 face = ground.GetWorldSpaceSurfaceNormal(first ? manifold.mSubShapeID1 : manifold.mSubShapeID2, at);
        const Vec3 push = first ? manifold.mWorldSpaceNormal : -manifold.mWorldSpaceNormal;
        if (push.Dot(face) > 0.9994f) return false;  // flat on a triangle
        const AABox &bounds = ground.GetWorldSpaceBounds();
        const RVec3 middle = other.GetCenterOfMassPosition();
        for (int axis : {0, 2}) {
            for (bool far : {false, true}) {
                const float border = far ? bounds.mMax[axis] : bounds.mMin[axis];
                const float beyond = (float(middle[axis]) - border) * (far ? 1.0f : -1.0f);
                if (beyond <= 0.0f) continue;
                bool all = true;
                for (Vec3 point : points) all &= std::abs(float((manifold.mBaseOffset + point)[axis]) - border) < 0.002f;
                if (all) return true;
            }
        }
        return false;
    }

    // Metres per second below which an approach is no blow.
    static constexpr float SLOW = 0.5f;

    void note(const Body &one, const Body &two, const ContactManifold &manifold,
              ContactSettings &settings, bool added) {
        // Ground holds only from above. Jolt would push a body that is half through a triangle
        // to whichever side is nearer.
        const float up = manifold.mWorldSpaceNormal.GetY();
        if (((one.GetObjectLayer() & GROUND) && (up < 0.0f || seam(one, two, manifold, true))) ||
            ((two.GetObjectLayer() & GROUND) && (up > 0.0f || seam(two, one, manifold, false)))) {
            settings.mIsSensor = true;
            return;
        }
        if (!covers.empty()) {
            cover(one, two, manifold, true, settings);
            cover(two, one, manifold, false, settings);
        }
        uint32_t at = count.fetch_add(1, std::memory_order_relaxed);
        if (at >= found.size()) return;
        Contact &c = found[at];
        c.a = one.GetUserData();
        c.b = two.GetUserData();
        c.sub_a = manifold.mSubShapeID1.GetValue();
        c.sub_b = manifold.mSubShapeID2.GetValue();
        c.depth = manifold.mPenetrationDepth;
        c.added = added;
        c.impulse = 0.0f;
        const uint n = manifold.mRelativeContactPointsOn1.size();
        CollisionEstimationResult estimate;
        float total = 0.0f;
        // A contact that was found while the bodies were still apart may only now be about to
        // strike.
        bool closes = false;
        if (!added && manifold.mPenetrationDepth < 0.0f && n > 0) {
            const RVec3 at = manifold.GetWorldSpaceContactPointOn1(0);
            const Vec3 relative = one.GetPointVelocity(at) - two.GetPointVelocity(at);
            closes = relative.Dot(manifold.mWorldSpaceNormal) > SLOW;
        }
        if (added || closes) {
            // Jolt has solved nothing yet: this is its own estimate of what the solver will push.
            EstimateCollisionResponse(one, two, manifold, estimate, settings, 1.0f, iterations);
            for (float impulse : estimate.mContactImpulse) total += impulse;
            c.impulse = total;
        }
        // The middle of the push, or of the touching points when nothing pushes.
        Vec3 middle = Vec3::sZero();
        for (uint i = 0; i < n; ++i) {
            Vec3 between = 0.5f * (manifold.mRelativeContactPointsOn1[i] + manifold.mRelativeContactPointsOn2[i]);
            float weight = total > 0.0f && i < estimate.mContactImpulse.size()
                               ? estimate.mContactImpulse[i] / total
                               : 1.0f / float(n);
            middle += between * weight;
        }
        RVec3 point = manifold.mBaseOffset + middle;
        c.point[0] = float(point.GetX());
        c.point[1] = float(point.GetY());
        c.point[2] = float(point.GetZ());
        manifold.mWorldSpaceNormal.StoreFloat3(reinterpret_cast<Float3 *>(c.normal));
    }

    void OnContactAdded(const Body &one, const Body &two, const ContactManifold &manifold,
                        ContactSettings &settings) override {
        note(one, two, manifold, settings, true);
    }
    void OnContactPersisted(const Body &one, const Body &two, const ContactManifold &manifold,
                            ContactSettings &settings) override {
        note(one, two, manifold, settings, false);
    }
};

struct World {
    PairFilter pairs;
    BroadLayers broad;
    BroadFilter broad_pairs;
    Listener listener;
    PhysicsSystem system;
    TempAllocatorImplWithMallocFallback temp{16 * 1024 * 1024};
    JobSystem *jobs = nullptr;
    ~World() { delete jobs; }
};

struct BodyDesc {
    const Shape *shape;
    float position[3];
    float rotation[4];
    float velocity[3];
    float spin[3];
    float friction;
    float restitution;
    float gravity;
    float linear_damping;
    float angular_damping;
    float mass;
    // Row major, about the centre of mass; all zero goes by the shape.
    float inertia[9];
    uint64_t user;
    uint16_t layer;
    uint8_t motion;
    uint8_t dofs;
    uint8_t ccd;
};

struct BodyState {
    float position[3];
    float rotation[4];
    float centre[3];
    float velocity[3];
    float spin[3];
    uint32_t active;
};

struct Filter {
    const uint64_t *ignore;  // ascending
    uint32_t ignored;
    uint32_t layers;
    uint32_t sensors;
    uint32_t fixed_only;
};

struct Hit {
    uint64_t user;
    float point[3];
    float normal[3];
    float distance;
    uint32_t body;
};

struct Accept final : BodyFilter {
    const Filter &filter;
    explicit Accept(const Filter &f) : filter(f) {}
    bool ShouldCollideLocked(const Body &body) const override {
        const ObjectLayer layer = body.GetObjectLayer();
        if (!(filter.layers >> (layer & LAYER) & 1)) return false;
        if ((layer & SENSOR) && !filter.sensors) return false;
        if (filter.fixed_only && !body.IsStatic()) return false;
        return !std::binary_search(filter.ignore, filter.ignore + filter.ignored, body.GetUserData());
    }
};

inline Vec3 vec(const float *v) { return Vec3(v[0], v[1], v[2]); }
inline RVec3 place(const float *v) { return RVec3(v[0], v[1], v[2]); }
inline Quat turn(const float *q) { return Quat(q[0], q[1], q[2], q[3]); }
inline void put(float *out, Vec3Arg v) {
    out[0] = v.GetX();
    out[1] = v.GetY();
    out[2] = v.GetZ();
}
// How hard a shape of this mass is to turn goes by the shape, wherever its centre of mass was
// moved to.
MassProperties shaped(const Shape *shape, float kilograms) {
    while (shape->GetSubType() == EShapeSubType::OffsetCenterOfMass)
        shape = static_cast<const OffsetCenterOfMassShape *>(shape)->GetInnerShape();
    MassProperties mass = shape->GetMassProperties();
    mass.ScaleToMass(kilograms);
    return mass;
}

// Hands a new reference to the caller.
const Shape *keep(const ShapeSettings &settings) {
    ShapeSettings::ShapeResult result = settings.Create();
    if (result.HasError()) return nullptr;
    const Shape *shape = result.Get().GetPtr();
    shape->AddRef();
    return shape;
}

// Jolt's allocator and types, needed before anything of it is made. Shapes can be made before
// there is a world.
void ready() {
    static std::once_flag registered;
    std::call_once(registered, [] {
        RegisterDefaultAllocator();
        Factory::sInstance = new Factory();
        RegisterTypes();
    });
}

}  // namespace

extern "C" {

World *jb_world_new(uint32_t threads, uint32_t max_bodies, uint32_t max_pairs, uint32_t max_contacts,
                    const float *gravity, uint32_t velocity_steps, uint32_t position_steps, float slop,
                    const uint32_t *rows) {
    ready();
    World *world = new World();
    std::memcpy(world->pairs.rows, rows, sizeof(world->pairs.rows));
    world->system.Init(max_bodies, 0, max_pairs, max_contacts, world->broad, world->broad_pairs, world->pairs);
    world->system.SetGravity(vec(gravity));
    PhysicsSettings tuning = world->system.GetPhysicsSettings();
    tuning.mNumVelocitySteps = velocity_steps;
    tuning.mNumPositionSteps = position_steps;
    tuning.mPenetrationSlop = slop;
    // Each body has its own sleep speed and time, which Jolt has no place for: the caller puts
    // them to sleep.
    tuning.mAllowSleeping = false;
    world->system.SetPhysicsSettings(tuning);
    // The average, as for Rapier's colliders.
    world->system.SetCombineFriction([](const Body &a, const SubShapeID &, const Body &b, const SubShapeID &) {
        return 0.5f * (a.GetFriction() + b.GetFriction());
    });
    world->system.SetCombineRestitution([](const Body &a, const SubShapeID &, const Body &b, const SubShapeID &) {
        return 0.5f * (a.GetRestitution() + b.GetRestitution());
    });
    world->listener.found.resize(max_contacts);
    world->listener.iterations = velocity_steps;
    world->system.SetContactListener(&world->listener);
    if (threads <= 1)
        world->jobs = new JobSystemSingleThreaded(cMaxPhysicsJobs);
    else
        world->jobs = new JobSystemThreadPool(cMaxPhysicsJobs, cMaxPhysicsBarriers, int(threads) - 1);
    return world;
}

void jb_world_free(World *world) { delete world; }

// Returns Jolt's error bits.
uint32_t jb_world_step(World *world, float dt) {
    world->listener.count.store(0);
    return uint32_t(world->system.Update(dt, 1, &world->temp, world->jobs));
}

// What touched in the last step, in no particular order.
const Contact *jb_world_contacts(const World *world, uint32_t *count) {
    *count = std::min<uint32_t>(world->listener.count.load(), uint32_t(world->listener.found.size()));
    return world->listener.found.data();
}

// Has two bodies pass through each other, or takes that back once.
void jb_world_ignore(World *world, uint32_t a, uint32_t b, uint32_t pass) {
    auto &ignored = world->listener.ignored;
    const uint64_t key = Listener::key(BodyID(a), BodyID(b));
    if (pass) {
        ++ignored[key];
    } else {
        auto found = ignored.find(key);
        if (found != ignored.end() && --found->second == 0) ignored.erase(found);
    }
    // What was found between them before would otherwise be used again.
    BodyInterface &bodies = world->system.GetBodyInterfaceNoLock();
    for (uint32_t id : {a, b})
        if (bodies.IsAdded(BodyID(id))) bodies.InvalidateContactCache(BodyID(id));
}

Constraint *jb_joint_add(World *world, const JointDesc *d) {
    const BodyLockInterface &locks = world->system.GetBodyLockInterfaceNoLock();
    Body *a = d->a == WORLD ? &Body::sFixedToWorld : locks.TryGetBody(BodyID(d->a));
    Body *b = locks.TryGetBody(BodyID(d->b));
    if (a == nullptr || b == nullptr) return nullptr;
    const EConstraintSpace space = EConstraintSpace::LocalToBodyCOM;
    Ref<TwoBodyConstraint> made;
    switch (d->kind) {
        case FIXED: {
            FixedConstraintSettings s;
            s.mSpace = space;
            s.mPoint1 = place(d->point_a);
            s.mPoint2 = place(d->point_b);
            s.mAxisX1 = vec(d->axis_a);
            s.mAxisY1 = vec(d->normal_a);
            s.mAxisX2 = vec(d->axis_b);
            s.mAxisY2 = vec(d->normal_b);
            made = s.Create(*a, *b);
            break;
        }
        case SWING_TWIST: {
            SwingTwistConstraintSettings s;
            s.mSpace = space;
            s.mPosition1 = place(d->point_a);
            s.mPosition2 = place(d->point_b);
            s.mTwistAxis1 = vec(d->axis_a);
            s.mTwistAxis2 = vec(d->axis_b);
            // The third of the axes, so that the space of the constraint is the joint's own.
            s.mPlaneAxis1 = vec(d->axis_a).Cross(vec(d->normal_a));
            s.mPlaneAxis2 = vec(d->axis_b).Cross(vec(d->normal_b));
            s.mSwingType = ESwingType::Pyramid;
            s.mNormalHalfConeAngle = s.mPlaneHalfConeAngle = d->swing;
            s.mTwistMinAngle = d->low;
            s.mTwistMaxAngle = d->high;
            made = s.Create(*a, *b);
            break;
        }
        case HINGE: {
            HingeConstraintSettings s;
            s.mSpace = space;
            s.mPoint1 = place(d->point_a);
            s.mPoint2 = place(d->point_b);
            s.mHingeAxis1 = vec(d->axis_a);
            s.mHingeAxis2 = vec(d->axis_b);
            s.mNormalAxis1 = vec(d->normal_a);
            s.mNormalAxis2 = vec(d->normal_b);
            s.mLimitsMin = d->low;
            s.mLimitsMax = d->high;
            made = s.Create(*a, *b);
            break;
        }
        case SLIDER: {
            SliderConstraintSettings s;
            s.mSpace = space;
            s.mPoint1 = place(d->point_a);
            s.mPoint2 = place(d->point_b);
            s.mSliderAxis1 = vec(d->axis_a);
            s.mSliderAxis2 = vec(d->axis_b);
            s.mNormalAxis1 = vec(d->normal_a);
            s.mNormalAxis2 = vec(d->normal_b);
            s.mLimitsMin = d->low;
            s.mLimitsMax = d->high;
            made = s.Create(*a, *b);
            break;
        }
        case DISTANCE: {
            DistanceConstraintSettings s;
            s.mSpace = space;
            s.mPoint1 = place(d->point_a);
            s.mPoint2 = place(d->point_b);
            s.mMinDistance = d->low;
            s.mMaxDistance = d->high;
            if (d->frequency > 0.0f)
                s.mLimitsSpringSettings = SpringSettings(ESpringMode::FrequencyAndDamping, d->frequency, d->damping);
            made = s.Create(*a, *b);
            break;
        }
        default:
            return nullptr;
    }
    // The system holds the only reference.
    world->system.AddConstraint(made);
    return made.GetPtr();
}

void jb_joint_remove(World *world, Constraint *joint) { world->system.RemoveConstraint(joint); }

// What moves a hinge or slider: nothing, a speed, a spring of some frequency to a place, or one of
// some stiffness, with `frequency` as newton metres per radian.
void jb_joint_motor(Constraint *joint, uint32_t kind, uint32_t mode, float target, float frequency, float damping,
                    float force) {
    MotorSettings motor(frequency > 0.0f ? frequency : 1.0f, damping);
    if (mode == 3) motor.mSpringSettings = SpringSettings(ESpringMode::StiffnessAndDamping, frequency, damping);
    motor.SetForceLimit(force);
    motor.SetTorqueLimit(force);
    const EMotorState state = mode == 0 ? EMotorState::Off : mode == 1 ? EMotorState::Velocity : EMotorState::Position;
    if (kind == HINGE) {
        HingeConstraint &hinge = static_cast<HingeConstraint &>(*joint);
        hinge.GetMotorSettings() = motor;
        hinge.SetMotorState(state);
        if (mode == 1) hinge.SetTargetAngularVelocity(target);
        if (mode >= 2) hinge.SetTargetAngle(target);
    } else if (kind == SLIDER) {
        SliderConstraint &slider = static_cast<SliderConstraint &>(*joint);
        slider.GetMotorSettings() = motor;
        slider.SetMotorState(state);
        if (mode == 1) slider.SetTargetVelocity(target);
        if (mode >= 2) slider.SetTargetPosition(target);
    }
}

// Pulls a swing-twist or hinge towards a pose, with a stiffness in newton metres per radian.
void jb_joint_pose(Constraint *joint, uint32_t kind, uint32_t on, const float *pose, float angle, float stiffness,
                   float damping, float torque) {
    MotorSettings motor;
    motor.mSpringSettings = SpringSettings(ESpringMode::StiffnessAndDamping, stiffness, damping);
    motor.SetTorqueLimit(torque);
    const EMotorState state = on ? EMotorState::Position : EMotorState::Off;
    if (kind == SWING_TWIST) {
        SwingTwistConstraint &limb = static_cast<SwingTwistConstraint &>(*joint);
        limb.GetSwingMotorSettings() = motor;
        limb.GetTwistMotorSettings() = motor;
        limb.SetSwingMotorState(state);
        limb.SetTwistMotorState(state);
        if (on) limb.SetTargetOrientationCS(turn(pose));
    } else if (kind == HINGE) {
        HingeConstraint &hinge = static_cast<HingeConstraint &>(*joint);
        hinge.GetMotorSettings() = motor;
        hinge.SetMotorState(state);
        if (on) hinge.SetTargetAngle(angle);
    }
}

// The impulses of the last step: what held the bodies together, and what kept them from turning.
// A fixed joint tells both as ways in the world; the others only how much, as the first of each.
void jb_joint_held(const Constraint *joint, uint32_t kind, float *out) {
    float push = 0.0f, twist = 0.0f;
    if (kind == FIXED) {
        const FixedConstraint &j = static_cast<const FixedConstraint &>(*joint);
        put(out, j.GetTotalLambdaPosition());
        put(out + 3, j.GetTotalLambdaRotation());
        return;
    } else if (kind == SWING_TWIST) {
        const SwingTwistConstraint &j = static_cast<const SwingTwistConstraint &>(*joint);
        push = j.GetTotalLambdaPosition().Length();
        twist = Vec3(j.GetTotalLambdaTwist(), j.GetTotalLambdaSwingY(), j.GetTotalLambdaSwingZ()).Length() +
                j.GetTotalLambdaMotor().Length();
    } else if (kind == HINGE) {
        const HingeConstraint &j = static_cast<const HingeConstraint &>(*joint);
        push = j.GetTotalLambdaPosition().Length();
        const Vector<2> across = j.GetTotalLambdaRotation();
        const float about = j.GetTotalLambdaRotationLimits() + j.GetTotalLambdaMotor();
        twist = std::sqrt(across[0] * across[0] + across[1] * across[1] + about * about);
    } else if (kind == SLIDER) {
        const SliderConstraint &j = static_cast<const SliderConstraint &>(*joint);
        const Vector<2> across = j.GetTotalLambdaPosition();
        const float along = j.GetTotalLambdaPositionLimits() + j.GetTotalLambdaMotor();
        push = std::sqrt(across[0] * across[0] + across[1] * across[1] + along * along);
        twist = j.GetTotalLambdaRotation().Length();
    } else if (kind == DISTANCE) {
        push = std::abs(static_cast<const DistanceConstraint &>(*joint).GetTotalLambdaPosition());
    }
    put(out, Vec3(push, 0.0f, 0.0f));
    put(out + 3, Vec3(twist, 0.0f, 0.0f));
}

// The centre of mass of a body moved within it, by `by`.
void jb_joint_reshaped(Constraint *joint, uint32_t body, const float *by) {
    joint->NotifyShapeChanged(BodyID(body), vec(by));
}

const Shape *jb_shape_box(const float *half, float radius) {
    ready();
    return keep(BoxShapeSettings(vec(half), radius));
}
const Shape *jb_shape_sphere(float radius) {
    ready();
    return keep(SphereShapeSettings(radius));
}
const Shape *jb_shape_capsule(float half_height, float radius) {
    ready();
    return keep(CapsuleShapeSettings(half_height, radius));
}
const Shape *jb_shape_cylinder(float half_height, float radius, float rounding) {
    ready();
    return keep(CylinderShapeSettings(half_height, radius, rounding));
}
const Shape *jb_shape_hull(const float *points, uint32_t count, float rounding) {
    ready();
    Array<Vec3> all;
    all.reserve(count);
    for (uint32_t i = 0; i < count; ++i) all.push_back(vec(points + 3 * i));
    return keep(ConvexHullShapeSettings(all, rounding));
}
const Shape *jb_shape_mesh(const float *points, uint32_t count, const uint32_t *indices, uint32_t triangles) {
    ready();
    VertexList vertices;
    vertices.reserve(count);
    for (uint32_t i = 0; i < count; ++i)
        vertices.push_back(Float3(points[3 * i], points[3 * i + 1], points[3 * i + 2]));
    IndexedTriangleList list;
    list.reserve(triangles);
    for (uint32_t i = 0; i < triangles; ++i)
        list.push_back(IndexedTriangle(indices[3 * i], indices[3 * i + 1], indices[3 * i + 2], 0));
    return keep(MeshShapeSettings(std::move(vertices), std::move(list)));
}
const Shape *jb_shape_compound(const Shape *const *parts, const float *positions, const float *rotations,
                               uint32_t count) {
    ready();
    // Jolt wants two or more.
    if (count == 1) return keep(RotatedTranslatedShapeSettings(vec(positions), turn(rotations), parts[0]));
    StaticCompoundShapeSettings settings;
    for (uint32_t i = 0; i < count; ++i)
        settings.AddShape(vec(positions + 3 * i), turn(rotations + 4 * i), parts[i]);
    return keep(settings);
}
const Shape *jb_shape_placed(const Shape *shape, const float *position, const float *rotation) {
    ready();
    return keep(RotatedTranslatedShapeSettings(vec(position), turn(rotation), shape));
}
// The same shape with its centre of mass moved to `centre`, in the shape's own space.
const Shape *jb_shape_centred(const Shape *shape, const float *centre) {
    ready();
    return keep(OffsetCenterOfMassShapeSettings(vec(centre) - shape->GetCenterOfMass(), shape));
}
void jb_shape_release(const Shape *shape) { shape->Release(); }
void jb_shape_centre(const Shape *shape, float *out) { put(out, shape->GetCenterOfMass()); }
float jb_shape_volume(const Shape *shape) { return shape->GetVolume(); }
void jb_shape_bounds(const Shape *shape, const float *position, const float *rotation, float *out) {
    const Mat44 at = Mat44::sRotationTranslation(turn(rotation), vec(position))
                         .PreTranslated(shape->GetCenterOfMass());
    const AABox box = shape->GetWorldSpaceBounds(at, Vec3::sOne());
    put(out, box.mMin);
    put(out + 3, box.mMax);
}

// Adds a body and returns its id, or an invalid id when there is no room.
uint32_t jb_body_add(World *world, const BodyDesc *desc) {
    BodyCreationSettings settings(desc->shape, place(desc->position), turn(desc->rotation),
                                  EMotionType(desc->motion), desc->layer);
    settings.mFriction = desc->friction;
    settings.mRestitution = desc->restitution;
    settings.mUserData = desc->user;
    settings.mAllowSleeping = false;
    if (desc->motion != 0) {
        settings.mLinearVelocity = vec(desc->velocity);
        settings.mAngularVelocity = vec(desc->spin);
        settings.mGravityFactor = desc->gravity;
        settings.mLinearDamping = desc->linear_damping;
        settings.mAngularDamping = desc->angular_damping;
        // Rapier has no limit that a game meets.
        settings.mMaxLinearVelocity = 1.0e4f;
        settings.mMaxAngularVelocity = 1.0e3f;
        settings.mAllowedDOFs = EAllowedDOFs(desc->dofs);
        settings.mMotionQuality = desc->ccd ? EMotionQuality::LinearCast : EMotionQuality::Discrete;
        // Else rolling things catch on the edges between the triangles of flat ground.
        settings.mEnhancedInternalEdgeRemoval = true;
        MassProperties mass;
        const float *i = desc->inertia;
        if (i[0] != 0.0f || i[4] != 0.0f || i[8] != 0.0f) {
            mass.mMass = desc->mass;
            mass.mInertia = Mat44(Vec4(i[0], i[3], i[6], 0), Vec4(i[1], i[4], i[7], 0), Vec4(i[2], i[5], i[8], 0),
                                  Vec4(0, 0, 0, 1));
        } else {
            mass = shaped(desc->shape, desc->mass);
        }
        settings.mOverrideMassProperties = EOverrideMassProperties::MassAndInertiaProvided;
        settings.mMassPropertiesOverride = mass;
    }
    BodyInterface &bodies = world->system.GetBodyInterfaceNoLock();
    Body *body = bodies.CreateBody(settings);
    if (body == nullptr) return BodyID::cInvalidBodyID;
    bodies.AddBody(body->GetID(),
                   desc->motion == 0 ? EActivation::DontActivate : EActivation::Activate);
    return body->GetID().GetIndexAndSequenceNumber();
}

void jb_body_remove(World *world, uint32_t id) {
    BodyInterface &bodies = world->system.GetBodyInterfaceNoLock();
    if (world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id)) == nullptr) return;
    world->listener.covers.erase(id);
    bodies.RemoveBody(BodyID(id));
    bodies.DestroyBody(BodyID(id));
}

void jb_body_states(const World *world, const uint32_t *ids, uint32_t count, BodyState *out) {
    const BodyLockInterface &locks = world->system.GetBodyLockInterfaceNoLock();
    for (uint32_t i = 0; i < count; ++i) {
        const Body *body = locks.TryGetBody(BodyID(ids[i]));
        BodyState &state = out[i];
        if (body == nullptr) {
            state = BodyState{};
            continue;
        }
        put(state.position, Vec3(body->GetPosition()));
        const Quat q = body->GetRotation();
        state.rotation[0] = q.GetX();
        state.rotation[1] = q.GetY();
        state.rotation[2] = q.GetZ();
        state.rotation[3] = q.GetW();
        put(state.centre, Vec3(body->GetCenterOfMassPosition()));
        if (body->IsStatic()) {
            put(state.velocity, Vec3::sZero());
            put(state.spin, Vec3::sZero());
            state.active = 0;
        } else {
            put(state.velocity, body->GetLinearVelocity());
            put(state.spin, body->GetAngularVelocity());
            state.active = body->IsActive();
        }
    }
}

void jb_body_place(World *world, uint32_t id, const float *position, const float *rotation) {
    world->system.GetBodyInterfaceNoLock().SetPositionAndRotation(BodyID(id), place(position), turn(rotation),
                                                                  EActivation::DontActivate);
}

// Sends a kinematic body to where it has to be in `dt`.
void jb_body_drive(World *world, uint32_t id, const float *position, const float *rotation, float dt) {
    world->system.GetBodyInterfaceNoLock().MoveKinematic(BodyID(id), place(position), turn(rotation), dt);
}

void jb_body_set_velocity(World *world, uint32_t id, const float *velocity, const float *spin) {
    const BodyLockInterface &locks = world->system.GetBodyLockInterfaceNoLock();
    Body *body = locks.TryGetBody(BodyID(id));
    if (body == nullptr || body->IsStatic()) return;
    body->SetLinearVelocityClamped(vec(velocity));
    body->SetAngularVelocityClamped(vec(spin));
}

void jb_body_set_damping(World *world, uint32_t id, float linear, float angular) {
    Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return;
    body->GetMotionProperties()->SetLinearDamping(linear);
    body->GetMotionProperties()->SetAngularDamping(angular);
}

// Only the turning axes may change. How hard the body is to turn stays.
void jb_body_set_dofs(World *world, uint32_t id, uint8_t dofs) {
    Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return;
    MotionProperties *motion = body->GetMotionProperties();
    const Mat44 axes = Mat44::sRotation(motion->GetInertiaRotation());
    MassProperties mass;
    mass.mMass = 1.0f / motion->GetInverseMassUnchecked();
    mass.mInertia = axes * Mat44::sScale(motion->GetInverseInertiaDiagonal().Reciprocal()) * axes.Transposed3x3();
    mass.mInertia.SetColumn4(3, Vec4(0, 0, 0, 1));
    motion->SetMassProperties(EAllowedDOFs(dofs), mass);
}

float jb_body_mass(const World *world, uint32_t id) {
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return 0.0f;
    const float inverse = body->GetMotionProperties()->GetInverseMassUnchecked();
    return inverse > 0.0f ? 1.0f / inverse : 0.0f;
}

// How hard a body is to turn about an axis through a point. Infinite for what nothing turns.
float jb_body_inertia(const World *world, uint32_t id, const float *point, const float *axis) {
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return std::numeric_limits<float>::infinity();
    const MotionProperties *motion = body->GetMotionProperties();
    const float inverse_mass = motion->GetInverseMassUnchecked();
    const Vec3 along = vec(axis).Normalized();
    const Vec3 within = (body->GetRotation() * motion->GetInertiaRotation()).Conjugated() * along;
    const Vec3 inverse = motion->GetInverseInertiaDiagonal();
    float inertia = 0.0f;
    for (uint i = 0; i < 3; i++)
        if (within[i] != 0.0f) inertia += within[i] * within[i] / inverse[i];
    const Vec3 away = Vec3(body->GetCenterOfMassPosition() - place(point));
    return inertia + away.Cross(along).LengthSq() / inverse_mass;
}

void jb_body_cover(World *world, uint32_t id, const float *middle, const float *size, uint32_t columns,
                   uint32_t rows, const float *friction, const float *bounce) {
    Cover &c = world->listener.covers[id];
    c.middle[0] = middle[0];
    c.middle[1] = middle[1];
    c.size[0] = size[0];
    c.size[1] = size[1];
    c.columns = columns;
    c.rows = rows;
    c.friction.assign(friction, friction + size_t(columns) * rows);
    c.bounce.assign(bounce, bounce + size_t(columns) * rows);
}

float jb_body_friction(const World *world, uint32_t id) {
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    return body == nullptr ? 0.0f : body->GetFriction();
}

// What answers a push on a dynamic body: one over its mass, its gravity factor, and the upper half
// of one over its inertia in the world, row by row.
void jb_body_answers(const World *world, uint32_t id, float *out) {
    for (int i = 0; i < 8; i++) out[i] = 0.0f;
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return;
    const MotionProperties *motion = body->GetMotionProperties();
    out[0] = motion->GetInverseMassUnchecked();
    out[1] = motion->GetGravityFactor();
    const Mat44 inverse = body->GetInverseInertia();
    int at = 2;
    for (uint row = 0; row < 3; row++)
        for (uint column = row; column < 3; column++) out[at++] = inverse(row, column);
}

void jb_body_impulse(World *world, uint32_t id, const float *impulse, const float *at, const float *turning) {
    Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return;
    if (impulse != nullptr && at != nullptr)
        body->AddImpulse(vec(impulse), place(at));
    else if (impulse != nullptr)
        body->AddImpulse(vec(impulse));
    if (turning != nullptr) body->AddAngularImpulse(vec(turning));
}

// Jolt forgets forces after the step that they acted in.
void jb_body_force(World *world, uint32_t id, const float *force, const float *at, const float *torque) {
    Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr || !body->IsDynamic()) return;
    if (force != nullptr && at != nullptr)
        body->AddForce(vec(force), place(at));
    else if (force != nullptr)
        body->AddForce(vec(force));
    if (torque != nullptr) body->AddTorque(vec(torque));
}

void jb_bodies_wake(World *world, const uint32_t *ids, uint32_t count) {
    if (count == 0) return;
    Array<BodyID> all;
    all.reserve(count);
    for (uint32_t i = 0; i < count; ++i) all.push_back(BodyID(ids[i]));
    world->system.GetBodyInterfaceNoLock().ActivateBodies(all.data(), int(all.size()));
}

void jb_bodies_sleep(World *world, const uint32_t *ids, uint32_t count) {
    if (count == 0) return;
    Array<BodyID> all;
    all.reserve(count);
    for (uint32_t i = 0; i < count; ++i) all.push_back(BodyID(ids[i]));
    world->system.GetBodyInterfaceNoLock().DeactivateBodies(all.data(), int(all.size()));
}

// Gives a body another shape. A dynamic one keeps its mass.
void jb_body_reshape(World *world, uint32_t id, const Shape *shape) {
    world->system.GetBodyInterfaceNoLock().SetShape(BodyID(id), shape, false, EActivation::DontActivate);
    Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body != nullptr && body->IsDynamic()) {
        MotionProperties *motion = body->GetMotionProperties();
        motion->SetMassProperties(motion->GetAllowedDOFs(), shaped(shape, 1.0f / motion->GetInverseMassUnchecked()));
    }
}

uint32_t jb_cast_ray(const World *world, const float *origin, const float *travel, const Filter *filter, Hit *out) {
    const RRayCast ray(place(origin), vec(travel));
    RayCastSettings settings;
    settings.mBackFaceModeTriangles = EBackFaceMode::CollideWithBackFaces;
    settings.mTreatConvexAsSolid = true;
    ClosestHitCollisionCollector<CastRayCollector> closest;
    const Accept accept(*filter);
    world->system.GetNarrowPhaseQueryNoLock().CastRay(ray, settings, closest, {}, {}, accept);
    if (!closest.HadHit()) return 0;
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(closest.mHit.mBodyID);
    const RVec3 point = ray.GetPointOnRay(closest.mHit.mFraction);
    Vec3 normal = Vec3::sZero();
    if (closest.mHit.mFraction > 0.0f) {
        normal = body->GetWorldSpaceSurfaceNormal(closest.mHit.mSubShapeID2, point);
        if (normal.Dot(ray.mDirection) > 0.0f) normal = -normal;
    }
    out->user = body->GetUserData();
    out->body = closest.mHit.mBodyID.GetIndexAndSequenceNumber();
    put(out->point, Vec3(point));
    put(out->normal, normal);
    out->distance = closest.mHit.mFraction * ray.mDirection.Length();
    return 1;
}

uint32_t jb_cast_shape(const World *world, const Shape *shape, const float *position, const float *rotation,
                       const float *travel, const Filter *filter, Hit *out) {
    const RMat44 start = RMat44::sRotationTranslation(turn(rotation), place(position));
    const RShapeCast cast = RShapeCast::sFromWorldTransform(shape, Vec3::sOne(), start, vec(travel));
    ShapeCastSettings settings;
    settings.mReturnDeepestPoint = true;
    settings.mBackFaceModeTriangles = EBackFaceMode::CollideWithBackFaces;
    // Bodies collide with their corners rounded by the convex radius, so they are swept like that.
    // A sweep of the sharp shape meets ground before a contact would.
    settings.mUseShrunkenShapeAndConvexRadius = true;
    ClosestHitCollisionCollector<CastShapeCollector> closest;
    const Accept accept(*filter);
    const RVec3 base = cast.mCenterOfMassStart.GetTranslation();
    world->system.GetNarrowPhaseQueryNoLock().CastShape(cast, settings, base, closest, {}, {}, accept);
    if (!closest.HadHit()) return 0;
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(closest.mHit.mBodyID2);
    out->user = body->GetUserData();
    out->body = closest.mHit.mBodyID2.GetIndexAndSequenceNumber();
    put(out->point, Vec3(base + closest.mHit.mContactPointOn2));
    put(out->normal, -closest.mHit.mPenetrationAxis.NormalizedOr(Vec3::sZero()));
    out->distance = std::max(0.0f, closest.mHit.mFraction) * cast.mDirection.Length();
    return 1;
}

// Every body a shape placed here overlaps: writes up to `room` of them, once per part touched, and
// returns how many there were.
uint32_t jb_overlap(const World *world, const Shape *shape, const float *position, const float *rotation,
                    const Filter *filter, uint64_t *out, uint32_t room) {
    const RMat44 at = RMat44::sRotationTranslation(turn(rotation), place(position))
                          .PreTranslated(shape->GetCenterOfMass());
    CollideShapeSettings settings;
    settings.mBackFaceMode = EBackFaceMode::CollideWithBackFaces;
    AllHitCollisionCollector<CollideShapeCollector> all;
    const Accept accept(*filter);
    world->system.GetNarrowPhaseQueryNoLock().CollideShape(shape, Vec3::sOne(), at, settings, at.GetTranslation(), all,
                                                           {}, {}, accept);
    const BodyLockInterface &locks = world->system.GetBodyLockInterfaceNoLock();
    uint32_t count = 0;
    for (const CollideShapeResult &hit : all.mHits) {
        if (count < room) out[count] = locks.TryGetBody(hit.mBodyID2)->GetUserData();
        ++count;
    }
    return count;
}

// Every body whose bounds meet the box, as for `jb_overlap`.
uint32_t jb_within(const World *world, const float *low, const float *high, uint64_t *out, uint32_t room) {
    const AABox area(vec(low), vec(high));
    AllHitCollisionCollector<CollideShapeBodyCollector> all;
    world->system.GetBroadPhaseQuery().CollideAABox(area, all);
    const BodyLockInterface &locks = world->system.GetBodyLockInterfaceNoLock();
    uint32_t count = 0;
    for (const BodyID &id : all.mHits) {
        const Body *body = locks.TryGetBody(id);
        if (!body->GetWorldSpaceBounds().Overlaps(area)) continue;
        if (count < room) out[count] = body->GetUserData();
        ++count;
    }
    return count;
}

void jb_body_bounds(const World *world, uint32_t id, float *out) {
    const Body *body = world->system.GetBodyLockInterfaceNoLock().TryGetBody(BodyID(id));
    if (body == nullptr) return;
    const AABox box = body->GetWorldSpaceBounds();
    put(out, box.mMin);
    put(out + 3, box.mMax);
}

}  // extern "C"
