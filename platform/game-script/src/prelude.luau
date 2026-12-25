-- Parts of the script API that must be able to pause a task, which only Luau code can.
local task, nav = ...
local yield, isyieldable = coroutine.yield, coroutine.isyieldable

function task.wait(seconds: number?)
	if seconds ~= nil and type(seconds) ~= "number" then
		error("task.wait needs a number of seconds", 2)
	end
	if not isyieldable() then
		error("task.wait only works inside task.spawn, task.delay or task.every", 2)
	end
	yield(seconds or 0)
end

-- The engine's two halves of it, which scripts do not see.
local request, result = nav.request_path, nav.path_result
nav.request_path, nav.path_result = nil, nil

function nav.path_async(from: vector, to: vector, options: { size: string? }?)
	if not isyieldable() then
		error("nav.path_async only works inside task.spawn, task.delay or task.every", 2)
	end
	local ticket = request(from, to, options)
	while true do
		local points, complete = result(ticket)
		if points then
			return points, complete
		end
		yield(0)
	end
end
