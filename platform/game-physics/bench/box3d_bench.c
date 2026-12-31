// Box3D's column of the engine comparison. See README.md.
//
//   box3d_bench <scene-file> <threads> <sub-steps> <poses-file> [<steps-file>]
//
// It reads the same scenes as the Jolt harness and writes the same poses, which
// `parity_bench judge` reads. Box3D has no ray-cast vehicle, so the vehicle scene
// is refused. The time a body has to be still before it sleeps is 0.5 s in
// Box3D, whatever the scene says.

#include <box3d/box3d.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { BOX, CAPSULE, HULL };

typedef struct {
    int kind;
    float a, b, c;
    b3HullData *hull;
} ShapeLine;

typedef struct {
    int shape;
    float mass;
    b3Vec3 p, v, w;
    b3Quat q;
} BodyLine;

typedef struct {
    int hinge, a, b;
    b3Vec3 p, axis;
    float swing, lo, hi;
} JointLine;

typedef struct {
    int step;
    b3Vec3 at;
    float radius, speed;
} BlowLine;

typedef struct {
    void *data;
    size_t count, room, size;
} List;

static void *push(List *list) {
    if (list->count == list->room) {
        list->room = list->room * 2 + 64;
        list->data = realloc(list->data, list->room * list->size);
        if (list->data == NULL) exit(1);
    }
    return (char *)list->data + list->size * list->count++;
}

static float number(void) {
    const char *word = strtok(NULL, " \n");
    if (word == NULL) {
        fprintf(stderr, "a scene line that ends early\n");
        exit(1);
    }
    return strtof(word, NULL);
}

static int whole(void) { return (int)number(); }

static b3Vec3 vector(void) {
    b3Vec3 v;
    v.x = number();
    v.y = number();
    v.z = number();
    return v;
}

static long memory_kb(const char *field) {
    FILE *status = fopen("/proc/self/status", "r");
    char line[256];
    long value = 0;
    while (status != NULL && fgets(line, sizeof(line), status) != NULL)
        if (strncmp(line, field, strlen(field)) == 0) value = atol(line + strlen(field));
    if (status != NULL) fclose(status);
    return value;
}

static double now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return 1e3 * (double)t.tv_sec + 1e-6 * (double)t.tv_nsec;
}

