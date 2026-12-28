--!strict
-- What the bay looks like: its layers, the lake, the air and the light.
ground.add_layer({ name = "Turf", material = "materials/turf_ground.bsmat", color = { 0.6, 0.72, 0.4 } })
-- Meadow is where grass stands high and nobody walks. What grows on it is not on the turf.
ground.add_layer({ name = "Meadow", material = "materials/turf_ground.bsmat", color = { 0.55, 0.56, 0.32 } })
ground.add_layer({ name = "Earth", material = "materials/path_ground.bsmat", color = { 0.9, 0.86, 0.8 } })
ground.add_layer({ name = "Shore", material = "materials/shore.bsmat", tile = 2.2 })
ground.add_layer({ name = "Rock", texture = "textures/rock.jpg", normal = "textures/rock_normal.jpg", tile = 13, color = { 0.92, 0.9, 0.86 }, roughness = 0.95 })
-- High grass in large patches.
for i = 0, 210 do
	local around, far = i * 2.39996, 11 * math.sqrt(i + 1.5)
	local x, z = 4 + math.cos(around) * far, 74 + math.sin(around) * far
	if z > 14 and math.noise(x / 26, z / 26, 41) > -0.08 then
		local wide = 5.5 + 4 * math.noise(x / 9, z / 9, 43)
		ground.shape({ tool = "paint", layer = "Meadow", amount = 1, through = { { x, z }, { x + 5 * math.noise(i * 1.7, 3), z + 5 * math.noise(i * 2.3, 5) } }, radius = wide, hardness = 0.35, strength = 9, seconds = 1 })
	end
end
-- Bare earth where it is steep, and rock where it is steeper and high up.
ground.paint_by_shape({ layer = "Earth", slope = { 34, 90 }, slope_fade = 8, height = { 2.4, 200 }, wobble = 0.6 })
ground.paint_by_shape({ layer = "Rock", slope = { 36, 90 }, slope_fade = 7, height = { 0.9, 200 }, wobble = 0.5 })
ground.paint_by_shape({ layer = "Rock", height = { 44, 200 }, height_fade = 14, wobble = 0.7 })
ground.paint_by_shape({ layer = "Shore", height = { -20, 0.55 }, height_fade = 0.5, wobble = 0.35 })

object.create({ name = "Lake", at = { 0, 0, -120 }, water = {
	kind = "lake", size = { 512, 300 }, deep = 9, color = { 0.012, 0.035, 0.04 }, clear = 3.5, foam = 0.35,
	waves = { height = 0.1, length = 4, to = 160 },
} })
world.change({
	wind = { 1.3, 0, 0.9 },
	sky = { ambient = 0.6, bounce = 1, mirrors = 1, air = { dust = 1.1, clouds = 0.2, ice = 0.35, above = 600, stars = 0, moon = { size = 1.4, full = true } } },
	-- A low sun over the open end of the lake.
	sun = { direction = { 0.96, -0.155, 0.17 }, color = { 1, 1, 1 }, intensity = 4.2, shadows = true },
	mist = { density = 0.0016, height = 12 },
	finish = { exposure = 1.1, bloom = 0.07, vignette = 0.12 },
	navigation = { { radius = 0.4, height = 1.8, climb = 0.3, slope = 38 } },
	look = { curve = "natural", adapt = 0.6, even = { 0.12, 0.15 } },
})
