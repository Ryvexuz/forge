use adaptive_geom::SourceMesh;
use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_overdraw, optimize_mesh_pipeline,
    optimize_mesh_vertex_cache, simplify_qem, simplify_qem_with_locks,
};

#[test]
fn meshopt_acmr_overdraw_and_pipeline_improve_locality() {
    let terrain = SourceMesh::terrain_grid(64, 64, 128.0, 16.0);
    // Scramble index order to represent unoptimized ingestion order.
    let mut scrambled = terrain.indices.clone();
    let n = scrambled.len();
    for i in 0..n {
        let j = (i * 7919 + 104_729) % n;
        scrambled.swap(i, j);
    }

    let before = analyze_acmr(&scrambled, terrain.positions.len());
    let opt_vcache = optimize_mesh_vertex_cache(&scrambled, terrain.positions.len());
    let after = analyze_acmr(&opt_vcache, terrain.positions.len());
    assert!(
        after.acmr < before.acmr * 0.5,
        "expected sharp ACMR reduction: before={} after={}",
        before.acmr,
        after.acmr
    );
    assert!(after.atvr < before.atvr);

    let overdraw_opt = optimize_mesh_overdraw(&opt_vcache, &terrain.positions, 1.05);
    assert_eq!(overdraw_opt.len(), opt_vcache.len());

    let (p, nm, col, idx) = optimize_mesh_pipeline(
        &terrain.positions,
        &terrain.normals,
        &terrain.colors,
        &scrambled,
    );
    assert_eq!(p.len(), terrain.positions.len());
    assert_eq!(nm.len(), terrain.normals.len());
    assert_eq!(col.len(), terrain.colors.len());
    assert_eq!(idx.len(), scrambled.len());
}

#[test]
fn meshopt_qem_simplify_and_meshlets() {
    let ico = SourceMesh::icosphere(4, 5.0);
    let target_tris = ico.indices.len() / 4;
    let simp = simplify_qem(&ico.positions, &ico.indices, target_tris, 0.1, false);
    assert!(!simp.indices.is_empty());
    assert!(simp.indices.len() <= target_tris + 32);

    // Verify locked vertices remain referenced in locked QEM simplification.
    let mut locks = vec![false; ico.positions.len()];
    locks[0] = true;
    locks[1] = true;
    let locked_simp = simplify_qem_with_locks(
        &ico.positions,
        &ico.indices,
        &locks,
        ico.indices.len() / 2,
        0.25,
        false,
        false,
    );
    let has_v0 = locked_simp.indices.iter().any(|t| t.contains(&0));
    let has_v1 = locked_simp.indices.iter().any(|t| t.contains(&1));
    assert!(has_v0 && has_v1, "locked vertices must survive simplification");

    // Meshlet builder respects bounds and preserves all triangles.
    let batch = build_meshlets(&ico.positions, &ico.indices, 128, 128, 0.25);
    assert!(!batch.descriptors.is_empty());
    let total_tris: u32 = batch.descriptors.iter().map(|d| d.triangle_count).sum();
    assert_eq!(total_tris as usize, ico.indices.len());
    for d in &batch.descriptors {
        assert!(d.vertex_count <= 128);
        assert!(d.triangle_count <= 128);
        assert!(d.radius > 0.0 && d.radius.is_finite());
    }
}
