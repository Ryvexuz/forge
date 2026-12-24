-- Script API of the engine, for editors (luau-lsp: `--definitions=forge.d.luau`).
-- README.md explains the hooks, the order they run in and the rules for replays.

-- Data that events, properties, saved values and kept state can hold: boolean, number, string,
-- vector, Entity, lists, and tables with text keys. No functions.

declare extern type Entity with
	-- Read only: id, valid, name, parent, forward.
	id: number
	-- False once the entity is gone.
	valid: boolean
	name: string
	parent: Entity?
	-- World space, metres.
	position: vector
	-- Degrees around x, y and z.
	rotation: vector
	scale: vector
	-- Direction of -Z, length one.
	forward: vector
	-- Metres per second. Can be set on dynamic, kinematic and character
	-- entities. A character walks at it and jumps when its height part goes up.
	velocity: vector
	function has_tag(self, tag: string): boolean
	-- Reads a free property from the level or an earlier set.
	function get(self, key: string): any
	function set(self, key: string, value: any): ()
	-- Calls on_event of this entity in the next fixed step.
	function send(self, name: string, data: any?): ()
	-- Goes away at the end of this step, together with its children.
	function destroy(self): ()
	function look_at(self, point: vector): ()
	function play_animation(self, clip: string, options: { loop: boolean?, speed: number?, blend: number? }?): ()
end

export type RayHit = { entity: Entity, point: vector, normal: vector, distance: number }
export type Hit = { point: vector, normal: vector, impulse: number }

-- The entity this script belongs to.
declare entity: Entity

-- Declares the parameters a level can set, with defaults. Use `entity` as default for an entity.
declare function parameters<T>(defaults: T): T
-- Declares state that a hot reload keeps.
declare function persist<T>(defaults: T): T

declare world: {
	-- Seconds of fixed steps since the level started.
	time: () -> number,
	-- The entity with this name, the oldest if there are several.
	find: (name: string) -> Entity?,
	find_all: (tag: string) -> { Entity },
	spawn: (
		prefab: string,
		position: vector,
		options: { rotation: vector?, scale: vector?, properties: { [string]: any }? }?
	) -> Entity,
	-- Calls on_event of every scripted entity in the next fixed step.
	broadcast: (name: string, data: any?) -> (),
	-- The nearest solid thing. Skips `ignore` and its children.
	raycast: (origin: vector, direction: vector, distance: number, ignore: Entity?) -> RayHit?,
}

declare audio: {
	play: (
		sound: string,
		options: { at: vector?, volume: number?, pitch: number?, loop: boolean? }?
	) -> number,
	stop: (sound: number) -> (),
}

declare input: {
	value: (action: string) -> number,
	down: (action: string) -> boolean,
	pressed: (action: string) -> boolean,
	released: (action: string) -> boolean,
}

declare ui: {
	-- Position and size are shares of the screen, colours go from 0 to 1.
	text: (
		id: string,
		text: string,
		options: { x: number?, y: number?, size: number?, color: vector?, opacity: number? }?
	) -> (),
	clear: (id: string?) -> (),
	-- The choice arrives as event "menu" with { menu = id, choice = 1, 2, ... }.
	menu: (id: string, title: string, items: { string }) -> (),
	close_menu: (id: string) -> (),
}

declare save: {
	set: (key: string, value: any) -> (),
	get: (key: string, default: any?) -> any,
}

declare game: {
	win: (message: string?) -> (),
	lose: (message: string?) -> (),
	load_level: (name: string) -> (),
	restart: () -> (),
}

declare task: {
	-- Runs now, up to its first task.wait.
	spawn: <A...>(run: (A...) -> ...any, A...) -> number,
	delay: <A...>(seconds: number, run: (A...) -> ...any, A...) -> number,
	-- Runs again and again until it returns false.
	every: (seconds: number, run: () -> ...any) -> number,
	cancel: (task: number) -> boolean,
	-- Pauses the running task. Without a time it goes on in the next step.
	wait: (seconds: number?) -> (),
}

-- Hooks. Define the ones you need as global functions.
declare start: () -> ()
declare fixed_update: (dt: number) -> ()
declare frame_update: (dt: number) -> ()
declare on_trigger_enter: (other: Entity) -> ()
declare on_trigger_exit: (other: Entity) -> ()
declare on_collision: (other: Entity, hit: Hit) -> ()
declare on_event: (name: string, data: any, sender: Entity?) -> ()
declare on_reload: () -> ()
declare on_destroy: () -> ()
