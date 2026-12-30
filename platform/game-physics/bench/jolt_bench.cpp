// Jolt half of the Rapier / Jolt comparison. See README.md.
//
//   jolt_bench <scene-file> <threads> <velocity-steps> <position-steps> <slop> <poses-file>

#include <Jolt/Jolt.h>

#include <Jolt/Core/Factory.h>
#include <Jolt/Core/JobSystemSingleThreaded.h>
#include <Jolt/Core/JobSystemThreadPool.h>
#include <Jolt/Core/TempAllocator.h>
#include <Jolt/Physics/Body/BodyCreationSettings.h>
#include <Jolt/Physics/Collision/GroupFilter.h>
#include <Jolt/Physics/Collision/Shape/BoxShape.h>
#include <Jolt/Physics/Collision/Shape/CapsuleShape.h>
#include <Jolt/Physics/Collision/Shape/ConvexHullShape.h>
#include <Jolt/Physics/Collision/Shape/MeshShape.h>
#include <Jolt/Physics/Constraints/HingeConstraint.h>
#include <Jolt/Physics/Constraints/SwingTwistConstraint.h>
#include <Jolt/Physics/PhysicsSettings.h>
#include <Jolt/Physics/PhysicsSystem.h>
#include <Jolt/Physics/Vehicle/VehicleCollisionTester.h>
#include <Jolt/Physics/Vehicle/VehicleConstraint.h>
#include <Jolt/Physics/Vehicle/WheeledVehicleController.h>
#include <Jolt/RegisterTypes.h>

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <memory>
#include <set>
#include <sstream>
#include <string>
#include <utility>
#include <vector>

JPH_SUPPRESS_WARNINGS

using namespace JPH;

static constexpr ObjectLayer STATIC_LAYER = 0;
static constexpr ObjectLayer MOVING_LAYER = 1;

class PairFilter final : public ObjectLayerPairFilter {
public:
    bool ShouldCollide(ObjectLayer a, ObjectLayer b) const override { return a == MOVING_LAYER || b == MOVING_LAYER; }
};

class BroadLayers final : public BroadPhaseLayerInterface {
public:
    uint GetNumBroadPhaseLayers() const override { return 2; }
    BroadPhaseLayer GetBroadPhaseLayer(ObjectLayer layer) const override { return BroadPhaseLayer(uint8(layer)); }
#if defined(JPH_EXTERNAL_PROFILE) || defined(JPH_PROFILE_ENABLED)
    const char *GetBroadPhaseLayerName(BroadPhaseLayer) const override { return "layer"; }
#endif
};

class BroadFilter final : public ObjectVsBroadPhaseLayerFilter {
public:
    bool ShouldCollide(ObjectLayer a, BroadPhaseLayer b) const override { return a == MOVING_LAYER || b.GetValue() == 1; }
};

// Jointed bodies do not collide, as in the Rapier run.
class JointedFilter final : public GroupFilter {
public:
    std::set<std::pair<uint32, uint32>> jointed;
    bool CanCollide(const CollisionGroup &a, const CollisionGroup &b) const override {
        uint32 i = a.GetGroupID(), j = b.GetGroupID();
        return jointed.count({std::min(i, j), std::max(i, j)}) == 0;
    }
};

struct BodyLine { int shape; float mass; Vec3 p; Quat q; Vec3 v = Vec3::sZero(); Vec3 w = Vec3::sZero(); };
struct SwingLine { int a, b; Vec3 p, axis; float swing, lo, hi; };
struct HingeLine { int a, b; Vec3 p, axis; float lo, hi; };
struct BlowLine { int step; Vec3 at; float radius, speed; };
struct WheelLine { Vec3 p; float radius, width, rest, travel; int steer, drive; };

