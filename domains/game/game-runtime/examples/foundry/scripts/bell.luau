function on_event(name)
	if name == "ring" then
		entity:play_animation("ring")
		audio.play("bell", { at = entity.position + vector.create(0, 2, 0) })
	end
end
