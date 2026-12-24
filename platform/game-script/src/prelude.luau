-- Parts of the script API that must be able to pause a task, which only Luau code can.
local task = ...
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
