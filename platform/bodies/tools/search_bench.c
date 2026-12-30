// What `examples/search_bench.rs` does, in Box3D, to compare with. Not part of any build:
//   search_bench write input.bin
//   cc -O3 -DNDEBUG -I BOX3D/include search_bench.c libbox3d.a -lm -lpthread
//   ./a.out input.bin [pairs|rays|ground|distance|sweep]
//
// Box3D builds its trees again on a thread of its own and does not say how long that takes. To add it,
// let b3UpdateTreesTask in broad_phase.c write it to a global `double b3_treesMs` and pass -DTREES_MS.

#include "box3d/box3d.h"
#include "box3d/collision.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef TREES_MS
extern double b3_treesMs;
#else
static double b3_treesMs;
#endif

#define ROUNDS 7
#define STEPS 120

typedef struct {
    b3Vec3 at;
    b3Quat turn;
} Pose;

typedef struct {
    int count, cube;
    float radius;
    b3Vec3 *points;
    b3BoxHull box;
    b3HullData *hull;
    b3ShapeProxy proxy;
} Shape;

typedef struct {
    int shape;
    Pose pose;
    b3Vec3 velocity;
} Placed;

typedef struct {
    b3Vec3 from, way;
} Ray;

typedef struct {
    int a, b;
    Pose *poses;
} Apart;

typedef struct {
    int a, b;
    Pose from[2], to[2];
} Swept;

static const char *input;
static Shape *shapes;
static Placed *standing, *falling;
static Ray *rays, *over_ground;
static Apart *apart;
static Swept *swept;
static b3MeshDef ground;
static int shape_count, standing_count, falling_count, ray_count, ground_count, apart_count, moments, swept_count;

static uint32_t whole(void) {
    uint32_t v;
    memcpy(&v, input, 4);
    input += 4;
    return v;
}

static float number(void) {
    float v;
    memcpy(&v, input, 4);
    input += 4;
    return v;
}

static b3Vec3 vector(void) {
    b3Vec3 v;
    v.x = number();
    v.y = number();
    v.z = number();
    return v;
}

static Pose pose(void) {
    Pose p;
    p.at = vector();
    p.turn.v = vector();
    p.turn.s = number();
    return p;
}

static void *many(size_t count, size_t size) {
    void *all = calloc(count + 1, size);
    if (all == NULL) exit(1);
    return all;
}

static Ray *read_rays(int *count) {
    *count = (int)whole();
    Ray *all = many(*count, sizeof(Ray));
    for (int i = 0; i < *count; ++i) {
        all[i].from = vector();
        all[i].way = vector();
    }
    return all;
}

static void read_all(void) {
    shape_count = (int)whole();
    shapes = many(shape_count, sizeof(Shape));
    for (int i = 0; i < shape_count; ++i) {
        Shape *s = shapes + i;
        s->count = (int)whole();
        s->cube = (int)whole();
        s->radius = number();
        s->points = many(s->count, sizeof(b3Vec3));
        for (int k = 0; k < s->count; ++k) s->points[k] = vector();
        s->proxy = (b3ShapeProxy){s->points, s->count, s->radius};
        if (s->cube) {
            s->box = b3MakeBoxHull(s->points[7].x, s->points[7].y, s->points[7].z);
        } else if (s->count > 2) {
            s->hull = b3CreateHull(s->points, s->count, s->count);
            if (s->hull == NULL) exit(1);
        }
    }
    standing_count = (int)whole();
    standing = many(standing_count, sizeof(Placed));
    for (int i = 0; i < standing_count; ++i) {
        standing[i].shape = (int)whole();
        standing[i].pose = pose();
    }
    falling_count = (int)whole();
    falling = many(falling_count, sizeof(Placed));
    for (int i = 0; i < falling_count; ++i) {
        falling[i].shape = (int)whole();
        falling[i].pose = pose();
        falling[i].velocity = vector();
    }
    rays = read_rays(&ray_count);
    over_ground = read_rays(&ground_count);
    apart_count = (int)whole();
    moments = (int)whole();
    apart = many(apart_count, sizeof(Apart));
    for (int i = 0; i < apart_count; ++i) {
        apart[i].a = (int)whole();
        apart[i].b = (int)whole();
        apart[i].poses = many(moments, sizeof(Pose));
        for (int k = 0; k < moments; ++k) apart[i].poses[k] = pose();
    }
    swept_count = (int)whole();
    swept = many(swept_count, sizeof(Swept));
    for (int i = 0; i < swept_count; ++i) {
        Swept *s = swept + i;
        s->a = (int)whole();
        s->b = (int)whole();
        for (int k = 0; k < 2; ++k) s->from[k] = pose();
        for (int k = 0; k < 2; ++k) s->to[k] = pose();
    }
    ground.vertexCount = (int)whole();
    ground.vertices = many(ground.vertexCount, sizeof(b3Vec3));
    for (int i = 0; i < ground.vertexCount; ++i) ground.vertices[i] = vector();
    ground.triangleCount = (int)whole();
    ground.indices = many(ground.triangleCount, 3 * sizeof(int32_t));
    for (int i = 0; i < 3 * ground.triangleCount; ++i) ground.indices[i] = (int32_t)whole();
}

