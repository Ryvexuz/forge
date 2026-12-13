# Node 3.21 — Multiphysics Contract

1. Same-domain FEM dependency under `projects/forge/domains/sim/multiphysics` (ADR 0005).
2. Inventory parameters (`mphys321_*`) validated strictly (`max_elems`, positive finite tolerances).
3. General Gauss-quadrature weak-form PDE solver assembles diffusion-reaction systems with Dirichlet/Neumann BCs and fails closed on singular constraints.
4. Coupled thermal-to-structural field solver reproduces exact free expansion ($\alpha L \Delta T$), constrained thermal stress ($-E\alpha\Delta T$), and Timoshenko bimetallic strip bending deflection within `< 1%`.

## Three-dimensional thermal expansion

ThermalBox models a homogeneous solid. Inputs use m, Pa, W/(m·K), W/m³, K and 1/K. Use absolute kelvin for the stress-free reference and both x faces. The four other faces are insulated. Heat inputs are positive into the box. A positive uniform volume source heats it. The conductivity, expansion coefficient and isotropic elastic properties are constant. No advection, time dependence or feedback of deformation into temperature is modeled.

Cells divide the positive octant box into five linear tetrahedra each. The smaller of the inventory limit and 8,192 elements applies before allocation. The enriched mesh must also fit the FEM degree-of-freedom budget. A P1 conduction solve supplies the vertex temperatures, including reactions in W at prescribed temperatures. Edge temperatures interpolate linearly. The P2 structural solve integrates the complete affine thermal strain against each quadratic shape gradient. The isotropic thermal stress term cancels from the deviatoric von Mises norm. The reported norm does not establish an allowable load or safety factor.

The y=0 and z=0 normal displacements vanish by symmetry. Free fixes x only at the origin. BothEnds fixes x on both x faces and allows lateral strain. The output exposes the temperature vertices, all displacement nodes, support indices, reaction forces in N, and net support moment in N·m around the origin. Heat and resultant balance checks use 1e-7 times the heat or nodal load scale (floor 1 W or 1 N). Moment uses the force tolerance times the longest dimension.

The thermal_box tests cover closed-form affine temperature and free displacement fields, uniform restrained expansion and contraction, and refinement under volumetric heating. They are local analytical checks. A matched published COMSOL model and any transport coupling to CFD remain open.
