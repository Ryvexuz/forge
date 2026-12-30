-- A steam gun. It turns to machines that it sees and shoots, the faster the hotter the furnace is.
local plan = require("./lib/plan")
local mates = require("./lib/mates")
local state = persist({ prey = nil, look = 0, pause = 0, leak = 0, yaw = 0, pitch = 0, site = nil, level = 0 })
local height = vector.create(0, 0.24, 0)
local reach = 22

function start()
	state.yaw = entity.rotation.y
	state.site = mates.nearest("site", entity.position, 1)
end

local function sees(machine)
	local from = entity.position + height
	local way = machine.position + vector.create(0, machine:get("middle") or 0.7, 0) - from
	local hit = world.raycast(from, way, reach + 1, entity.parent)
	return hit and hit.entity == machine, way
end

-- Without enough steam it hangs its head and hisses, so that everybody sees what is wrong with it.
local function starve(dt, heat)
	state.leak -= dt
	if state.leak <= 0 then
		state.leak = 0.7 + heat / 25
		effects.play("steam", { at = entity.position + vector.create(0, 0.1, 0), amount = 0.5 })
	end
end

function fixed_update(dt)
	local heat = mates.rules():get("heat")
	if mates.halted() then
		return
	end
	local level = state.site and state.site:get("level") or 1
	if level ~= state.level then
		state.level = level
		entity.scale = vector.one * (1 + 0.14 * (level - 1))
	end
	local rate = plan.steam(heat)
	if heat < plan.cold then
		starve(dt, heat)
	end
	if rate == 0 then
		state.pitch += (-32 - state.pitch) * (1 - math.exp(-dt * 1.5))
		entity.rotation = vector.create(state.pitch, state.yaw, 0)
		return
	end
	state.look -= dt
	state.pause -= dt
	if state.look <= 0 then
		state.look = 0.25
		state.prey = mates.nearest("machine", entity.position, reach, function(machine)
			return machine:get("hp") > 0 and (sees(machine))
		end)
	end
	local prey = state.prey
	if not prey or not prey.valid or prey:get("hp") <= 0 then
		-- Looks around.
		state.yaw += 14 * dt
		state.pitch += -state.pitch * (1 - math.exp(-dt * 3))
		entity.rotation = vector.create(state.pitch, state.yaw, 0)
		return
	end
	local way = prey.position + vector.create(0, prey:get("middle") or 0.7, 0) - entity.position - height
	local turn = mates.turn(state.yaw, mates.yaw(way))
	state.yaw += math.clamp(turn, -240 * dt, 240 * dt)
	state.pitch = math.deg(math.atan2(way.y, vector.magnitude(mates.flat(way))))
	entity.rotation = vector.create(state.pitch, state.yaw, 0)
	if math.abs(turn) < 6 and state.pause <= 0 then
		state.pause = 1 / rate
		local ahead = mates.unit(way)
		local muzzle = entity.position + height + ahead * 1.2
		entity:play_animation("fire", { blend = 0 })
		effects.play("muzzle", { at = muzzle, direction = ahead })
		effects.play("tracer", { at = muzzle, direction = ahead })
		effects.play("sparks", { at = entity.position + height + way - ahead * 0.4, direction = -ahead, amount = 0.6 })
		audio.play("steam_shot", { at = muzzle })
		prey:send("hit", { amount = plan.gun_harm[level], at = prey.position + vector.create(0, 1, 0), from = entity.position, steam = true })
	end
end
