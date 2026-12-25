--!strict
-- Drives with the keys, shoots, and leaves rubber where its tyres slide.
local settings = parameters({ every = 0.12, spread = 1.2, shown_from = 1.2, whole_at = 5 })
local pause = 0
local shots = 0
local tracks: { [number]: number } = {}

-- Marks go along with what is loose. The ground and the walls stay where they are anyway.
local function mark(decal: string, hit: RayHit)
	decals.place(decal, { at = hit.position, normal = hit.normal, on = hit.entity })
end

local function shoot(ahead: vector)
	shots += 1
	-- A little to all sides, and the same on every computer.
	local side = vector.normalize(vector.cross(ahead, vector.create(0, 1, 0)))
	local up = vector.cross(side, ahead)
	local wide = math.rad(settings.spread) * math.sqrt((shots * 0.618) % 1)
	local round = shots * 2.4
	local way = ahead + side * math.cos(round) * wide + up * math.sin(round) * wide
	local hit = world.raycast(entity.position + vector.create(0, 0.95, 0), way, 200, entity)
	if hit then
		mark("bullet_hole", hit)
		entity:set("holes", (entity:get("holes") or 0) + 1)
	end
end

function control(dt: number)
	entity:drive(-input.value("move_z"), input.value("move_x"), 0, if input.down("hand_brake") then 1 else 0)
	local yaw = (entity:get("yaw") or 0) - input.value("look_x") * 0.0022 - input.value("turn_x") * dt * 2.4
	local pitch = (entity:get("pitch") or -0.08) - input.value("look_y") * 0.0022 - input.value("turn_y") * dt * 1.6
	pitch = math.clamp(pitch, -0.9, 0.5)
	entity:set("yaw", yaw)
	entity:set("pitch", pitch)
	local ahead = vector.create(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch))

	pause = math.max(0, pause - dt)
	if input.down("fire") and pause == 0 then
		pause = settings.every
		shoot(ahead)
	end
	if input.pressed("charge") then
		local hit = world.raycast(entity.position + vector.create(0, 0.95, 0), ahead, 200, entity)
		if hit then
			mark("scorch", hit)
			world.blast(hit.position, 3, 400, 9)
		end
	end
end

function frame_update(_dt: number)
	for number, wheel in entity:wheels() or {} do
		local slides = math.sqrt(wheel.slides_along ^ 2 + wheel.slides_across ^ 2)
		local strength = math.clamp((slides - settings.shown_from) / (settings.whole_at - settings.shown_from), 0, 1)
		if wheel.on_ground and strength > 0 then
			local track = tracks[number] or decals.track("tyre_track")
			tracks[number] = track
			decals.extend(track, wheel.position, wheel.normal, strength)
		elseif tracks[number] then
			decals.finish(tracks[number])
			tracks[number] = nil
		end
	end
end
