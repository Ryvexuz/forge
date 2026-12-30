// The same as `examples/surface_bench.rs` in Box3D, to compare with. Not part of any build:
//   cc -O3 -DNDEBUG -I BOX3D/include surface_bench.c libbox3d.a -lm -lpthread
//   ./a.out [build] [query] [touch] [slide]

#include "box3d/box3d.h"
#include "box3d/collision.h"

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define CELLS 708
#define CELL 0.5f
#define PLACES 4096
#define RUNS 15
#define PIECE 128

static double Now( void )
{
	struct timespec t;
	clock_gettime( CLOCK_MONOTONIC, &t );
	return t.tv_sec + 1e-9 * t.tv_nsec;
}

static float Height( int i, int j )
{
	return 0.5f * sinf( 0.31f * i ) * cosf( 0.23f * j ) + 0.25f * sinf( 0.07f * ( i + 2 * j ) );
}

static uint64_t dice;

static float One( void )
{
	dice = dice * 6364136223846793005ull + 1442695040888963407ull;
	return (float)( dice >> 40 ) / (float)( 1 << 24 );
}

static b3Vec3 Place( void )
{
	int i = 10 + (int)( One() * ( CELLS - 20 ) );
	int j = 10 + (int)( One() * ( CELLS - 20 ) );
	float x = One(), z = One();
	x = x < z ? x : z;
	float a = Height( i, j ), b = Height( i, j + 1 ), c = Height( i + 1, j + 1 );
	return ( b3Vec3 ){ ( i + x ) * CELL, a + z * ( b - a ) + x * ( c - b ), ( j + z ) * CELL };
}

static int Less( const void* a, const void* b )
{
	double x = *(const double*)a, y = *(const double*)b;
	return ( x > y ) - ( x < y );
}

static double times[256];

static void Tell( const char* name, const char* unit, int count, double scale )
{
	qsort( times, count, sizeof( double ), Less );
	printf( "%-34s %9.1f %9.1f %s\n", name, times[0] * scale, times[count / 2] * scale, unit );
}

/// Runs `WORK` for all places `RUNS` times: the best of each piece, and the middle of the runs.
#define TIME( NAME, WORK )                                                                                             \
	{                                                                                                                  \
		double best[PLACES / PIECE], sum = 0;                                                                          \
		for ( int run = 0; run < RUNS; ++run )                                                                         \
		{                                                                                                              \
			times[run] = 0;                                                                                            \
			for ( int piece = 0; piece < PLACES / PIECE; ++piece )                                                     \
			{                                                                                                          \
				double begin = Now();                                                                                  \
				for ( int i = piece * PIECE; i < ( piece + 1 ) * PIECE; ++i ) WORK;                                    \
				double took = Now() - begin;                                                                           \
				times[run] += took;                                                                                    \
				best[piece] = run == 0 || took < best[piece] ? took : best[piece];                                     \
			}                                                                                                          \
		}                                                                                                              \
		for ( int piece = 0; piece < PLACES / PIECE; ++piece ) sum += best[piece];                                     \
		qsort( times, RUNS, sizeof( double ), Less );                                                                  \
		printf( "%-34s %9.0f %9.0f ns\n", NAME, 1e9 * sum / PLACES, 1e9 * times[RUNS / 2] / PLACES );                 \
	}

static int found;

static bool Count( b3Vec3 a, b3Vec3 b, b3Vec3 c, int index, void* context )
{
	volatile float keep = a.x + b.x + c.x;
	(void)keep, (void)index, (void)context;
	found += 1;
	return true;
}

