--!strict
-- The colours of the place. The grain of a post goes up, and that of a beam along it.
for name, one in {
	beams = { from = "planks", tint = { 0.5, 0.44, 0.39, 1 }, dirt = 0.35, scale = 4, relief = 0.6 },
	posts = { from = "planks", tint = { 0.5, 0.44, 0.39, 1 }, dirt = 0.35, scale = 4, relief = 0.6, turn = 1 },
	boards = { from = "planks", tint = { 0.92, 0.3, 0.23, 1 }, dirt = 0.75, turn = 1, scale = 1.3, foot = 1.3, wear = 0.6 },
	deck = { from = "planks", tint = { 0.82, 0.8, 0.78, 1 }, dirt = 0.45 },
	warm_plaster = { from = "plaster", tint = { 1.0, 0.86, 0.64, 1 }, dirt = 0.42, foot = 1.6 },
	shore = { from = "gravel", tint = { 1.4, 1.28, 1.1, 1 } },
	-- Dark shingles. Smooth metal would mirror the sky and look like holes in the roof.
	sheet = { from = "roof", tint = { 0.2, 0.21, 0.22, 1 }, dirt = 0.7, scale = 0.8 },
	log = { from = "bark", tint = { 0.8, 0.74, 0.66, 1 }, dirt = 0.6 },
	-- What is on the ferry goes along with it.
	hull = { from = "metal", tint = { 0.022, 0.085, 0.08, 1 }, moves = 1, each_place = 0, dirt = 0.22, wear = 0.2, scale = 1.5 },
	bottom = { from = "metal", tint = { 0.2, 0.045, 0.028, 1 }, moves = 1, each_place = 0, dirt = 0.4, wear = 0.3 },
	white_paint = { from = "metal", tint = { 0.66, 0.62, 0.52, 1 }, moves = 1, each_place = 0, dirt = 0.14, wear = 0.15, scale = 1.5 },
	red_paint = { from = "metal", tint = { 0.27, 0.05, 0.03, 1 }, moves = 1, each_place = 0, dirt = 0.15, wear = 0.15 },
	ferry_deck = { from = "planks", tint = { 0.7, 0.68, 0.64, 1 }, moves = 1, each_place = 0, dirt = 0.5 },
	varnish = { from = "planks", tint = { 0.95, 0.5, 0.26, 1 }, moves = 1, each_place = 0, dirt = 0.1, scale = 2.4 },
	boat_paint = { from = "planks", tint = { 0.42, 0.85, 0.95, 1 }, dirt = 0.5, scale = 0.9 },
} :: { [string]: { [string]: any } } do
	local path = `materials/{name}.bsmat`
	file.create({ kind = "material", path = path, of = `materials/{one.from}.bsmat` })
	for value, to in one do
		if value ~= "from" then
			content.change({ path = path, at = `values.{value}`, to = to })
		end
	end
	file.save({ path = path })
end

-- Pictures on things: what is on the board and the signs, bare ground before doors, ruts and puddles.
-- The puddle is one of the ready-made decals.
for name, one in {
	board = { color = "board.png", size = { 1.56, 1.17 }, depth = 0.12, roughness = 0.9, angle_fade = { 40, 60 } },
	signs = { color = "signs.png", grid = { 1, 3 }, size = { 0.8, 0.2 }, depth = 0.1, roughness = 0.8, angle_fade = { 40, 60 } },
	trodden = { color = "trodden.png", size = { 2.2, 1.8 }, depth = 0.7, roughness = 0.98, angle_fade = { 35, 55 } },
	ruts = { color = "ruts.png", size = { 2.9, 5.2 }, depth = 0.6, roughness = 0.95, angle_fade = { 40, 60 } },
	puddle = {
		color = "puddle.png", normal = "puddle_normal.png", surface = "puddle_surface.png", size = { 2, 2 }, depth = 0.4,
		metallic = 0, roughness = 1, angle_fade = { 15, 30 }, order = -1,
	},
} :: { [string]: { [string]: any } } do
	local path = `decals/{name}.bsdecal`
	one.format, one.version, one.on = "decal", 1, { "world" }
	file.create({ kind = "decal", path = path })
	content.put({ path = path, value = one })
	file.save({ path = path })
end

-- Smoke out of the chimney, and the small flame on the stick that lights the lamps.
for name, value in {
	smoke = { warm_up = 10, emitters = { {
		name = "smoke", rate = 3.2, life = { 6, 9 }, shape = { kind = "cone", angle = 5, radius = 0.08 }, speed = { 0.7, 1.0 },
		gravity = -0.012, drag = 0.35, wind = 0.55, turbulence = { speed = 0.35, size = 2, drift = 0.4 },
		size = { 0.45, 0.65 }, size_over = { { 0, 0.5 }, { 1, 4.2 } }, angle = { 0, 360 }, spin = { -8, 8 },
		color = { { 0.3, 0.29, 0.28, 0.34 }, { 0.42, 0.41, 0.4, 0.34 } },
		color_over = { { 0, 1, 1, 1, 0 }, { 0.05, 1, 1, 1, 1 }, { 0.45, 1, 1, 1, 0.5 }, { 1, 1, 1, 1, 0 } },
		look = { picture = "smoke.png", grid = { 4, 4 }, frames = "any", blend = "alpha", lit = 1, soft = 0.4 },
	} } },
	small_flame = { emitters = { {
		name = "flame", rate = 42, life = { 0.13, 0.24 }, shape = { kind = "sphere", radius = 0.005 }, speed = { 0.02, 0.05 },
		velocity = { 0, { 0.2, 0.34 }, 0 }, drag = 1, wind = 0.02, ["local"] = true,
		size = { 0.035, 0.05 }, size_over = { { 0, 0.8 }, { 0.3, 1 }, { 1, 0.15 } },
		color = { { 1, 0.55, 0.16, 0.9 }, { 1, 0.72, 0.3, 0.9 } }, color_over = { { 0, 1, 1, 1, 1 }, { 1, 1, 0.4, 0.2, 0 } }, glow = 7,
		look = { blend = "add" },
	} } },
} :: { [string]: { [string]: any } } do
	local path = `effects/{name}.bsfx`
	value.format, value.version = "particle-effect", 1
	file.create({ kind = "effect", path = path })
	content.put({ path = path, value = value })
	file.save({ path = path })
end
