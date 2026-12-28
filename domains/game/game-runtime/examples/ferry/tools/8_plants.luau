--!strict
-- Woods on the slopes, bushes and nettles at their edge, grass and flowers around the landing.
-- Pines grow in groups of different heights, thinly where it is high, and not at all on the tops.
plant.add({ name = "Pine", model = "models/pine.glb", every = 6, size = { 0.5, 1.6 }, slope = { 0, 40 }, heights = { 3.4, 40 }, groups = 38, gaps = 0.46, sink = 0.15, color = { 0.62, 0.6, 0.56 }, varied = 0.34, sway = 0.8, reach = 900, shadows = true, solid = { radius = 0.24, height = 6 } })
plant.add({ name = "SmallPine", model = "models/pine.glb", every = 9, size = { 0.28, 0.75 }, slope = { 0, 46 }, heights = { 3, 62 }, groups = 24, gaps = 0.55, sink = 0.1, color = { 0.58, 0.62, 0.52 }, varied = 0.3, sway = 0.8, reach = 700, shadows = true, solid = { radius = 0.16, height = 3 } })
plant.add({ name = "Birch", model = "models/birch.glb", every = 7, size = { 0.5, 1.35 }, slope = { 0, 38 }, heights = { 1.7, 30 }, groups = 34, gaps = 0.5, sink = 0.1, color = { 0.74, 0.76, 0.58 }, varied = 0.18, sway = 1.2, reach = 700, shadows = true, solid = { radius = 0.2, height = 5 } })
plant.add({ name = "Oak", model = "models/oak.glb", every = 11, size = { 0.6, 1.2 }, slope = { 0, 32 }, heights = { 2.6, 22 }, groups = 44, gaps = 0.62, sink = 0.12, color = { 0.7, 0.72, 0.54 }, varied = 0.24, sway = 1, reach = 800, shadows = true, solid = { radius = 0.36, height = 4 } })
plant.add({ name = "YoungFir", model = "models/fir_young.glb", every = 8, size = { 0.6, 2 }, slope = { 0, 40 }, heights = { 2.2, 60 }, groups = 14, gaps = 0.65, varied = 0.2, sway = 0.4, reach = 120, shadows = true })
plant.add({ name = "Bush", model = "models/bush.glb", every = 3.4, size = { 0.35, 1.5 }, slope = { 0, 40 }, heights = { 1.5, 60 }, groups = 15, gaps = 0.76, sink = 0.05, color = { 0.72, 0.76, 0.6 }, varied = 0.25, sway = 0.8, reach = 200, shadows = true })
plant.add({ name = "Nettles", model = "models/nettles.glb", on = "Meadow", every = 3, size = { 0.7, 1.3 }, heights = { 1.3, 60 }, groups = 8, gaps = 0.72, leans = 0.3, varied = 0.2, sway = 0.7, reach = 70 })
plant.add({ name = "Flower", model = "models/flower.glb", on = "Turf", every = 0.7, size = { 0.8, 1.3 }, slope = { 0, 30 }, heights = { 1, 40 }, groups = 5, gaps = 0.62, leans = 0.3, varied = 0.1, sway = 0.6, reach = 45 })
-- Several kinds of grass: short on the turf, with fine and with dead blades between; high in the meadow, in
-- clumps that are not all the same, with dry stalks over it; and what comes up at the sides of the road.
plant.add({ name = "Grass", on = "Turf", every = 0.105, size = { 0.07, 0.19 }, color = { 0.2, 0.29, 0.08 }, varied = 0.4, reach = 60, slope = { 0, 45 } })
plant.add({ name = "Tufts", on = "Turf", every = 0.13, size = { 0.16, 0.34 }, color = { 0.27, 0.33, 0.1 }, varied = 0.4, groups = 2.6, gaps = 0.6, reach = 60, slope = { 0, 45 } })
plant.add({ name = "Withered", on = "Turf", every = 0.24, size = { 0.1, 0.27 }, color = { 0.42, 0.35, 0.16 }, varied = 0.3, groups = 4, gaps = 0.42, reach = 40, slope = { 0, 45 } })
plant.add({ name = "MeadowGrass", on = "Meadow", every = 0.12, size = { 0.2, 0.52 }, color = { 0.27, 0.34, 0.11 }, varied = 0.42, sway = 1.3, reach = 70, slope = { 0, 45 } })
plant.add({ name = "Clumps", on = "Meadow", every = 0.13, size = { 0.45, 0.85 }, color = { 0.31, 0.35, 0.13 }, varied = 0.35, groups = 2.2, gaps = 0.7, sway = 1.4, reach = 80, slope = { 0, 45 } })
plant.add({ name = "Stalks", on = "Meadow", every = 0.3, size = { 0.5, 0.95 }, color = { 0.5, 0.4, 0.2 }, varied = 0.3, groups = 5, gaps = 0.45, sway = 1.5, reach = 80, slope = { 0, 45 } })
plant.add({ name = "Wayside", on = "Shore", every = 0.15, size = { 0.05, 0.17 }, color = { 0.27, 0.31, 0.11 }, varied = 0.4, heights = { 1.25, 60 }, groups = 1.6, gaps = 0.5, reach = 40 })
plant.add({ name = "OnEarth", on = "Earth", every = 0.2, size = { 0.06, 0.2 }, color = { 0.29, 0.3, 0.11 }, varied = 0.4, heights = { 1.1, 60 }, groups = 1.8, gaps = 0.55, reach = 40, slope = { 0, 45 } })
plant.add({ name = "Clover", model = "models/clover.glb", on = "Turf", every = 0.27, size = { 0.8, 1.5 }, groups = 3.4, gaps = 0.76, leans = 0.8, varied = 0.25, sway = 0.2, reach = 30, slope = { 0, 40 } })
plant.add({ name = "Reeds", on = "Shore", every = 0.17, size = { 0.7, 1.35 }, color = { 0.26, 0.29, 0.1 }, heights = { -0.55, 0.3 }, groups = 9, gaps = 0.55, sway = 1.3, reach = 110 })
plant.add({ name = "Trunk", model = "models/trunk.glb", every = 24, size = { 0.9, 2 }, slope = { 0, 26 }, heights = { 2.4, 40 }, groups = 40, gaps = 0.45, leans = 1, sink = 0.08, varied = 0.25, reach = 260, shadows = true })
plant.add({ name = "Stump", model = "models/stump.glb", every = 15, size = { 0.6, 1.2 }, slope = { 0, 34 }, heights = { 2, 40 }, groups = 34, gaps = 0.6, leans = 0.3, sink = 0.05, varied = 0.25, reach = 200, shadows = true })
-- Rocks and reeds where the mountains go into the water.
plant.add({ name = "ShoreRock", model = "models/stone_high.glb", every = 4.5, size = { 0.5, 2.3 }, heights = { -0.7, 0.75 }, groups = 22, gaps = 0.35, leans = 0.5, sink = 0.35, varied = 0.3, reach = 420, solid = { radius = 0.8, height = 0.9 } })
plant.add({ name = "Boulder", model = "models/stone_high.glb", every = 17, size = { 0.25, 1 }, slope = { 0, 60 }, groups = 40, gaps = 0.4, leans = 0.6, sink = 0.15, varied = 0.2, reach = 300, solid = { radius = 0.7, height = 0.9 } })
plant.add({ name = "Stone", model = "models/stone_small.glb", on = "Shore", every = 1.1, size = { 0.08, 0.42 }, heights = { -0.8, 1.1 }, groups = 6, gaps = 0.4, leans = 0.8, sink = 0.02, varied = 0.3, reach = 60 })
plant.add({ name = "Pebbles", model = "models/pebbles.glb", on = "Earth", every = 0.9, size = { 0.6, 1.4 }, slope = { 0, 45 }, groups = 5, gaps = 0.35, leans = 1, varied = 0.25, reach = 18 })
plant.add({ name = "Sticks", model = "models/sticks.glb", on = "Earth", every = 2.2, size = { 0.5, 1 }, slope = { 0, 45 }, groups = 7, gaps = 0.45, leans = 1, varied = 0.3, reach = 18 })
plant.add({ name = "Twigs", model = "models/twigs.glb", on = "Turf", every = 3.2, size = { 0.7, 1.2 }, heights = { 3.6, 200 }, leans = 0.9, varied = 0.2, reach = 45 })