static long MemoryKb(const char *field) {
    std::ifstream status("/proc/self/status");
    std::string line;
    while (std::getline(status, line))
        if (line.rfind(field, 0) == 0) return std::atol(line.c_str() + std::string(field).size());
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 7) {
        std::fprintf(stderr, "usage: jolt_bench <scene> <threads> <vel> <pos> <slop> <poses>\n");
        return 2;
    }
    const int threads = std::atoi(argv[2]);

    RegisterDefaultAllocator();
    Factory::sInstance = new Factory();
    RegisterTypes();

    float dt = 0;
    int steps = 0, sample = 1, car_body = -1;
    float throttle = 0;
    std::vector<RefConst<Shape>> shapes;
    VertexList vertices;
    IndexedTriangleList triangles;
    std::vector<BodyLine> bodies;
    std::vector<SwingLine> swings;
    std::vector<HingeLine> hinges;
    std::vector<WheelLine> wheels;
    std::vector<BlowLine> blows;
    float sleep_speed = 0, sleep_after = 0;

    std::ifstream file(argv[1]);
    if (!file) { std::fprintf(stderr, "cannot read %s\n", argv[1]); return 1; }
    std::string line;
    auto create = [](const ShapeSettings &settings) {
        ShapeSettings::ShapeResult result = settings.Create();
        if (result.HasError()) { std::fprintf(stderr, "shape: %s\n", result.GetError().c_str()); std::exit(1); }
        return result.Get();
    };
    while (std::getline(file, line)) {
        std::istringstream in(line);
        std::string kind;
        in >> kind;
        if (kind == "run") {
            in >> dt >> steps >> sample;
        } else if (kind == "box") {
            float x, y, z;
            in >> x >> y >> z;
            shapes.push_back(create(BoxShapeSettings(Vec3(x, y, z))));
        } else if (kind == "capsule") {
            float half, radius;
            in >> half >> radius;
            shapes.push_back(create(CapsuleShapeSettings(half, radius)));
        } else if (kind == "hull") {
            int n;
            in >> n;
            Array<Vec3> points;
            for (int i = 0; i < n; ++i) {
                float x, y, z;
                in >> x >> y >> z;
                points.push_back(Vec3(x, y, z));
            }
            shapes.push_back(create(ConvexHullShapeSettings(points)));
        } else if (kind == "v") {
            float x, y, z;
            in >> x >> y >> z;
            vertices.push_back(Float3(x, y, z));
        } else if (kind == "t") {
            uint32 a, b, c;
            in >> a >> b >> c;
            triangles.push_back(IndexedTriangle(a, b, c, 0));
        } else if (kind == "body") {
            int shape;
            float mass, px, py, pz, qx, qy, qz, qw;
            in >> shape >> mass >> px >> py >> pz >> qx >> qy >> qz >> qw;
            bodies.push_back({shape, mass, Vec3(px, py, pz), Quat(qx, qy, qz, qw).Normalized()});
        } else if (kind == "vel") {
            size_t i;
            float x, y, z, a, b, c;
            in >> i >> x >> y >> z >> a >> b >> c;
            bodies[i].v = Vec3(x, y, z);
            bodies[i].w = Vec3(a, b, c);
        } else if (kind == "sleep") {
            in >> sleep_speed >> sleep_after;
        } else if (kind == "blow") {
            BlowLine b;
            float x, y, z;
            in >> b.step >> x >> y >> z >> b.radius >> b.speed;
            b.at = Vec3(x, y, z);
            blows.push_back(b);
        } else if (kind == "swing") {
            SwingLine s;
            float px, py, pz, ax, ay, az;
            in >> s.a >> s.b >> px >> py >> pz >> ax >> ay >> az >> s.swing >> s.lo >> s.hi;
            s.p = Vec3(px, py, pz);
            s.axis = Vec3(ax, ay, az).Normalized();
            swings.push_back(s);
        } else if (kind == "hinge") {
            HingeLine h;
            float px, py, pz, ax, ay, az;
            in >> h.a >> h.b >> px >> py >> pz >> ax >> ay >> az >> h.lo >> h.hi;
            h.p = Vec3(px, py, pz);
            h.axis = Vec3(ax, ay, az).Normalized();
            hinges.push_back(h);
        } else if (kind == "vehicle") {
            in >> car_body >> throttle;
        } else if (kind == "wheel") {
            WheelLine w;
            float x, y, z;
            in >> x >> y >> z >> w.radius >> w.width >> w.rest >> w.travel >> w.steer >> w.drive;
            w.p = Vec3(x, y, z);
            wheels.push_back(w);
        }
    }

    const long before = MemoryKb("VmRSS:");
    const uint count = uint(bodies.size()) + 1;
    TempAllocatorImplWithMallocFallback temp(32 * 1024 * 1024);
    std::unique_ptr<JobSystem> jobs;
    if (threads <= 1)
        jobs = std::make_unique<JobSystemSingleThreaded>(cMaxPhysicsJobs);
    else
        jobs = std::make_unique<JobSystemThreadPool>(cMaxPhysicsJobs, cMaxPhysicsBarriers, threads - 1);

    BroadLayers broad;
    BroadFilter broad_filter;
    PairFilter pair_filter;
    PhysicsSystem system;
    system.Init(count, 0, std::max(4096u, count * 32), std::max(4096u, count * 16), broad, broad_filter, pair_filter);
    system.SetGravity(Vec3(0, -9.81f, 0));
    PhysicsSettings tuning = system.GetPhysicsSettings();
    tuning.mNumVelocitySteps = uint(std::atoi(argv[3]));
    tuning.mNumPositionSteps = uint(std::atoi(argv[4]));
    tuning.mPenetrationSlop = float(std::atof(argv[5]));
    if (sleep_speed > 0) {
        // Rapier sleeps below twice its sleep speed, so this does too.
        tuning.mPointVelocitySleepThreshold = 2 * sleep_speed;
        tuning.mTimeBeforeSleep = sleep_after;
    }
    system.SetPhysicsSettings(tuning);

    Ref<JointedFilter> filter = new JointedFilter;
    for (const SwingLine &s : swings) filter->jointed.insert({uint32(std::min(s.a, s.b)), uint32(std::max(s.a, s.b))});
    for (const HingeLine &h : hinges) filter->jointed.insert({uint32(std::min(h.a, h.b)), uint32(std::max(h.a, h.b))});

    BodyInterface &api = system.GetBodyInterface();
    std::vector<Body *> handles;
    for (size_t i = 0; i < bodies.size(); ++i) {
        const BodyLine &b = bodies[i];
        const bool dynamic = b.mass > 0;
        BodyCreationSettings settings(shapes[b.shape].GetPtr(), RVec3(b.p), b.q,
            dynamic ? EMotionType::Dynamic : EMotionType::Static, dynamic ? MOVING_LAYER : STATIC_LAYER);
        settings.mFriction = 0.5f;
        settings.mRestitution = 0.0f;
        settings.mLinearVelocity = b.v;
        settings.mAngularVelocity = b.w;
        settings.mLinearDamping = 0.0f;
        settings.mAngularDamping = 0.0f;
        settings.mAllowSleeping = sleep_speed > 0;
        if (dynamic) {
            settings.mOverrideMassProperties = EOverrideMassProperties::CalculateInertia;
            settings.mMassPropertiesOverride.mMass = b.mass;
        }
        if (!swings.empty()) settings.mCollisionGroup = CollisionGroup(filter, uint32(i), 0);
        Body *body = api.CreateBody(settings);
        if (body == nullptr) { std::fprintf(stderr, "out of bodies\n"); return 1; }
        api.AddBody(body->GetID(), EActivation::Activate);
        handles.push_back(body);
    }
    if (!triangles.empty()) {
        BodyCreationSettings mesh(create(MeshShapeSettings(vertices, triangles)).GetPtr(), RVec3::sZero(),
            Quat::sIdentity(), EMotionType::Static, STATIC_LAYER);
        mesh.mFriction = 0.5f;
        api.CreateAndAddBody(mesh, EActivation::DontActivate);
    }
    for (const SwingLine &s : swings) {
        SwingTwistConstraintSettings joint;
        joint.mPosition1 = joint.mPosition2 = RVec3(s.p);
        joint.mTwistAxis1 = joint.mTwistAxis2 = s.axis;
        joint.mPlaneAxis1 = joint.mPlaneAxis2 = s.axis.GetNormalizedPerpendicular();
        joint.mNormalHalfConeAngle = joint.mPlaneHalfConeAngle = s.swing;
        joint.mTwistMinAngle = s.lo;
        joint.mTwistMaxAngle = s.hi;
        system.AddConstraint(joint.Create(*handles[s.a], *handles[s.b]));
    }
    for (const HingeLine &h : hinges) {
        HingeConstraintSettings joint;
        joint.mPoint1 = joint.mPoint2 = RVec3(h.p);
        joint.mHingeAxis1 = joint.mHingeAxis2 = h.axis;
        joint.mNormalAxis1 = joint.mNormalAxis2 = h.axis.GetNormalizedPerpendicular();
        joint.mLimitsMin = h.lo;
        joint.mLimitsMax = h.hi;
        system.AddConstraint(joint.Create(*handles[h.a], *handles[h.b]));
    }

    Ref<VehicleConstraint> car;
    if (car_body >= 0) {
        VehicleConstraintSettings settings;
        Ref<WheeledVehicleControllerSettings> controller = new WheeledVehicleControllerSettings;
        settings.mController = controller;
        std::vector<int> driven;
        for (size_t i = 0; i < wheels.size(); ++i) {
            const WheelLine &w = wheels[i];
            WheelSettingsWV *wheel = new WheelSettingsWV;
            wheel->mPosition = w.p;
            wheel->mRadius = w.radius;
            wheel->mWidth = w.width;
            wheel->mSuspensionMinLength = w.rest - w.travel;
            wheel->mSuspensionMaxLength = w.rest;
            wheel->mMaxSteerAngle = w.steer ? DegreesToRadians(30.0f) : 0.0f;
            settings.mWheels.push_back(wheel);
            if (w.drive) driven.push_back(int(i));
        }
        controller->mDifferentials.resize(1);
        controller->mDifferentials[0].mLeftWheel = driven[0];
        controller->mDifferentials[0].mRightWheel = driven[1];
        car = new VehicleConstraint(*handles[car_body], settings);
        car->SetVehicleCollisionTester(new VehicleCollisionTesterRay(MOVING_LAYER));
        system.AddConstraint(car);
        system.AddStepListener(car);
        static_cast<WheeledVehicleController *>(car->GetController())->SetDriverInput(throttle, 0, 0, 0);
    }
    system.OptimizeBroadPhase();

    std::ofstream out(argv[6], std::ios::binary);
    auto write = [&]() {
        for (const Body *body : handles) {
            const Vec3 p = Vec3(body->GetPosition());
            const Quat q = body->GetRotation();
            const float frame[7] = {p.GetX(), p.GetY(), p.GetZ(), q.GetX(), q.GetY(), q.GetZ(), q.GetW()};
            out.write(reinterpret_cast<const char *>(frame), sizeof(frame));
        }
    };

    std::vector<double> times;
    times.reserve(size_t(steps));
    write();
    const auto budget = std::chrono::steady_clock::now();
    uint errors = 0;
    uint awake_at_blow = 0;
    for (int step = 1; step <= steps; ++step) {
        for (const BlowLine &b : blows) {
            if (b.step != step) continue;
            awake_at_blow = system.GetNumActiveBodies(EBodyType::RigidBody);
            for (const Body *body : handles) {
                if (!body->IsDynamic()) continue;
                const Vec3 away = Vec3(body->GetPosition()) - b.at;
                const float far = away.Length();
                if (far <= b.radius && far > 0) api.AddLinearVelocity(body->GetID(), away / far * b.speed);
            }
        }
        const auto start = std::chrono::steady_clock::now();
        errors |= uint(system.Update(dt, 1, &temp, jobs.get()));
        times.push_back(std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start).count());
        if (step % sample == 0) write();
        if (std::chrono::steady_clock::now() - budget >= std::chrono::seconds(180)) break;
    }
    const long peak = MemoryKb("VmHWM:");
    const size_t done = times.size();
    // Settling before the blow, the two seconds from it, and the last second.
    if (!blows.empty() && done >= size_t(blows[0].step) + 179) {
        const size_t at = size_t(blows[0].step) - 1;
        auto phase = [&](const char *name, size_t from, size_t to) {
            std::vector<double> part(times.begin() + from, times.begin() + to);
            std::sort(part.begin(), part.end());
            double total = 0;
            for (double t : part) total += t;
            std::printf(" %s_ms=%.2f/%.2f/%.2f", name, total / double(part.size()), part[part.size() * 99 / 100], part.back());
        };
        std::printf("phases mean/p99/worst");
        phase("settle", 0, at);
        phase("blow", at, at + 120);
        phase("rest", done - 60, done);
        std::printf(" awake_at_blow=%u awake_at_end=%u\n", awake_at_blow, system.GetNumActiveBodies(EBodyType::RigidBody));
    }
    double sum = 0;
    for (double t : times) sum += t;
    std::sort(times.begin(), times.end());
    char car_speed[48] = "";
    if (car != nullptr)
        std::snprintf(car_speed, sizeof(car_speed), " car_speed=%.2f", handles[car_body]->GetLinearVelocity().Length());
    std::printf("engine=jolt threads=%d vel=%s pos=%s slop=%s steps=%zu/%d median_ms=%.3f p99_ms=%.3f worst_ms=%.3f mean_ms=%.3f mem_mb=%.1f errors=%u%s\n",
        threads, argv[3], argv[4], argv[5], done, steps, times[done / 2], times[std::min(done - 1, done * 99 / 100)], times[done - 1],
        sum / double(done), double(std::max(0L, peak - before)) / 1024.0, errors, car_speed);
    return 0;
}