static void Query( const char* name, const b3Mesh* mesh, const b3HeightFieldData* field )
{
	static b3AABB areas[PLACES];
	static b3RayCastInput rays[PLACES];
	char line[80];
	dice = 1;
	for ( int size = 0; size < 2; ++size )
	{
		float half = size ? 2.0f : 0.5f;
		for ( int i = 0; i < PLACES; ++i )
		{
			b3Vec3 at = Place(), h = { half, half, half };
			areas[i] = ( b3AABB ){ b3Sub( at, h ), b3Add( at, h ) };
		}
		found = 0;
		TIME( mesh ? size ? "mesh: box of 4 m" : "mesh: box of 1 m" : size ? "heights: box of 4 m" : "heights: box of 1 m", {
			if ( mesh ) b3QueryMesh( mesh, areas[i], Count, NULL );
			else b3QueryHeightField( field, areas[i], Count, NULL );
		} );
		printf( "%.1f found\n", (double)found / PLACES / RUNS );
	}
	for ( int i = 0; i < PLACES; ++i )
	{
		b3Vec3 to = Place();
		b3Vec3 off = { 20 * One() - 10, 10, 0 };
		off.z = 20 * One() - 10;
		b3Vec3 from = b3Add( to, off );
		rays[i] = ( b3RayCastInput ){ .origin = from, .translation = b3MulSV( 100, b3Normalize( b3Sub( to, from ) ) ), .maxFraction = 1 };
	}
	int hits = 0;
	snprintf( line, sizeof line, "%s: ray", name );
	TIME( line, {
		b3CastOutput out = mesh ? b3RayCastMesh( mesh, rays + i ) : b3RayCastHeightField( field, rays + i );
		hits += out.hit;
	} );
	printf( "%d of %d hit\n", hits / RUNS, PLACES );
}

static const char* names[4] = { "box", "cylinder", "capsule", "sphere" };
static const float high[4] = { 0.4f, 0.3f, 0.25f, 0.4f };

static void Touch( const b3Mesh* mesh, const b3HullData* hulls[2] )
{
	for ( int k = 0; k < 4; ++k )
	{
		if ( k == 2 ) continue; // It has no such function for capsules.
		static b3Transform poses[PLACES];
		dice = 2;
		for ( int i = 0; i < PLACES; ++i )
		{
			poses[i].p = Place();
			poses[i].p.y += high[k] - 0.01f;
			poses[i].q = b3MakeQuatFromAxisAngle( b3Vec3_axisY, 6 * One() );
		}
		b3Sphere sphere = { b3Vec3_zero, high[k] };
		int manifolds = 0, points = 0;
		char line[80];
		snprintf( line, sizeof line, "mesh: %s anew", names[k] );
		TIME( line, {
			b3Manifold out[8];
			int n = k < 2 ? b3CollideMeshAndHull( out, 8, mesh, hulls[k], poses[i], true, true )
						  : b3CollideMeshAndSphere( out, 8, mesh, &sphere, poses[i], true, true );
			manifolds += n;
			for ( int m = 0; m < n; ++m ) points += out[m].pointCount;
		} );
		printf( "%s: %.2f manifolds, %.2f points\n", names[k], (double)manifolds / PLACES / RUNS, (double)points / PLACES / RUNS );
	}
}

static void Slide( const char* name, const b3MeshData* mesh, const b3HeightFieldData* field, const b3HullData* hulls[2] )
{
	for ( int k = 0; k < 4; ++k )
	{
		b3WorldDef def = b3DefaultWorldDef();
		def.enableSleep = false;
		b3WorldId world = b3CreateWorld( &def );
		b3BodyDef bodyDef = b3DefaultBodyDef();
		b3BodyId ground = b3CreateBody( world, &bodyDef );
		b3ShapeDef shapeDef = b3DefaultShapeDef();
		shapeDef.baseMaterial.friction = 0;
		if ( mesh ) b3CreateMeshShape( ground, &shapeDef, mesh, b3Vec3_one );
		else b3CreateHeightFieldShape( ground, &shapeDef, field );
		dice = 3;
		b3Capsule capsule = { { -0.4f, 0, 0 }, { 0.4f, 0, 0 }, 0.25f };
		b3Sphere sphere = { b3Vec3_zero, 0.4f };
		bodyDef.type = b3_dynamicBody;
		for ( int i = 0; i < 2000; ++i )
		{
			b3Vec3 at = Place();
			bodyDef.position = b3ToPos( ( b3Vec3 ){ at.x, at.y + high[k] + 0.1f, at.z } );
			bodyDef.linearVelocity.x = 6 * One() - 3;
			bodyDef.linearVelocity.z = 6 * One() - 3;
			b3BodyId body = b3CreateBody( world, &bodyDef );
			if ( k < 2 ) b3CreateHullShape( body, &shapeDef, hulls[k] );
			else if ( k == 2 ) b3CreateCapsuleShape( body, &shapeDef, &capsule );
			else b3CreateSphereShape( body, &shapeDef, &sphere );
		}
		double all[60];
		for ( int step = 0; step < 120; ++step )
		{
			double begin = Now();
			b3World_Step( world, 1.0f / 60, 4 );
			if ( step >= 60 )
			{
				all[step - 60] = 1e3 * ( Now() - begin );
				times[step - 60] = b3World_GetProfile( world ).collide;
			}
		}
		qsort( times, 60, sizeof( double ), Less );
		qsort( all, 60, sizeof( double ), Less );
		printf( "%s: 2000 of %s slide    collide %.2f %.2f ms, step %.2f %.2f ms\n", name, names[k], times[3], times[30], all[3], all[30] );
		b3DestroyWorld( world );
	}
}

