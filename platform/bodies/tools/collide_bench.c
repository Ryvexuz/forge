// The pairs of `examples/collide_bench.rs` in Box3D, to compare with. Not part of any build:
//   collide_bench write pairs.txt
//   cc -O3 -DNDEBUG -I BOX3D/include -I BOX3D/src collide_bench.c libbox3d.a -lm -lpthread
//   ./a.out pairs.txt

#include "box3d/box3d.h"
#include "box3d/collision.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define PAIRS 256
#define RUNS 15

typedef struct
{
	b3ShapeType type;
	b3Sphere sphere;
	b3Capsule capsule;
	const b3HullData* hull;
	b3BoxHull box;
} Shape;

static void Fail( const char* why )
{
	fprintf( stderr, "%s\n", why );
	exit( 1 );
}

static float Number( FILE* f )
{
	float v;
	if ( fscanf( f, "%f", &v ) != 1 ) Fail( "a number is missing" );
	return v;
}

static b3Vec3 Three( FILE* f )
{
	b3Vec3 v;
	v.x = Number( f );
	v.y = Number( f );
	v.z = Number( f );
	return v;
}

static void Read( FILE* f, Shape* s )
{
	char word[32];
	if ( fscanf( f, "%31s", word ) != 1 ) Fail( "a shape is missing" );
	if ( strcmp( word, "ball" ) == 0 )
	{
		s->type = b3_sphereShape;
		s->sphere.center = Three( f );
		s->sphere.radius = Number( f );
	}
	else if ( strcmp( word, "capsule" ) == 0 )
	{
		s->type = b3_capsuleShape;
		s->capsule.center1 = Three( f );
		s->capsule.center2 = Three( f );
		s->capsule.radius = Number( f );
	}
	else if ( strcmp( word, "box" ) == 0 )
	{
		b3Vec3 h = Three( f );
		s->type = b3_hullShape;
		s->box = b3MakeBoxHull( h.x, h.y, h.z );
		s->hull = &s->box.base;
	}
	else
	{
		int n = (int)Number( f );
		b3Vec3 points[256];
		for ( int i = 0; i < n; ++i ) points[i] = Three( f );
		s->type = b3_hullShape;
		s->hull = b3CreateHull( points, n, 128 );
		if ( s->hull == NULL ) Fail( "no hull" );
	}
}

static Shape a, b;
static b3Transform poses[PAIRS][2];
static union
{
	b3SATCache sat;
	b3SimplexCache simplex;
} caches[PAIRS];

static int Round( int i, int again )
{
	int points = 0;
	for ( int k = 0; k < PAIRS; ++k )
	{
		if ( again == 0 ) memset( caches + k, 0, sizeof( caches[k] ) );
		b3LocalManifoldPoint buffer[4];
		b3LocalManifold m = { 0 };
		m.points = buffer;
		b3Transform t = poses[k][i & 1];
		if ( b.type == b3_hullShape )
			b3CollideHulls( &m, 4, a.hull, b.hull, t, &caches[k].sat );
		else if ( a.type == b3_hullShape && b.type == b3_capsuleShape )
			b3CollideHullAndCapsule( &m, 4, a.hull, &b.capsule, t, &caches[k].simplex );
		else if ( a.type == b3_hullShape )
			b3CollideHullAndSphere( &m, 4, a.hull, &b.sphere, t, &caches[k].simplex );
		else if ( b.type == b3_capsuleShape )
			b3CollideCapsules( &m, 4, &a.capsule, &b.capsule, t );
		else if ( a.type == b3_capsuleShape )
			b3CollideCapsuleAndSphere( &m, 4, &a.capsule, &b.sphere, t );
		else
			b3CollideSpheres( &m, 4, &a.sphere, &b.sphere, t );
		points += m.pointCount;
	}
	return points;
}

static double Now( void )
{
	struct timespec t;
	clock_gettime( CLOCK_MONOTONIC, &t );
	return 1e9 * (double)t.tv_sec + (double)t.tv_nsec;
}

static int Compare( const void* x, const void* y )
{
	double p = *(const double*)x, q = *(const double*)y;
	return ( p > q ) - ( p < q );
}

static void Measure( int again, double* best, double* middle, int* points )
{
	double times[RUNS];
	for ( int r = 0; r < RUNS; ++r )
	{
		double start = Now();
		int rounds = 0;
		while ( Now() - start < 8e6 ) *points = Round( rounds++, again );
		times[r] = ( Now() - start ) / ( (double)rounds * PAIRS );
	}
	qsort( times, RUNS, sizeof( double ), Compare );
	*best = times[0];
	*middle = times[RUNS / 2];
}

int main( int argc, char** argv )
{
	FILE* f = argc > 1 ? fopen( argv[1], "r" ) : NULL;
	if ( f == NULL ) Fail( "which file?" );
	char name[64];
	printf( "%-28s%9s%8s%10s%8s   points\n", "Box3D", "anew", "", "again", "" );
	while ( fscanf( f, " kind %63s", name ) == 1 )
	{
		Read( f, &a );
		Read( f, &b );
		for ( int k = 0; k < 2 * PAIRS; ++k )
		{
			b3Transform* t = &poses[k / 2][k & 1];
			t->p = Three( f );
			t->q.v = Three( f );
			t->q.s = Number( f );
		}
		double anew[2], again[2];
		int points = 0;
		Measure( 0, anew, anew + 1, &points );
		Measure( 1, again, again + 1, &points );
		printf( "%-28s%9.1f%8.1f%10.1f%8.1f%9.2f\n", name, anew[0], anew[1], again[0], again[1], points / (double)PAIRS );
	}
	return 0;
}
