-- A steam gun. It turns to machines that it sees and shoots while the furnace gives it steam.
local plan = require("./lib/plan")
local mates = require("./lib/mates")
local state = persist({ prey = nil, look = 0, pause = 0, yaw = 0, pitch = 0 })
local height = vector.create(0, 0.24, 0)

function start()
	state.yaw = entity.rotation.y
end

local function sees(machine)
	local from = entity.position + height
	local way = machine.position + vector.create(0, machine:get("middle") or 0.7, 0) - from
	local hit = world.raycast(from, way, 17, entity.parent)
	return hit and hit.entity == machine, way
end

function fixed_update(dt)
	local rules = mates.rules()
	local heat = rules:get("heat")
	if mates.halted() or heat < plan.cold then
		return
	end
	state.look -= dt
	state.pause -= dt
	if state.look <= 0 then
		state.look = 0.25
		state.prey = mates.nearest("machine", entity.position, 16, function(machine)
			return machine:get("hp") > 0 and (sees(machine))
		end)
	end
	local prey = state.prey
	if not prey or not prey.valid or prey:get("hp") <= 0 then
		-- Looks around.
		state.yaw += 14 * dt
		entity.rotation = vector.create(0, state.yaw, 0)
		return
	end
	local way = prey.position + vector.create(0, prey:get("middle") or 0.7, 0) - entity.position - height
	local turn = mates.turn(state.yaw, mates.yaw(way))
	state.yaw += math.clamp(turn, -190 * dt, 190 * dt)
	local pitch = math.deg(math.atan2(way.y, vector.magnitude(mates.flat(way))))
	entity.rotation = vector.create(pitch, state.yaw, 0)
	if math.abs(turn) < 6 and state.pause <= 0 then
		state.pause = if heat > plan.hot then 0.24 else 0.40
		local ahead = mates.unit(way)
		local muzzle = entity.position + height + ahead * 1.2
		entity:play_animation("fire", { blend = 0 })
		effects.play("muzzle", { at = muzzle, direction = ahead })
		effects.play("tracer", { at = muzzle, direction = ahead })
		effects.play("sparks", { at = entity.position + height + way - ahead * 0.4, direction = -ahead, amount = 0.6 })
		audio.play("steam_shot", { at = muzzle })
		prey:send("hit", { amount = 7 * plan.fire(heat), at = prey.position + vector.create(0, 1, 0), from = entity.position })
	end
end