static int ascending(const void *a, const void *b) {
    const double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

// Mean, 99th percentile and worst of some of the steps.
static void phase(const char *name, const double *times, size_t from, size_t to) {
    const size_t n = to - from;
    double *part = malloc(n * sizeof(double));
    memcpy(part, times + from, n * sizeof(double));
    qsort(part, n, sizeof(double), ascending);
    double total = 0;
    for (size_t i = 0; i < n; ++i) total += part[i];
    printf(" %s_ms=%.2f/%.2f/%.2f", name, total / (double)n, part[n * 99 / 100], part[n - 1]);
    free(part);
}

int main(int argc, char **argv) {
    if (argc != 5 && argc != 6) {
        fprintf(stderr, "usage: box3d_bench <scene> <threads> <sub-steps> <poses> [<file for the time of each step>]\n");
        return 2;
    }
    const int threads = atoi(argv[2]);
    const int substeps = atoi(argv[3]);

    float dt = 0, sleep_speed = 0;
    int steps = 0, sample = 1;
    List shapes = {0}, bodies = {0}, joints = {0}, blows = {0}, vertices = {0}, triangles = {0};
    shapes.size = sizeof(ShapeLine);
    bodies.size = sizeof(BodyLine);
    joints.size = sizeof(JointLine);
    blows.size = sizeof(BlowLine);
    vertices.size = sizeof(b3Vec3);
    triangles.size = 3 * sizeof(int32_t);

    FILE *file = fopen(argv[1], "r");
    if (file == NULL) {
        fprintf(stderr, "cannot read %s\n", argv[1]);
        return 1;
    }
    static char line[1 << 16];
    while (fgets(line, sizeof(line), file) != NULL) {
        const char *kind = strtok(line, " \n");
        if (kind == NULL) continue;
        if (strcmp(kind, "run") == 0) {
            dt = number();
            steps = whole();
            sample = whole();
        } else if (strcmp(kind, "box") == 0) {
            ShapeLine *s = push(&shapes);
            *s = (ShapeLine){.kind = BOX};
            s->a = number();
            s->b = number();
            s->c = number();
        } else if (strcmp(kind, "capsule") == 0) {
            ShapeLine *s = push(&shapes);
            *s = (ShapeLine){.kind = CAPSULE};
            s->a = number(); // half height
            s->b = number(); // radius
        } else if (strcmp(kind, "hull") == 0) {
            const int n = whole();
            b3Vec3 *points = malloc((size_t)n * sizeof(b3Vec3));
            for (int i = 0; i < n; ++i) points[i] = vector();
            ShapeLine *s = push(&shapes);
            *s = (ShapeLine){.kind = HULL, .hull = b3CreateHull(points, n, n)};
            free(points);
            if (s->hull == NULL) {
                fprintf(stderr, "a hull Box3D refuses\n");
                return 1;
            }
        } else if (strcmp(kind, "v") == 0) {
            *(b3Vec3 *)push(&vertices) = vector();
        } else if (strcmp(kind, "t") == 0) {
            int32_t *t = push(&triangles);
            for (int i = 0; i < 3; ++i) t[i] = whole();
        } else if (strcmp(kind, "body") == 0) {
            BodyLine *b = push(&bodies);
            *b = (BodyLine){0};
            b->shape = whole();
            b->mass = number();
            b->p = vector();
            b->q.v = vector();
            b->q.s = number();
            b->q = b3NormalizeQuat(b->q);
        } else if (strcmp(kind, "vel") == 0) {
            BodyLine *b = (BodyLine *)bodies.data + whole();
            b->v = vector();
            b->w = vector();
        } else if (strcmp(kind, "sleep") == 0) {
            sleep_speed = number();
        } else if (strcmp(kind, "blow") == 0) {
            BlowLine *b = push(&blows);
            b->step = whole();
            b->at = vector();
            b->radius = number();
            b->speed = number();
        } else if (strcmp(kind, "swing") == 0 || strcmp(kind, "hinge") == 0) {
            JointLine *j = push(&joints);
            *j = (JointLine){.hinge = kind[0] == 'h'};
            j->a = whole();
            j->b = whole();
            j->p = vector();
            j->axis = b3Normalize(vector());
            if (!j->hinge) j->swing = number();
            j->lo = number();
            j->hi = number();
        } else if (strcmp(kind, "vehicle") == 0) {
            fprintf(stderr, "Box3D has no ray-cast vehicle\n");
            return 3;
        }
    }
    fclose(file);

    const long before = memory_kb("VmRSS:");
    b3WorldDef world_def = b3DefaultWorldDef();
    world_def.gravity = (b3Vec3){0.0f, -9.81f, 0.0f};
    world_def.workerCount = (uint32_t)(threads > 1 ? threads : 1);
    world_def.enableSleep = sleep_speed > 0;
    const b3WorldId world = b3CreateWorld(&world_def);

    b3BodyId *handles = malloc(bodies.count * sizeof(b3BodyId));
    for (size_t i = 0; i < bodies.count; ++i) {
        const BodyLine *b = (const BodyLine *)bodies.data + i;
        const ShapeLine *s = (const ShapeLine *)shapes.data + b->shape;
        b3BodyDef def = b3DefaultBodyDef();
        def.type = b->mass > 0 ? b3_dynamicBody : b3_staticBody;
        def.position = (b3Pos){b->p.x, b->p.y, b->p.z};
        def.rotation = b->q;
        def.linearVelocity = b->v;
        def.angularVelocity = b->w;
        def.enableSleep = sleep_speed > 0;
        // Rapier sleeps below twice its sleep speed, so this does too.
        if (sleep_speed > 0) def.sleepThreshold = 2 * sleep_speed;
        handles[i] = b3CreateBody(world, &def);

        b3ShapeDef shape = b3DefaultShapeDef();
        shape.baseMaterial.friction = 0.5f;
        shape.baseMaterial.restitution = 0.0f;
        if (s->kind == BOX) {
            const b3BoxHull box = b3MakeBoxHull(s->a, s->b, s->c);
            b3CreateHullShape(handles[i], &shape, &box.base);
        } else if (s->kind == CAPSULE) {
            const b3Capsule capsule = {{0.0f, -s->a, 0.0f}, {0.0f, s->a, 0.0f}, s->b};
            b3CreateCapsuleShape(handles[i], &shape, &capsule);
        } else {
            b3CreateHullShape(handles[i], &shape, s->hull);
        }
        if (b->mass > 0) {
            // The shape's own inertia, at the mass the scene gives.
            b3MassData mass = b3Body_GetMassData(handles[i]);
            const float scale = b->mass / mass.mass;
            mass.mass = b->mass;
            mass.inertia.cx = b3MulSV(scale, mass.inertia.cx);
            mass.inertia.cy = b3MulSV(scale, mass.inertia.cy);
            mass.inertia.cz = b3MulSV(scale, mass.inertia.cz);
            b3Body_SetMassData(handles[i], mass);
        }
    }
    b3MeshData *mesh = NULL;
    if (triangles.count > 0) {
        b3MeshDef def = {0};
        def.vertices = vertices.data;
        def.stride = sizeof(b3Vec3);
        def.vertexCount = (int)vertices.count;
        def.indices = triangles.data;
        def.triangleCount = (int)triangles.count;
        def.identifyEdges = true;
        mesh = b3CreateMesh(&def, NULL, 0);
        if (mesh == NULL) {
            fprintf(stderr, "a mesh Box3D refuses\n");
            return 1;
        }
        b3BodyDef ground = b3DefaultBodyDef();
        const b3BodyId body = b3CreateBody(world, &ground);
        b3ShapeDef shape = b3DefaultShapeDef();
        shape.baseMaterial.friction = 0.5f;
        b3CreateMeshShape(body, &shape, mesh, (b3Vec3){1.0f, 1.0f, 1.0f});
    }
    for (size_t i = 0; i < joints.count; ++i) {
        const JointLine *j = (const JointLine *)joints.data + i;
        // One joint frame in world space, told to each body in its own terms. Box3D turns
        // hinges and twists about z.
        const b3Quat frame = b3ComputeQuatBetweenUnitVectors((b3Vec3){0.0f, 0.0f, 1.0f}, j->axis);
        b3Transform local[2];
        const int ends[2] = {j->a, j->b};
        for (int side = 0; side < 2; ++side) {
            const BodyLine *b = (const BodyLine *)bodies.data + ends[side];
            local[side].p = b3InvRotateVector(b->q, b3Sub(j->p, b->p));
            local[side].q = b3InvMulQuat(b->q, frame);
        }
        if (j->hinge) {
            b3RevoluteJointDef def = b3DefaultRevoluteJointDef();
            def.base.bodyIdA = handles[j->a];
            def.base.bodyIdB = handles[j->b];
            def.base.localFrameA = local[0];
            def.base.localFrameB = local[1];
            def.enableLimit = true;
            def.lowerAngle = j->lo;
            def.upperAngle = j->hi;
            b3CreateRevoluteJoint(world, &def);
        } else {
            b3SphericalJointDef def = b3DefaultSphericalJointDef();
            def.base.bodyIdA = handles[j->a];
            def.base.bodyIdB = handles[j->b];
            def.base.localFrameA = local[0];
            def.base.localFrameB = local[1];
            def.enableConeLimit = true;
            def.coneAngle = j->swing;
            def.enableTwistLimit = true;
            def.lowerTwistAngle = j->lo;
            def.upperTwistAngle = j->hi;
            b3CreateSphericalJoint(world, &def);
        }
    }

    FILE *out = fopen(argv[4], "wb");
    if (out == NULL) {
        fprintf(stderr, "cannot write %s\n", argv[4]);
        return 1;
    }
#define WRITE_POSES()                                                                        \
    for (size_t i = 0; i < bodies.count; ++i) {                                              \
        const b3Pos p = b3Body_GetPosition(handles[i]);                                      \
        const b3Quat q = b3Body_GetRotation(handles[i]);                                     \
        const float frame[7] = {(float)p.x, (float)p.y, (float)p.z, q.v.x, q.v.y, q.v.z, q.s}; \
        fwrite(frame, sizeof(frame), 1, out);                                                \
    }

    double *times = malloc((size_t)steps * sizeof(double));
    // Where each step's time went: a line for each if a file is asked for, and the mean of all.
    static const char *const names[] = {"pairs",  "collide", "solve",  "setup",     "constraints", "transforms",
                                        "refit",  "bullets", "islands", "asleep"};
    enum { PARTS = sizeof(names) / sizeof(names[0]) };
    double sums[PARTS] = {0};
    FILE *each = argc > 5 ? fopen(argv[5], "w") : NULL;
    size_t done = 0;
    WRITE_POSES();
    const double budget = now_ms();
    int awake_at_blow = 0;
    for (int step = 1; step <= steps; ++step) {
        for (size_t i = 0; i < blows.count; ++i) {
            const BlowLine *blow = (const BlowLine *)blows.data + i;
            if (blow->step != step) continue;
            awake_at_blow = b3World_GetAwakeBodyCount(world);
            for (size_t k = 0; k < bodies.count; ++k) {
                if (((const BodyLine *)bodies.data)[k].mass <= 0) continue;
                const b3Pos at = b3Body_GetPosition(handles[k]);
                const b3Vec3 away = {(float)at.x - blow->at.x, (float)at.y - blow->at.y, (float)at.z - blow->at.z};
                const float far = b3Length(away);
                if (far <= blow->radius && far > 0) {
                    const b3Vec3 gain = b3MulSV(blow->speed / far, away);
                    b3Body_SetAwake(handles[k], true);
                    b3Body_SetLinearVelocity(handles[k], b3Add(b3Body_GetLinearVelocity(handles[k]), gain));
                }
            }
        }
        const double start = now_ms();
        b3World_Step(world, dt, substeps);
        times[done++] = now_ms() - start;
        const b3Profile p = b3World_GetProfile(world);
        const float parts[PARTS] = {p.pairs,      p.collide, p.solve,   p.solverSetup,  p.constraints,
                                    p.transforms, p.refit,   p.bullets, p.splitIslands, p.sleepIslands};
        if (each != NULL) fprintf(each, "step=%d ms=%.3f", step, times[done - 1]);
        for (int i = 0; i < PARTS; ++i) {
            sums[i] += parts[i];
            if (each != NULL) fprintf(each, " %s=%.3f", names[i], parts[i]);
        }
        if (each != NULL) fprintf(each, "\n");
        if (step % sample == 0) WRITE_POSES();
        if (now_ms() - budget >= 180e3) break;
    }
    fclose(out);
    if (each != NULL) fclose(each);
    printf("parts of the mean step in ms:");
    for (int i = 0; i < PARTS; ++i) printf(" %s=%.3f", names[i], sums[i] / (double)done);
    printf("\n");
    const long peak = memory_kb("VmHWM:");
    // Settling before the blow, the two seconds from it, and the last second.
    if (blows.count > 0 && done >= (size_t)((const BlowLine *)blows.data)->step + 179) {
        const size_t at = (size_t)((const BlowLine *)blows.data)->step - 1;
        printf("phases mean/p99/worst");
        phase("settle", times, 0, at);
        phase("blow", times, at, at + 120);
        phase("rest", times, done - 60, done);
        printf(" awake_at_blow=%d awake_at_end=%d\n", awake_at_blow, b3World_GetAwakeBodyCount(world));
    }
    double sum = 0;
    for (size_t i = 0; i < done; ++i) sum += times[i];
    qsort(times, done, sizeof(double), ascending);
    const size_t high = done * 99 / 100 < done - 1 ? done * 99 / 100 : done - 1;
    printf("engine=box3d threads=%d substeps=%d steps=%zu/%d median_ms=%.3f p99_ms=%.3f worst_ms=%.3f mean_ms=%.3f mem_mb=%.1f\n",
           threads, substeps, done, steps, times[done / 2], times[high], times[done - 1], sum / (double)done,
           (double)(peak > before ? peak - before : 0) / 1024.0);
    b3DestroyWorld(world);
    if (mesh != NULL) b3DestroyMesh(mesh);
    return 0;
}
