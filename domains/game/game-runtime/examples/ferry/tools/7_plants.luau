--!strict
-- Woods on the slopes, bushes and nettles at their edge, grass and flowers around the landing.
plant.add({ name = "Pine", model = "models/pine.glb", every = 6.2, size = { 0.75, 1.35 }, slope = { 0, 52 }, heights = { 3.4, 200 }, groups = 70, gaps = 0.2, sink = 0.15, color = { 0.62, 0.6, 0.56 }, varied = 0.2, sway = 0.8, reach = 900, shadows = true, solid = { radius = 0.24, height = 6 } })
plant.add({ name = "Birch", model = "models/birch.glb", on = "Turf", every = 9, size = { 0.7, 1.2 }, slope = { 0, 38 }, heights = { 1.7, 26 }, groups = 40, gaps = 0.55, sink = 0.1, color = { 0.74, 0.76, 0.58 }, varied = 0.15, sway = 1.2, reach = 700, shadows = true, solid = { radius = 0.2, height = 5 } })
plant.add({ name = "YoungFir", model = "models/fir_young.glb", on = "Turf", every = 8, size = { 0.6, 2 }, slope = { 0, 40 }, heights = { 2.2, 60 }, groups = 14, gaps = 0.65, varied = 0.2, sway = 0.4, reach = 120, shadows = true })
plant.add({ name = "Bush", model = "models/bush.glb", on = "Turf", every = 5, size = { 0.6, 1.4 }, slope = { 0, 40 }, heights = { 1.5, 60 }, groups = 13, gaps = 0.6, sink = 0.05, color = { 0.72, 0.76, 0.6 }, varied = 0.25, sway = 0.8, reach = 200, shadows = true })
plant.add({ name = "Nettles", model = "models/nettles.glb", on = "Turf", every = 3, size = { 0.7, 1.3 }, heights = { 1.3, 60 }, groups = 8, gaps = 0.72, leans = 0.3, varied = 0.2, sway = 0.7, reach = 70 })
plant.add({ name = "Flower", model = "models/flower.glb", on = "Turf", every = 0.6, size = { 0.8, 1.3 }, slope = { 0, 30 }, heights = { 1, 40 }, groups = 5, gaps = 0.62, leans = 0.3, varied = 0.1, sway = 0.6, reach = 45 })
plant.add({ name = "Grass", on = "Turf", every = 0.13, size = { 0.12, 0.34 }, color = { 0.32, 0.4, 0.12 }, varied = 0.35, reach = 60, slope = { 0, 45 } })
plant.add({ name = "Reeds", on = "Shore", every = 0.17, size = { 0.7, 1.35 }, color = { 0.26, 0.29, 0.1 }, heights = { -0.55, 0.3 }, groups = 9, gaps = 0.55, sway = 1.3, reach = 110 })
plant.add({ name = "Boulder", model = "models/stone_high.glb", every = 19, size = { 0.25, 1 }, slope = { 0, 60 }, groups = 40, gaps = 0.4, leans = 0.6, sink = 0.15, varied = 0.2, reach = 300, solid = { radius = 0.7, height = 0.9 } })
plant.add({ name = "Stone", model = "models/stone_small.glb", on = "Shore", every = 1.1, size = { 0.08, 0.42 }, heights = { -0.8, 1.1 }, groups = 6, gaps = 0.4, leans = 0.8, sink = 0.02, varied = 0.3, reach = 60 })
plant.add({ name = "Twigs", model = "models/twigs.glb", on = "Turf", every = 3.2, size = { 0.7, 1.2 }, heights = { 3.6, 200 }, leans = 0.9, varied = 0.2, reach = 45 })

-- Nothing tall where people live and walk, and no reeds where the boats go.
local function clear(names: { string }, through: { { number } }, radius: number)
	for _, name in names do
		ground.shape({ tool = "clear_plants", plant = name, through = through, radius = radius, hardness = 0.9, strength = 20, seconds = 1 })
	end
end
local TALL = { "Pine", "Birch", "YoungFir", "Bush", "Nettles", "Boulder" }
clear(TALL, { { -13, 22 }, { 0, 20 }, { 14, 14 } }, 11)
clear(TALL, { { 0, 22 }, { 3.5, 46 }, { 5, 72 }, { 14, 110 }, { 20, 150 } }, 5.5)
clear({ "Grass", "Flower", "Twigs", "Stone" }, { { 0, 13 }, { 1.5, 30 }, { 3.5, 48 }, { 5, 72 } }, 2.1)
clear({ "Reeds" }, { { 0, 10 }, { 0, -30 } }, 5)
clear({ "Reeds" }, { { 7.4, 8 }, { 9, -4 }, { 13, -2 }, { 13, 10 } }, 3.4)
for _, spot in { { -13, 22, 5.6 }, { 14, 14, 5.2 } } do
	clear({ "Grass", "Flower", "Stone" }, { { spot[1], spot[2] } }, spot[3])
end