static bool Wants( int argc, char** argv, const char* what )
{
	for ( int i = 1; i < argc; ++i )
	{
		if ( strcmp( argv[i], what ) == 0 ) return true;
	}
	return argc < 2;
}

int main( int argc, char** argv )
{
	int row = CELLS + 1, count = 2 * CELLS * CELLS;
	b3Vec3* corners = malloc( row * row * sizeof( b3Vec3 ) );
	int32_t* indices = malloc( 3 * count * sizeof( int32_t ) );
	float* heights = malloc( row * row * sizeof( float ) );
	for ( int i = 0; i < row; ++i )
	{
		for ( int j = 0; j < row; ++j )
		{
			corners[i * row + j] = ( b3Vec3 ){ CELL * i, Height( i, j ), CELL * j };
			heights[j * row + i] = Height( i, j );
		}
	}
	int n = 0;
	for ( int i = 0; i < CELLS; ++i )
	{
		for ( int j = 0; j < CELLS; ++j )
		{
			int a = i * row + j, b = a + 1, c = a + row + 1, d = a + row;
			int two[6] = { a, b, c, a, c, d };
			for ( int k = 0; k < 6; ++k ) indices[n++] = two[k];
		}
	}
	b3MeshDef def = { 0 };
	def.vertices = corners;
	def.vertexCount = row * row;
	def.indices = indices;
	def.triangleCount = count;
	def.identifyEdges = true;
	def.weldVertices = true;
	def.weldTolerance = 0.001f;
	b3MeshData* data = NULL;
	printf( "%-34s %9s %9s\n", "", "best", "middle" );
	int builds = Wants( argc, argv, "build" ) ? 3 : 1;
	for ( int run = 0; run < builds; ++run )
	{
		if ( data ) b3DestroyMesh( data );
		double begin = Now();
		data = b3CreateMesh( &def, NULL, 0 );
		times[run] = Now() - begin;
	}
	b3HeightFieldDef fieldDef = { 0 };
	fieldDef.heights = heights;
	fieldDef.scale = ( b3Vec3 ){ CELL, 1, CELL };
	fieldDef.countX = fieldDef.countZ = row;
	fieldDef.globalMinimumHeight = -1;
	fieldDef.globalMaximumHeight = 1;
	b3HeightFieldData* field = b3CreateHeightField( &fieldDef );
	if ( builds == 3 )
	{
		Tell( "build on 1 thread", "ms", 3, 1e3 );
		printf( "bytes for each triangle: mesh %.1f, height field %.2f\n", (double)data->byteCount / count, (double)field->byteCount / count );
	}
	b3Mesh mesh = { data, b3Vec3_one };
	b3BoxHull box = b3MakeBoxHull( 0.5f, 0.4f, 0.35f );
	const b3HullData* hulls[2] = { &box.base, b3CreateCylinder( 0.6f, 0.4f, -0.3f, 16 ) };
	if ( Wants( argc, argv, "query" ) ) Query( "mesh", &mesh, NULL ), Query( "heights", NULL, field );
	if ( Wants( argc, argv, "touch" ) ) Touch( &mesh, hulls );
	if ( Wants( argc, argv, "slide" ) ) Slide( "mesh", data, NULL, hulls ), Slide( "heights", NULL, field, hulls );
	return 0;
}
