cmake_minimum_required(VERSION 3.20)
project(engine_bench LANGUAGES C CXX)

set(JOLT_DIR "" CACHE PATH "Unpacked Jolt Physics source tree")
set(BOX3D_DIR "" CACHE PATH "Unpacked Box3D source tree")

# Box3D as it builds for users of it: no validation, samples or tests.
if(BOX3D_DIR)
    set(CMAKE_INTERPROCEDURAL_OPTIMIZATION TRUE)
    add_subdirectory("${BOX3D_DIR}" box3d)
    add_executable(box3d_bench box3d_bench.c)
    target_link_libraries(box3d_bench PRIVATE box3d::box3d)
endif()

if(NOT JOLT_DIR)
    return()
endif()
if(NOT EXISTS "${JOLT_DIR}/Build/CMakeLists.txt")
    message(FATAL_ERROR "Pass -DJOLT_DIR=<Jolt source tree>")
endif()

# Jolt's own release flags and defaults (AVX2, LTO), with its test-only extras off.
set(DEBUG_RENDERER_IN_DEBUG_AND_RELEASE OFF CACHE BOOL "")
set(PROFILER_IN_DEBUG_AND_RELEASE OFF CACHE BOOL "")
set(ENABLE_OBJECT_STREAM OFF CACHE BOOL "")
set(JPH_USE_DX12 OFF CACHE BOOL "")
set(JPH_USE_VK OFF CACHE BOOL "")
set(JPH_USE_MTL OFF CACHE BOOL "")
set(JPH_USE_CPU_COMPUTE OFF CACHE BOOL "")
set(ENABLE_ALL_WARNINGS OFF CACHE BOOL "")
add_subdirectory("${JOLT_DIR}/Build" jolt)

add_executable(jolt_bench jolt_bench.cpp)
target_link_libraries(jolt_bench PRIVATE Jolt)
# Jolt is built without RTTI or exceptions; code that derives from its classes must match.
target_compile_options(jolt_bench PRIVATE $<IF:$<CXX_COMPILER_ID:MSVC>,/GR-,-fno-rtti;-fno-exceptions>)
set_property(TARGET jolt_bench PROPERTY INTERPROCEDURAL_OPTIMIZATION TRUE)
