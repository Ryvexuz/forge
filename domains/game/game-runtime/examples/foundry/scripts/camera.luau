-- Looks over the shoulder of whoever plays at this computer.
local mates = require("./lib/mates")
local settings = parameters({ distance = 3.9, side = 0.55, height = 1.58 })
local view = { yaw = nil, pitch = 0, far = 3.9, aside = 0.55, at = nil, shake = 0, wounds = 0, kick = 0, hits = 0 }

function on_event(name, data)
	if name == "shake" then
		view.shake = math.min(1.2, view.shake + data)
	end
end

-- How far the camera can go this way before something solid is in it.
local function clear(from, way, distance, worker)
	local hit = world.raycast(from, way, distance + 0.3, worker)
	return if hit and not mates.is_iron(hit.entity) then math.max(0, hit.distance - 0.3) else distance
end

function frame_update(dt)
	local worker = nil
	for _, one in world.find_all("worker") do
		if net.is_mine(one) then
			worker = one
		end
	end
	if not worker or not worker:get("yaw") or not worker:get("pitch") then
		return
	end
	local yaw, pitch = worker:get("yaw"), worker:get("pitch")
	if not view.yaw then
		view.yaw, view.pitch = yaw, pitch
	end
	-- Steps and pictures do not fall together, so it goes after the worker's look very quickly.
	local share = 1 - math.exp(-dt * 38)
	view.yaw += mates.turn(view.yaw, yaw) * share
	view.pitch += (pitch - view.pitch) * share
	local wounds, hits = worker:get("wounds") or 0, mates.rules():get("hits") or 0
	if wounds ~= view.wounds then
		view.wounds, view.shake = wounds, math.min(1, view.shake + 0.5)
	end
	if hits ~= view.hits then
		view.hits, view.shake = hits, math.min(1, view.shake + 0.18)
	end
	view.shake = math.max(0, view.shake - dt * 2.2)
	local ahead, right = mates.ways(view.yaw, view.pitch)
	local at = worker.position
	view.at = if view.at and vector.magnitude(view.at - at) < 3 then view.at + (at - view.at) * (1 - math.exp(-dt * 26)) else at
	-- From the head to the side and from there back, so that no wall gets between it and the worker.
	local head = view.at + vector.create(0, if worker:get("down") then 1.1 else settings.height, 0)
	local aside = clear(head, right, settings.side, worker)
	view.aside = if aside < view.aside then aside else view.aside + (aside - view.aside) * math.min(1, dt * 5)
	local pivot = head + right * view.aside
	local far = math.max(0.35, clear(pivot, -ahead, settings.distance, worker))
	view.far = if far < view.far then far else view.far + (far - view.far) * math.min(1, dt * 5)
	local t = world.time() * 31
	local shake = view.shake * view.shake * 0.12
	local jolt = right * math.sin(t * 1.3) * shake + vector.create(0, math.sin(t * 1.7) * shake, 0)
	local place = pivot - ahead * view.far + jolt
	entity.position = vector.create(place.x, math.max(0.25, place.y), place.z)
	entity:look_at(entity.position + ahead * 10)
end
