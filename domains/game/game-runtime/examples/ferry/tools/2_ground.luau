--!strict
-- The bay: a shore in the south with a level place for the landing, a headland in the east, a spit in the
-- west, a lake, and mountains around it. In the north-west they are low, where the sun goes down.
level.rename({ name = "The last ferry" })
world.change({ size = { 512, 200, 512 } })
ground.create({ size = 512 })
ground.resample({ points = 513 })
local points = ground.read().points
local step = 512 / (points - 1)

local function soft(from: number, to: number, value: number): number
	local t = math.clamp((value - from) / (to - from), 0, 1)
	return t * t * (3 - 2 * t)
end
-- Where the water ends, along x. The landing is in a small bay.
local function shore(x: number): number
	return 2 + 7 * math.sin(x / 41 + 0.4) + 3 * math.sin(x / 17 + 2) - 5 * math.exp(-(x / 26) ^ 2)
end
-- 1 on the crest of a ridge and 0 far below it, `wide` metres apart.
local function ridge(x: number, z: number, wide: number, seed: number): number
	return 1 - math.min(1, math.abs(math.noise(x / wide, z / wide, seed)) * 2.2)
end
-- How far from the spit, a line of stones into the lake.
local function off_spit(x: number, z: number): number
	local ax, az, bx, bz = -32, 6, -38, -15
	local t = math.clamp(((x - ax) * (bx - ax) + (z - az) * (bz - az)) / ((bx - ax) ^ 2 + (bz - az) ^ 2), 0, 1)
	return math.sqrt((x - ax - t * (bx - ax)) ^ 2 + (z - az - t * (bz - az)) ^ 2)
end

local heights = table.create(points * points, 0)
local at = 0
for row = 0, points - 1 do
	local z = row * step - 256
	for column = 0, points - 1 do
		local x = column * step - 256
		local inland = z - shore(x)
		local rough = math.noise(x / 60, z / 60, 3) * 1.4 + math.noise(x / 23, z / 23, 7) * 0.45
		local high
		if inland > 0 then
			-- A beach, a level place behind it, and a slope with woods.
			high = 1.5 * soft(0, 11, inland) + rough * soft(8, 45, inland)
			local side = if x > 0 then soft(50, 125, x) else 0.25 * soft(70, 160, -x)
			high += soft(if x > -30 then 48 else 62, 230, inland) * (28 + 26 * math.noise(x / 78, z / 120, 1) + 7 * math.noise(x / 27, z / 40, 6)) + side * soft(4, 60, inland) * 9
		else
			high = -7.5 * (1 - math.exp(inland / 16))
		end
		-- The headland: rocks towards the lake, and a slope that one can walk up from behind.
		local fine = math.noise(x / 9, z / 9, 11)
		local head = 8.4 * soft(18, 6.5, math.sqrt((x - 38) ^ 2 + (z - 13) ^ 2) + fine * 4)
		local back = 7 * soft(25, 8, math.sqrt((x - 39) ^ 2 + (z - 23) ^ 2) + fine * 2)
		if head > 0 then
			-- Ledges on the side of the lake.
			local ledge = ridge(x, z, 5, 21) * 1.6 * soft(0.5, 3, head) * soft(8, 5, head)
			high = math.max(high, math.min(head + ledge + fine * 0.7, 7.6 + fine * 0.3) - 1)
		end
		if inland > 2 and back > 0 then
			high = math.max(high, back + 0.2)
		end
		-- The spit.
		local spit = soft(7.5, 1.6, off_spit(x, z) + fine * 1.5)
		if spit > 0 then
			high = math.max(high, high + (1.25 - high) * spit)
		end
		-- The other side, and the ends of the lake.
		local far = soft(-150, -250, z + 14 * math.sin(x / 50)) + soft(150, 245, math.abs(x + 12 * math.sin(z / 40))) * soft(30, -40, z)
		if far > 0 then
			local way = math.deg(math.atan2(x, -z - 10)) -- 0 in the north, -90 in the west
			local gap = 1 - 0.93 * math.exp(-(((way + 68) / 17) ^ 4))
			local peak = 34 * math.exp(-(((way - 21) / 13) ^ 2)) + 20 * math.exp(-(((way + 24) / 9) ^ 2)) + 26 * math.exp(-(((way - 66) / 14) ^ 2))
			local crags = 30 * ridge(x, z, 95, 5) + 13 * ridge(x + 40, z, 38, 9) + 5 * ridge(x, z + 9, 14, 2) + 1.6 * math.noise(x / 5, z / 5, 4)
			high += math.min(far, 1.35) * (18 + peak + crags) * gap
		end
		at += 1
		heights[at] = math.round(high * 100) / 100
	end
end
ground.set_heights({ heights = heights })
