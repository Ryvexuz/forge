--!strict
-- What the bay looks like: its layers, the lake, the air and the light.
ground.add_layer({ name = "Turf", texture = "textures/turf.jpg", normal = "textures/turf_normal.jpg", tile = 2.4, color = { 0.8, 0.86, 0.5 }, roughness = 0.95 })
ground.add_layer({ name = "Earth", texture = "textures/earth.jpg", normal = "textures/earth_normal.jpg", tile = 2, color = { 0.95, 0.88, 0.74 }, roughness = 0.95 })
ground.add_layer({ name = "Shore", material = "materials/shore.bsmat", tile = 2.2 })
ground.add_layer({ name = "Rock", texture = "textures/rock.jpg", normal = "textures/rock_normal.jpg", tile = 13, color = { 0.92, 0.9, 0.86 }, roughness = 0.95 })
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
	sky = { ambient = 0.6, bounce = 1, mirrors = 1, air = { dust = 1.1, clouds = 0.2, above = 600, stars = 0 } },
	-- A low sun over the open end of the lake.
	sun = { direction = { 0.96, -0.155, 0.17 }, color = { 1, 1, 1 }, intensity = 4.2, shadows = true },
	mist = { density = 0.0016, height = 12 },
	finish = { exposure = 1.1, bloom = 0.07, vignette = 0.12 },
	navigation = { { radius = 0.4, height = 1.8, climb = 0.3, slope = 38 } },
	look = { curve = "natural", adapt = 0.6, even = { 0.12, 0.15 } },
})
