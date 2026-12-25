-- Lamp oil. Hurts all that stand near, machines more than people.
local mates = require("./lib/mates")
local state = persist({ hp = 20, fuse = -1 })

function fixed_update(dt)
	if state.fuse > 0 then
		state.fuse -= dt
		if state.fuse <= 0 then
			local at = entity.position + vector.create(0, 0.5, 0)
			effects.play("boom", { at = at, size = 1.8, amount = 1.4 })
			audio.play("big_boom", { at = at, volume = 0.7 })
			mates.splash(at, 5, 34, 150)
			world.blast(at, 4, 2400, 9)
			for _, other in world.find_all("barrel") do
				if other ~= entity and vector.magnitude(other.position - entity.position) < 4 then
					other:send("hit", { amount = 100 })
				end
			end
			entity:destroy()
		end
	end
end

function on_event(name, data)
	if name == "hit" and state.fuse < 0 then
		state.hp -= data.amount
		if state.hp <= 0 then
			state.fuse = 0.25
			effects.play("wind_up", { at = entity.position + vector.create(0, 1.05, 0) })
			audio.play("wind_up", { at = entity.position })
		end
	end
end
