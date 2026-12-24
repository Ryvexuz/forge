# Node 3.21 — Multiphysics Contract

1. Same-domain FEM dependency under `projects/forge/domains/sim/multiphysics` (ADR 0005).
2. Inventory parameters (`mphys321_*`) validated strictly (`max_elems`, positive finite tolerances).
3. General Gauss-quadrature weak-form PDE solver assembles diffusion-reaction systems with Dirichlet/Neumann BCs and fails closed on singular constraints.
4. Coupled thermal-to-structural field solver reproduces exact free expansion ($\alpha L \Delta T$), constrained thermal stress ($-E\alpha\Delta T$), and Timoshenko bimetallic strip bending deflection within `< 1%`.

## Three-dimensional thermal expansion

ThermalBox models a homogeneous solid. Inputs use m, Pa, W/(m·K), W/m³, K and 1/K. Use absolute kelvin for the stress-free reference and both x faces. The four other faces are insulated. Heat inputs are positive into the box. A positive uniform volume source heats it. The conductivity, expansion coefficient and isotropic elastic properties are constant. No advection, time dependence or feedback of deformation into temperature is modeled.

Cells divide the positive octant box into five linear tetrahedra each. The smaller of the inventory limit and 8,192 elements applies before allocation. The enriched mesh must also fit the FEM degree-of-freedom budget. A P1 conduction solve supplies the vertex temperatures, including reactions in W at prescribed temperatures. Edge temperatures interpolate linearly. The P2 structural solve integrates the complete affine thermal strain against each quadratic shape gradient. The isotropic thermal stress term cancels from the deviatoric von Mises norm. The reported norm does not establish an allowable load or safety factor.

The y=0 and z=0 normal displacements vanish by symmetry. Free fixes x only at the origin. BothEnds fixes x on both x faces and allows lateral strain. The output exposes the temperature vertices, all displacement nodes, support indices, reaction forces in N, and net support moment in N·m around the origin. Heat and resultant balance checks use 1e-7 times the heat or nodal load scale (floor 1 W or 1 N). Moment uses the force tolerance times the longest dimension.

The thermal_box tests cover closed-form affine temperature and free displacement fields, uniform restrained expansion and contraction, and refinement under volumetric heating. They are local analytical checks. Transport coupling to CFD remains open.

## Coupled thermal problem (GAP2-08)

`CoupledThermalProblem` is a separate, additive entry point, and `ThermalBox` and the existing solvers are unchanged. It solves conduction on 1D bars or on fem's linear `TetMesh`.

* Each element takes a material index into `ThermalMaterial` (conductivity, density and specific heat). Supported loads and BCs are volumetric sources, fixed temperatures, prescribed heat flux, and Robin convection with q = h(T − T_inf) on boundary faces (bar ends or triangles owned by exactly one tet).
* CFD handoff: `WallHeatFlux` carries a per-face heat flux from fluid into solid. The solution returns a `WallCoupling` per face (mean wall temperature, area, heat in), in the same order. A connected component with no fixed temperature and no h > 0 face is rejected as singular.
* `solve_steady` and `solve_transient` (backward Euler with consistent capacity) report an `EnergyBalance` covering sources, Dirichlet reactions, convection, prescribed flux, CFD wall flux, the storage rate and the residual.
* Evidence (`tests/coupled_thermal.rs`): a two-material wall with a fixed temperature on one side and Robin on the other matches the series resistance L1/k1 + L2/k2 + 1/h to < 1e-4 relative (measured about 5e-14). The 3D box reproduces the same 1D solution. The energy balance closes to < 1e-9 relative, in 1D and 3D, with sources, Robin, prescribed flux and CFD wall flux.

## Published comparison

`tests/published_beam.rs` rebuilds the COMSOL 6.4 verification model [Thermally Loaded Beam](https://doc.comsol.com/6.4/doc/com.comsol.help.models.sme.thermally_loaded_beam/thermally_loaded_beam.html): a 3 m simply supported steel beam, 0.04 m square, with 50 K across its depth and 50 K across its width. COMSOL uses beam elements with the gradients typed in. This test uses a solid mesh, solves conduction from the heat through the four side faces, and applies the resulting temperatures as thermal strain.

| Midspan deflection | COMSOL | Here |
| --- | ---: | ---: |
| Vertical | 15.5 mm | 15.47 mm |
| Total transverse | 21.9 mm | 21.88 mm |

The test also checks the closed-form deflection, the axial growth, zero support forces and a coarser mesh.