-- Nothing tall where people live and walk, and no reeds where the boats go.
local function clear(names: { string }, through: { { number } }, radius: number)
	for _, name in names do
		ground.shape({ tool = "clear_plants", plant = name, through = through, radius = radius, hardness = 0.9, strength = 20, seconds = 1 })
	end
end
local TREES = { "Pine", "SmallPine", "Birch", "Oak", "YoungFir" }
local TALL = { "Pine", "SmallPine", "Birch", "Oak", "YoungFir", "Bush", "Nettles", "Boulder", "Trunk", "Stump" }
clear(TALL, { { 15, 24 }, { 0, 20 }, { -14, 14 } }, 11)
clear(TALL, { { 0, 22 }, { 3.5, 46 }, { 5, 72 }, { 14, 110 }, { 20, 150 } }, 5.5)
-- The way up to the headland, the view from there, and the lamp as it is seen from the lake.
clear(TREES, { { 14, 34 }, { 27, 31 }, { 34, 22 } }, 9)
clear(TREES, { { 26, 8 }, { 38, 8 }, { 48, 10 } }, 13)
clear({ "Bush" }, { { 28, 8 }, { 38, 5 }, { 46, 8 } }, 9)
clear({ "Boulder", "Bush", "Nettles" }, { { 11, 33.4 }, { 19, 34.5 }, { 27, 31 }, { 32, 25 }, { 36, 17 } }, 2.6)
clear(TALL, { { 37, 15 } }, 5)
clear(TALL, { { -5, 7 }, { -14, 4 }, { -24, 4 }, { -33, 1 }, { -38, -14 } }, 3)
clear(TREES, { { -24, 8 }, { -33, 6 } }, 9)
-- The low sun comes in from the west, over the water.
clear(TREES, { { -60, 10 }, { -150, 8 }, { -250, 0 } }, 16)
clear(TREES, { { -24, 40 }, { -70, 34 }, { -130, 26 }, { -250, 16 } }, 17)
-- What is low grows by the layers, so the road and the paths are free of it. Two bare tracks for the wheels, with some
-- grass between them, and the middle of the paths.
local ROAD = { { 14, 110 }, { 9.2, 90 }, { 5, 72 }, { 4.0, 60 }, { 3.5, 48 }, { 2.7, 40 }, { 1.5, 30 }, { 0.75, 23 }, { 0, 16 }, { 0, 10 } }
clear({ "Stone" }, ROAD, 2)
for _, side in { -0.78, 0.78 } do
	local track = {}
	for i, at in ROAD do
		track[i] = { at[1] + side, at[2] }
	end
	clear({ "Wayside" }, track, 0.52)
