// As `shown_in`, where a pass may have looked for it already: on all of a surface that is `smooth_all_over`, and on
// others where a decal makes them so.
fn shown_on(clip: vec4<f32>, pos: vec3<f32>, face: vec3<f32>, normal: vec3<f32>, dir: vec3<f32>, view: vec3<f32>,
    roughness: f32, once: vec3<f32>, smooth_all_over: bool) -> Shown {
    var found = vec4<f32>(0.0);
    var told = false;
    if (!lacks(GLANCES) && (smooth_all_over || (!lacks(DECALS) && roughness < GLANCE_ROUGH))) {
        found = glanced(clip, normal, roughness);
        told = smooth_all_over || found.w > 0.01;
    }
    if (!told) {
        return shown_in(pos, face, dir, view, roughness, once);
    }
    let most = max(once.r, max(once.g, once.b));
    let sharp = (1.0 - smoothstep(0.8 * GLANCE_ROUGH, GLANCE_ROUGH, roughness)) * smoothstep(0.015, 0.035, most);
    var out = Shown(Mirrored(found.rgb, found.w * sharp * g.mirrors.x, 1.0, FARTHEST), Sighted(vec4<f32>(0.0), 0.0), 0.0);
    if (is_bounced() && out.scene.share < 1.0) {
        out.share = by_sight(roughness, most);
        if (out.share > 0.01) {
            out.sight = sighted(pos, face, dir, view);
        }
    }
    return out;
}
