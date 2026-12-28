--!strict
-- The colours of the place: dark beams, grey boards, warm plaster, a rusty roof, a light shore.
for name, one in {
	beams = { from = "planks", tint = { 0.4, 0.35, 0.31, 1 }, dirt = 0.5 },
	boards = { from = "planks", tint = { 0.92, 0.98, 1.02, 1 }, dirt = 0.55 },
	deck = { from = "planks", tint = { 0.78, 0.78, 0.78, 1 }, dirt = 0.45 },
	warm_plaster = { from = "plaster", tint = { 1.0, 0.86, 0.66, 1 }, dirt = 0.5 },
	shore = { from = "gravel", tint = { 1.55, 1.42, 1.2, 1 } },
	sheet = { from = "rusty_metal", metal = { 0.3, 0.27, 0.23, 1 }, ["rust color"] = { 0.105, 0.045, 0.022, 1 }, rust = 0.86, scale = 0.7 },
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