end
clear({ "Wayside" }, { { 0, 17 }, { 0, 9 } }, 1.8)
clear({ "Wayside" }, { { 2, 30.5 }, { 6, 30.6 }, { 10.6, 27.9 } }, 0.7)
clear({ "OnEarth" }, { { 6, 30.6 }, { 11, 33.4 }, { 19, 34.5 }, { 27, 31 }, { 32, 25 }, { 36, 17 } }, 0.55)
local SPIT = { { 0, 13.5 }, { -5, 7.4 }, { -14, 4.4 }, { -24, 4.4 }, { -32, 3 }, { -36, -6 }, { -38, -13.5 } }
clear({ "OnEarth" }, SPIT, 0.55)
clear({ "Reeds", "ShoreRock" }, SPIT, 1.7)
clear({ "Reeds", "ShoreRock" }, { { 0, 10 }, { 0, -30 } }, 6)
clear({ "ShoreRock" }, { { -30, 7 }, { -14, 5 }, { 0, 6 }, { 14, 6 }, { 24, 8 } }, 9)
clear({ "Reeds", "ShoreRock" }, { { 6.8, 6 }, { 7, -4 }, { -11, 4 }, { -9, -6 } }, 3.4)
-- Nothing grows into the houses.
plant.clear({ places = {
	{ at = { 15, 24 }, radius = 3.4 }, { at = { 13.4, 22.1 }, radius = 2.9 }, { at = { 16.6, 25.9 }, radius = 2.9 },
	{ at = { -14, 14 }, radius = 3.4 }, { at = { -13.3, 16 }, radius = 3.2 }, { at = { -14.7, 12 }, radius = 3.2 },
} })
-- A clearing on the slope behind the landing, so that the wood has gaps.
clear({ "Pine", "SmallPine" }, { { -34, 74 }, { -46, 92 }, { -40, 112 } }, 13)
clear({ "Pine", "SmallPine" }, { { 44, 66 }, { 52, 88 } }, 11)
