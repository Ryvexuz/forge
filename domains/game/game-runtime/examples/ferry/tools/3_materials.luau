--!strict
-- The colours of the place. The grain of a post goes up, and that of a beam along it.
for name, one in {
	beams = { from = "planks", tint = { 0.5, 0.44, 0.39, 1 }, dirt = 0.35, scale = 4, relief = 0.6 },
	posts = { from = "planks", tint = { 0.5, 0.44, 0.39, 1 }, dirt = 0.35, scale = 4, relief = 0.6, turn = 1 },
	boards = { from = "planks", tint = { 1.5, 0.46, 0.34, 1 }, dirt = 0.5, turn = 1, scale = 1.3 },
	deck = { from = "planks", tint = { 0.82, 0.8, 0.78, 1 }, dirt = 0.45 },
	warm_plaster = { from = "plaster", tint = { 1.0, 0.86, 0.64, 1 }, dirt = 0.3, foot = 0.7 },
	shore = { from = "gravel", tint = { 1.4, 1.28, 1.1, 1 } },
	sheet = { from = "rusty_metal", metal = { 0.3, 0.27, 0.23, 1 }, ["rust color"] = { 0.105, 0.045, 0.022, 1 }, rust = 0.86, scale = 0.7 },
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
