/* Probe OGR operations that require GEOS. Link against the libgdal under test. */
#include <stdio.h>
#include <stdlib.h>

typedef void *OGRGeometryH;
typedef int OGRErr;

extern void GDALAllRegister(void);
extern OGRErr OGR_G_CreateFromWkt(char **, void *, OGRGeometryH *);
extern void OGR_G_DestroyGeometry(OGRGeometryH);
extern double OGR_G_Area(OGRGeometryH);
extern OGRGeometryH OGR_G_Union(OGRGeometryH, OGRGeometryH);
extern OGRGeometryH OGR_G_Intersection(OGRGeometryH, OGRGeometryH);
extern OGRGeometryH OGR_G_Difference(OGRGeometryH, OGRGeometryH);
extern OGRGeometryH OGR_G_Buffer(OGRGeometryH, double, int);
extern int OGR_G_IsValid(OGRGeometryH);
extern int OGR_G_Intersects(OGRGeometryH, OGRGeometryH);

static OGRGeometryH from_wkt(const char *wkt) {
    char *tmp = (char *)wkt;
    OGRGeometryH g = NULL;
    if (OGR_G_CreateFromWkt(&tmp, NULL, &g) != 0 || g == NULL) {
        fprintf(stderr, "CreateFromWkt failed for %s\n", wkt);
        exit(1);
    }
    return g;
}

static void report(const char *name, OGRGeometryH g) {
    if (!g) {
        printf("%s=null\n", name);
        return;
    }
    printf("%s=ok area=%.12f valid=%d\n", name, OGR_G_Area(g), OGR_G_IsValid(g));
    OGR_G_DestroyGeometry(g);
}

int main(void) {
    GDALAllRegister();
    OGRGeometryH a = from_wkt("POLYGON ((0 0, 2 0, 2 2, 0 2, 0 0))");
    OGRGeometryH b = from_wkt("POLYGON ((1 1, 3 1, 3 3, 1 3, 1 1))");
    printf("area_a=%.12f\n", OGR_G_Area(a));
    printf("is_valid_a=%d\n", OGR_G_IsValid(a));
    printf("intersects=%d\n", OGR_G_Intersects(a, b));
    report("union", OGR_G_Union(a, b));
    report("intersection", OGR_G_Intersection(a, b));
    report("difference", OGR_G_Difference(a, b));
    report("buffer", OGR_G_Buffer(a, 0.25, 8));
    OGR_G_DestroyGeometry(a);
    OGR_G_DestroyGeometry(b);
    return 0;
}
