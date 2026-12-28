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
put("barrel_03", -8.6, 15.4, 20)
put("barrel_03", -8.9, 14.4, 130)
put("wooden_crate_01", -10.6, 18.4, 5)
put("wooden_crate_01", -10.65, 18.35, 32, 0.52)
put("wooden_crate_01", -9.6, 18.9, 70)
put("WoodenTable_03", -15.6, 15.6, 70, 0.0)
put("bench_vice_01", -15.8, 15.2, 40, 0.79, "none")
put("wooden_bucket_01", -13.4, 20.0, 0)
-- By the house: a stool and a basket at the door, a bucket. A fire with seats by the shore.
put("wooden_stool_01", 13.9, 29.6, 30)
put("wicker_basket_01", 9.6, 25.0, 10)
put("wooden_bucket_01", 14.8, 30.4, 0)
-- Flowers in the boxes at the windows. The house stands at 15, 24 and is turned by -50 degrees.
local turned = math.rad(-50)
for i = 0, 12 do
	local along = if i < 8 then -2.85 + i * 0.185 else 2.68 + (i - 8) * 0.2
	local out = 3.09 + 0.05 * math.noise(i * 2.1, 3)
	table.insert(all, object.create({
		name = "Flower", at = { 15 + along * math.cos(turned) + out * math.sin(turned), 1.42 + 1.17, 24 - along * math.sin(turned) + out * math.cos(turned) },
		turn = { 10 * math.noise(i * 1.3, 4), i * 67, 10 * math.noise(i * 3.1, 8) }, scale = { 0.75, 0.62 + 0.16 * math.noise(i * 1.9, 6), 0.75 },
		model = { file = "models/flower.glb" }, collider = false,
	}).id)
end
put("stone_fire_pit", 9.4, 10.4, 0)
put("wooden_stool_01", 10.9, 11.2, 10)
put("wooden_stool_01", 8.1, 11.5, 80)
-- On the jetty, to the right, where they hide nothing.
put("barrel_03", 2.4, -17.6, 60, 1.45)
put("wooden_crate_01", 2.2, -21.0, 12, 1.45)
put("Lantern_01", 2.2, -21.0, 200, 1.98, "none")

-- Rocks at the foot of the headland and around the end of the spit.
local rocks = {}
for i, rock in {
	{ 24.5, 5.5, 1.5 }, { 27.6, 2.4, 1.1 }, { 31.4, -1.6, 1.9 }, { 35.5, -3.4, 1.3 }, { 40.6, -3.8, 2.2 }, { 45.2, -1.9, 1.4 }, { 49.0, 0.6, 1.7 }, { 52.6, 4.6, 1.2 },
	{ -36.2, -17.6, 1.1 }, { -40.4, -17.9, 1.5 }, { -42.0, -13.6, 0.9 }, { -41.0, -6.2, 0.8 }, { -34.4, -10.6, 0.7 },
} do
	table.insert(rocks, object.create({
		name = "Rock", at = { rock[1], high(rock[1], rock[2]) - 0.2 * rock[3], rock[2] }, turn = { 8 * math.noise(i * 1.3, 2), i * 77, 8 * math.noise(i * 2.1, 5) },
		scale = { 0.62 * rock[3], 0.4 * rock[3], 0.62 * rock[3] }, model = { file = "models/stone_high.glb" }, collider = { shape = "mesh" },
	}).id)
end
object.group({ ids = rocks, name = "Rocks" })

-- The fences at both sides of the road. A row of a path wears one material, and these have two.
local WOOD = { { on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" } }
local ROAD = { { 14, 110 }, { 9.2, 90 }, { 5, 72 }, { 4.0, 60 }, { 3.5, 48 }, { 2.7, 40 }, { 1.5, 30 } }
local function fence(side: number, last: number)
	local pieces = {}
	local left, from = 0, nil :: { number }?
	for i = 1, #ROAD - 1 do
		local ax, az, bx, bz = ROAD[i][1], ROAD[i][2], ROAD[i + 1][1], ROAD[i + 1][2]
		local long = math.sqrt((bx - ax) ^ 2 + (bz - az) ^ 2)
		local along = left
		while along < long do
			local x = ax + (bx - ax) * along / long - side * 3.1 * (bz - az) / long
			local z = az + (bz - az) * along / long + side * 3.1 * (bx - ax) / long
			if z < last then
				return pieces
			end
			local here = { x, high(x, z), z }
			if from then
				local dx, dy, dz = here[1] - from[1], here[2] - from[2], here[3] - from[3]
				local flat = math.sqrt(dx * dx + dz * dz)
				table.insert(pieces, object.create({
					name = "Fence", at = { (here[1] + from[1]) / 2, (here[2] + from[2]) / 2, (here[3] + from[3]) / 2 },
					turn = { 0, math.deg(math.atan2(-dz, dx)), math.deg(math.atan2(dy, flat)) }, scale = { flat / 3, 1, 1 },
					model = { file = "models/fence.glb", materials = WOOD }, collider = { shape = "mesh" },
				}).id)
			end
			from = here
			along += 3
		end
		left = along - long
	end
	return pieces
end
local fences = fence(-1, 36)
for _, id in fence(1, 53) do
	table.insert(fences, id)
end
object.group({ ids = fences, name = "Fences" })
object.group({ ids = all, name = "Things" })