static double seconds(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec + 1e-9 * (double)t.tv_nsec;
}

static int ascending(const void *a, const void *b) {
    const double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static void say(const char *name, double *times, int count, double by, const char *unit) {
    qsort(times, count, sizeof(double), ascending);
    printf("%s: best %.3f middle %.3f %s", name, times[0] / by, times[count / 2] / by, unit);
}

static void add(b3WorldId world, const Placed *placed, b3BodyType type) {
    b3BodyDef def = b3DefaultBodyDef();
    def.type = type;
    def.position = (b3Pos){placed->pose.at.x, placed->pose.at.y, placed->pose.at.z};
    def.rotation = placed->pose.turn;
    def.linearVelocity = placed->velocity;
    def.enableSleep = false;
    const b3BodyId body = b3CreateBody(world, &def);
    b3ShapeDef shape = b3DefaultShapeDef();
    shape.filter.groupIndex = -1; // They push nothing.
    const Shape *s = shapes + placed->shape;
    if (s->count == 1) {
        const b3Sphere sphere = {s->points[0], s->radius};
        b3CreateSphereShape(body, &shape, &sphere);
    } else if (s->count == 2) {
        const b3Capsule capsule = {s->points[0], s->points[1], s->radius};
        b3CreateCapsuleShape(body, &shape, &capsule);
    } else {
        b3CreateHullShape(body, &shape, s->cube ? &s->box.base : s->hull);
    }
}

static b3WorldId fill(int threads) {
    b3WorldDef def = b3DefaultWorldDef();
    def.gravity = (b3Vec3){0.0f, -10.0f, 0.0f};
    def.workerCount = threads;
    def.enableSleep = false;
    def.enableContinuous = false;
    const b3WorldId world = b3CreateWorld(&def);
    for (int i = 0; i < standing_count; ++i) add(world, standing + i, b3_staticBody);
    for (int i = 0; i < falling_count; ++i) add(world, falling + i, b3_dynamicBody);
    return world;
}

static void pairs(void) {
    for (int threads = 1; threads <= 6; threads += 5) {
        const b3WorldId world = fill(threads);
        b3World_Step(world, 1.0f / 60.0f, 1);
        const double first = b3World_GetProfile(world).pairs + b3_treesMs;
        double all[STEPS], found[STEPS], boxes[STEPS], trees[STEPS];
        for (int i = 0; i < STEPS; ++i) {
            b3World_Step(world, 1.0f / 60.0f, 1);
            const b3Profile profile = b3World_GetProfile(world);
            found[i] = profile.pairs;
            boxes[i] = profile.refit;
            trees[i] = b3_treesMs;
            all[i] = found[i] + boxes[i] + trees[i];
        }
        printf("pairs, %d threads: first %.2f ms; ", threads, first);
        say("a step", all, STEPS, 1.0, "ms (");
        say("boxes", boxes, STEPS, 1.0, "ms, ");
        say("pairs", found, STEPS, 1.0, "ms, ");
        say("trees", trees, STEPS, 1.0, "ms)\n");
        b3DestroyWorld(world);
    }
}

static float any(b3ShapeId shape, b3Pos point, b3Vec3 normal, float part, uint64_t material, int triangle, int child,
                 void *context) {
    (void)shape, (void)point, (void)normal, (void)part, (void)material, (void)triangle, (void)child;
    *(int *)context = 1;
    return 0.0f;
}

static void cast_rays(void) {
    const b3WorldId world = fill(1);
    b3World_Step(world, 1e-6f, 1);
    double times[ROUNDS], far;
    int hits;
    for (int round = 0; round < ROUNDS; ++round) {
        hits = 0;
        far = 0.0;
        const double begun = seconds();
        for (int i = 0; i < ray_count; ++i) {
            const b3Pos from = {rays[i].from.x, rays[i].from.y, rays[i].from.z};
            const b3RayResult got = b3World_CastRayClosest(world, from, rays[i].way, b3DefaultQueryFilter());
            hits += got.hit;
            far += got.hit ? got.fraction : 0.0f;
        }
        times[round] = seconds() - begun;
    }
    say("rays, nearest", times, ROUNDS, ray_count * 1e-9, "ns; ");
    printf("%d hit, sum of parts %.3f\n", hits, far);
    for (int round = 0; round < ROUNDS; ++round) {
        hits = 0;
        const double begun = seconds();
        for (int i = 0; i < ray_count; ++i) {
            const b3Pos from = {rays[i].from.x, rays[i].from.y, rays[i].from.z};
            int hit = 0;
            b3World_CastRay(world, from, rays[i].way, b3DefaultQueryFilter(), any, &hit);
            hits += hit;
        }
        times[round] = seconds() - begun;
    }
    say("rays, any", times, ROUNDS, ray_count * 1e-9, "ns; ");
    printf("%d hit\n", hits);
    b3DestroyWorld(world);
}

static void cast_at_ground(void) {
    const b3Mesh mesh = {b3CreateMesh(&ground, NULL, 0), {1.0f, 1.0f, 1.0f}};
    double times[ROUNDS], far;
    int hits;
    for (int round = 0; round < ROUNDS; ++round) {
        hits = 0;
        far = 0.0;
        const double begun = seconds();
        for (int i = 0; i < ground_count; ++i) {
            const b3RayCastInput ray = {over_ground[i].from, over_ground[i].way, 1.0f};
            const b3CastOutput got = b3RayCastMesh(&mesh, &ray);
            hits += got.hit;
            far += got.hit ? got.fraction : 0.0f;
        }
        times[round] = seconds() - begun;
    }
    say("rays on a mesh", times, ROUNDS, ground_count * 1e-9, "ns; ");
    printf("%d hit, sum of parts %.3f\n", hits, far);
}

static void distances(void) {
    static const char *names[] = {"all", "box", "hull"};
    for (int kind = 0; kind < 3; ++kind) {
        for (int warm = 0; warm < 2; ++warm) {
            double times[ROUNDS], sum;
            int count;
            for (int round = 0; round < ROUNDS; ++round) {
                count = 0;
                sum = 0.0;
                const double begun = seconds();
                for (int i = 0; i < apart_count; ++i) {
                    const Shape *a = shapes + apart[i].a, *b = shapes + apart[i].b;
                    if (kind == 1 && !(a->cube && b->cube)) continue;
                    if (kind == 2 && !(a->hull && b->hull)) continue;
                    ++count;
                    b3SimplexCache cache = {0};
                    for (int k = 0; k < moments; ++k) {
                        if (!warm) cache.count = 0;
                        const Pose *p = apart[i].poses + k;
                        const b3DistanceInput in = {a->proxy, b->proxy, {p->at, p->turn}, true};
                        sum += b3ShapeDistance(&in, &cache, NULL, 0).distance;
                    }
                }
                times[round] = seconds() - begun;
            }
            printf("distance, %s, %s cache", names[kind], warm ? "with" : "without");
            say("", times, ROUNDS, (double)count * moments * 1e-9, "ns; ");
            printf("%d pairs, sum %.4f\n", count, sum);
        }
    }
}

static void sweeps(void) {
    double times[ROUNDS], far;
    int hits, others;
    const b3Vec3 zero = {0.0f, 0.0f, 0.0f};
    for (int round = 0; round < ROUNDS; ++round) {
        hits = others = 0;
        far = 0.0;
        const double begun = seconds();
        for (int i = 0; i < swept_count; ++i) {
            const Swept *s = swept + i;
            const b3TOIInput in = {
                shapes[s->a].proxy,
                shapes[s->b].proxy,
                {zero, s->from[0].at, s->to[0].at, s->from[0].turn, s->to[0].turn},
                {zero, s->from[1].at, s->to[1].at, s->from[1].turn, s->to[1].turn},
                1.0f,
            };
            const b3TOIOutput got = b3TimeOfImpact(&in);
            if (got.state == b3_toiStateHit) {
                ++hits;
                far += got.fraction;
            } else if (got.state != b3_toiStateSeparated) {
                ++others;
            }
        }
        times[round] = seconds() - begun;
    }
    say("sweeps", times, ROUNDS, swept_count * 1e-6, "us; ");
    printf("%d of %d hit, %d began in each other or failed, sum of parts %.3f\n", hits, swept_count, others, far);
}

int main(int argc, char **argv) {
    FILE *file = argc > 1 ? fopen(argv[1], "rb") : NULL;
    if (file == NULL) {
        fprintf(stderr, "search_bench <input> [part]\n");
        return 1;
    }
    fseek(file, 0, SEEK_END);
    const long size = ftell(file);
    rewind(file);
    char *data = many(size, 1);
    if (fread(data, 1, size, file) != (size_t)size) return 1;
    fclose(file);
    input = data;
    read_all();
    const char *part = argc > 2 ? argv[2] : "";
    if (!*part || !strcmp(part, "pairs")) pairs();
    if (!*part || !strcmp(part, "rays")) cast_rays();
    if (!*part || !strcmp(part, "ground")) cast_at_ground();
    if (!*part || !strcmp(part, "distance")) distances();
    if (!*part || !strcmp(part, "sweep")) sweeps();
    return 0;
}
