--!strict
-- What the bay looks like: its layers, the lake, the air and the light.
ground.add_layer({ name = "Turf", texture = "textures/turf.jpg", normal = "textures/turf_normal.jpg", tile = 2.4, color = { 0.8, 0.86, 0.5 }, roughness = 0.95 })
ground.add_layer({ name = "Earth", texture = "textures/earth.jpg", normal = "textures/earth_normal.jpg", tile = 2, color = { 0.95, 0.88, 0.74 }, roughness = 0.95 })
ground.add_layer({ name = "Shore", material = "materials/shore.bsmat", tile = 2.2 })
ground.add_layer({ name = "Rock", material = "materials/shore.bsmat", tile = 9, color = { 0.95, 0.9, 0.85 } })
-- Bare earth where it is steep, and rock where it is steepest.
ground.paint_by_shape({ layer = "Earth", slope = { 41, 90 }, slope_fade = 9, height = { 2.4, 200 }, wobble = 0.6 })
ground.paint_by_shape({ layer = "Rock", slope = { 50, 90 }, slope_fade = 5, height = { 2.4, 200 }, wobble = 0.4 })
ground.paint_by_shape({ layer = "Shore", height = { -20, 0.55 }, height_fade = 0.5, wobble = 0.35 })

object.create({ name = "Lake", at = { 0, 0, -120 }, water = {
	kind = "lake", size = { 512, 300 }, deep = 9, color = { 0.012, 0.035, 0.04 }, clear = 3.5, foam = 0.35,
	waves = { height = 0.14, length = 5, to = 160 },
} })
world.change({
	wind = { 1.6, 0, 1.1 },
	sky = { ambient = 0.42, bounce = 1, air = { dust = 1.8, clouds = 0.24, above = 600 } },
	sun = { direction = { 0.62, -0.42, 0.42 }, color = { 1, 1, 1 }, intensity = 4.2, shadows = true },
	mist = { density = 0.0012, height = 14 },
	finish = { exposure = 1.15, bloom = 0.06, vignette = 0.12 },
	navigation = { { radius = 0.4, height = 1.8, climb = 0.3, slope = 38 } },
	look = { curve = "natural", adapt = 0.6, even = { 0.1, 0.15 } },
})
