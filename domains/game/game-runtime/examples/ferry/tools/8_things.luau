--!strict
-- What people have left standing around.
local function high(x: number, z: number): number
	return ground.height({ at = { { x, z } } }).heights[1]
end
local all: { number } = {}
local function put(name: string, x: number, z: number, turn: number, up: number?, shape: string?, tilt: { number }?)
	local id = object.create({
		name = (name:gsub("_01$", ""):gsub("_0%d$", "")), at = { x, (up or 0) + (if up and up > 1 then 0 else high(x, z)), z },
		turn = if tilt then tilt else { 0, turn, 0 },
		model = { file = `scans/{name}/{name}_1k.gltf` },
		collider = if shape == "none" then false else { shape = shape or "box" },
	}).id
	table.insert(all, id)
	return id
end
-- By the shed: barrels, crates, and the bench with the vice inside.
put("barrel_03", 9.6, 17.4, 20)
put("barrel_03", 9.3, 16.5, 130)
put("wooden_crate_01", 10.0, 11.6, 5)
put("wooden_crate_01", 9.9, 11.55, 32, 0.52)
put("wooden_crate_01", 10.4, 10.4, 70)
put("WoodenTable_03", 15.9, 12.5, 82, 0.0)
put("bench_vice_01", 15.8, 11.9, 60, 0.79, "none")
put("wooden_bucket_01", 12.4, 17.0, 0)
put("wooden_ladder", 17.9, 14.6, 0, 0.0, "none", { 0, 80, 14 })
-- By the house: a stool and a basket on the porch, a fire with seats by the shore.
put("wooden_stool_01", -10.0, 26.6, 30)
put("wicker_basket_01", -13.6, 25.6, 10)
put("wooden_bucket_01", -8.2, 25.6, 0)
put("stone_fire_pit", -8.2, 10.8, 0)
put("wooden_stool_01", -9.6, 11.6, 10)
put("wooden_stool_01", -7.0, 11.9, 80)
-- On the jetty.
put("barrel_03", -2.2, -18.0, 60, 1.45)
put("wooden_crate_01", -2.1, -19.4, 12, 1.45)
put("wicker_basket_01", -1.2, -18.4, 40, 1.45, "none")
put("Lantern_01", -2.1, -19.4, 200, 1.98, "none")
object.group({ ids = all, name = "Things" })
