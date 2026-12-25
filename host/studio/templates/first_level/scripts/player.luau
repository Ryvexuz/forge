--!strict
-- Walks with the keyboard or a gamepad, runs, and jumps.
local settings = parameters({ speed = 4, run_speed = 7, jump_speed = 5 })
local state = persist({ jump = false })

local DOWN = vector.create(0, -1, 0)

local function on_ground(): boolean
	-- From the middle of the body to just below its feet.
	return world.raycast(entity.position, DOWN, 1, entity) ~= nil
end

function frame_update(_dt: number)
	if input.pressed("jump") then
		state.jump = true
	end
end

function fixed_update(_dt: number)
	local way = vector.create(input.value("move_x"), 0, input.value("move_z"))
	if vector.magnitude(way) > 1 then
		way = vector.normalize(way)
	end
	local running = input.value("run") > 0.5
	local velocity = way * (if running then settings.run_speed else settings.speed)

	if vector.magnitude(velocity) < 0.1 then
		entity:play_animation("idle", { loop = true, blend = 0.2 })
	else
		entity:look_at(entity.position + velocity)
		-- The clip was made for 3 metres per second.
		local pace = vector.magnitude(velocity) / 3
		entity:play_animation("walk", { loop = true, speed = pace, blend = 0.15 })
	end

	local fall = entity.velocity.y
	if state.jump and on_ground() then
		fall = settings.jump_speed
	end
	state.jump = false
	entity.velocity = velocity + vector.create(0, fall, 0)
end
