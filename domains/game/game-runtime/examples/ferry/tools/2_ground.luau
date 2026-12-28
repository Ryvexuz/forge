--!strict
-- The bay: a shore in the south with a level place for the landing, a lake, and hills around it.
level.rename({ name = "The last ferry" })
world.change({ size = { 512, 160, 512 } })
ground.create({ size = 512 })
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
			local side = soft(42, 120, math.abs(x + 6))
			high += soft(48, 230, inland) * (30 + 16 * math.noise(x / 90, z / 90, 1)) + side * soft(4, 60, inland) * 9
		else
			high = -7.5 * (1 - math.exp(inland / 16))
		end
		-- The other side, and the ends of the lake.
		local far = soft(-150, -250, z + 14 * math.sin(x / 50)) + soft(150, 245, math.abs(x + 12 * math.sin(z / 40))) * soft(30, -40, z)
		high += math.min(far, 1.4) * (52 + 30 * math.noise(x / 75, z / 75, 5) + 7 * math.noise(x / 24, z / 24, 9))
		at += 1
		heights[at] = math.round(high * 100) / 100
	end
end
ground.set_heights({ heights = heights })

