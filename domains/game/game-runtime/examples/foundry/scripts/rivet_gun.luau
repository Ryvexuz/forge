-- The barrel of a rivet gun glows as hot as it is, on every computer by itself.
local shown = 0

function frame_update()
	local worker = entity.carrier
	local heat = if worker then (worker:get("gun") or 0) / 100 else 0
	if math.abs(heat - shown) > 0.01 or (heat == 0 and shown > 0) then
		shown = heat
		-- What falls out of a hand is still hot for some time.
		entity:set_glow(vector.create(0.80, 0.12, 0.014) * heat * heat, { material = "barrel", seconds = if worker then 0 else 2 })
	end
end
