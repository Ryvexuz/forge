# Job System

`ThreadPool` (fixed worker count, `parallel_for`, deterministic `parallel_reduce`, panic capture reporting the lowest failing index) and `TaskGraph` (DAG with cycle refusal and automatic skipping of transitive dependants when a prerequisite fails).

When a worker calls `parallel_for`, `parallel_reduce` or `TaskGraph::run` on its own pool, it executes the nested work serially on that worker. This keeps the pool moving even if every worker nests at once. Sibling jobs must be able to finish independently. Calls into another pool still use that pool's workers, so avoid cyclic waits between pools.

## Speedup Benchmark

Release run (`examples/speedup.rs`, 4096 ALU-only items):
- `workers=1`: `0.4171s` (`1.00x`, efficiency `1.000`)
- `workers=2`: `0.2088s` (`2.00x`, efficiency `0.999`)
- `workers=4`: `0.1261s` (`3.31x`, efficiency `0.827`)
- `workers=8`: `0.0644s` (`6.48x`, efficiency `0.810`)
