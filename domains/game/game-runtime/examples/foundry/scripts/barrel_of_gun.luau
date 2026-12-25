-- The barrel of a rivet gun glows as hot as it is, on every computer by itself.
local shown = 0

function frame_update(dt)
	local worker = entity.parent.carrier
	local heat = if worker then (worker:get("gun") or 0) / 100 else 0
	-- What falls out of a hand is still hot for some time.
	local now = if heat > shown then heat else math.max(heat, shown - 0.4 * dt)
	if math.abs(now - shown) > 0.01 or (now == 0 and shown > 0) then
		shown = now
		local glow = shown * shown
		entity:set_glow(if glow > 0 then vector.create(0.80, 0.12, 0.014) * glow else nil)
	end
end
