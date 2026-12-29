-- Script API of the engine, for editors (luau-lsp: `--definitions=forge.d.luau`).
-- README.md explains the hooks, the order they run in and the rules for replays.

-- Data that events, properties, saved values and kept state can hold: boolean, number, string,
-- vector, Entity, lists, and tables with text keys. No functions.

declare extern type Entity with
	-- Read only: id, valid, asleep, name, parent, forward.
	id: number
	-- False once the entity is gone, and while the part of the world it is in is not loaded.
	valid: boolean
	-- Whether it is only not loaded. It becomes valid when somebody comes near.
	asleep: boolean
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
	-- Its old height part, entity.velocity.y, leaves falling to physics.
	velocity: vector
	-- Radians per second about the axes of the world.
	spin: vector
	-- True for as long as it stumbles after a push. Read only.
	unsteady: boolean
	-- Kilograms, or nil for what neither falls nor walks. Read only.
	mass: number?
	-- A blow in newton seconds at a point of the world, or through the middle.
	function push(self, impulse: vector, at: vector?): ()
	-- Newtons, for this step only, and newton metres.
	function force(self, force: vector, at: vector?): ()
	function torque(self, torque: vector): ()
	-- What a walker is doing: "idle", "planning", "walking", "arrived", "unreachable" or
	-- "on_link". Read only.
	walking: string
	-- Metres of way a walker still has to go. Read only.
	path_left: number
	-- Walkers only. Sends it to a point or an entity, and returns whether it could set off.
	function walk_to(self, target: vector | Entity, options: WalkOptions?): boolean
	-- Stays within `distance` metres of another entity, usually 2.
	function follow(self, other: Entity, distance: number?, options: { speed: number?, size: string? }?): boolean
	function stop_walking(self): ()
	-- How much of a breakable entity has come apart, from 0 to 1, or nil if it cannot break.
	-- Read only.
	broken: number?
	-- Breakable entities only. Hits it with some newton seconds at a point, or at its own place.
	-- Joints within `reach` metres of that feel it.
	function strike(self, impulse: number, at: vector?, reach: number?): ()
	-- Breaks it into all of its pieces.
	function shatter(self): ()
	-- Degrees of a hinge, metres of a slider, or how far the ends of a rope or spring are apart. Nil
	-- without a joint. Read only.
	joint_position: number?
	-- Newtons that the joint of this entity holds. Read only.
	joint_force: number?
	-- Fastens this entity to another one or to the world, in place of the joint it had. All is at
	-- rest as it stands now. Angles are in degrees, places in the space of this entity.
	function join(self, joint: Joint): ()
	function unjoin(self): ()
	-- Hinges and sliders: keeps a speed in degrees or metres per second, with at most this many
	-- newton metres or newtons. Without a speed it swings freely again.
	function set_motor(self, speed: number?, force: number?): ()
	-- Hinges and sliders: goes to an angle or place and holds it.
	function set_spring(
		self,
		target: number,
		options: { hertz: number?, damping: number?, force: number? }?
	): ()
	-- Vehicles: throttle and steering from -1 to 1, brake and hand brake from 0 to 1. They stay like that.
	-- Without a gear the vehicle changes by itself. With one, -1 is backwards and 0 is none.
	function drive(
		self,
		throttle: number,
		steer: number?,
		brake: number?,
		hand_brake: number?,
		gear: number?
	): ()
	-- How every wheel stands, or nil for what has none.
	function wheels(self): { Wheel }?
	-- Metres per second the way a vehicle faces, or nil for what is none. Read only.
	vehicle_speed: number?
	wheels_on_ground: number?
	-- The gear it is in, 0 without any, and how fast the engine turns, up to about 1. Read only.
	vehicle_gear: number?
	vehicle_engine: number?
	-- Lets a figure with bones fall. `push` is a blow in newton seconds on the limb nearest to `at`, or
	-- on all of it. `stiff`, from 0 to 1 and usually 0, is how firmly its limbs keep to what it plays,
	-- and `soften` the seconds in which that goes away. One that lies there already is only changed.
	function go_limp(self, options: { push: vector?, at: vector?, stiff: number?, soften: number?, protect: boolean? }?): ()
	-- Gives way to a blow where it stands and comes back, on top of what it plays. `stiff` is from 0
	-- to 1, usually 0.4.
	function flinch(self, options: { push: vector, at: vector?, stiff: number?, balance: boolean? }): ()
	-- The limb of its figure that a ray hits first, whatever else is in between, or nil.
	function limb_at(self, origin: vector, direction: vector, distance: number?): LimbHit?
	-- Stands up near to where it lies, and goes back to its animation in some seconds, usually 0.5.
	-- Returns the side it lay on, or nil if it did not lie there or has no room. With `when_free` it
	-- does so by itself as soon as there is room, unless `go_limp` comes before.
	function get_up(self, options: (number | { seconds: number?, when_free: boolean? })?): ("back" | "front")?
	-- Whether it lies or falls without strength. Read only.
	limp: boolean
	-- Moves along with another entity from now on, or with a joint of its figure. `position` and
	-- `rotation` are next to that, and it gets there in some `seconds`, usually at once. With `keep` it
	-- stays where it is. It is not a child of it.
	function attach_to(self, to: Entity, options: { joint: string?, position: vector?, rotation: vector?, keep: boolean?, seconds: number? }?): ()
	-- Lets go. What falls goes on as fast as it was carried.
	function detach(self): ()
	-- What it moves along with. Read only.
	carrier: Entity?
	-- Turns joints, from the trunk outwards, until the last one points at an entity or a place, by up to
	-- `limit` degrees, usually 75. `front` is what points in the figure at rest, usually -z. `joint` and
	-- `position` are next to the entity. nil lets the last joint go again.
	function aim(self, joints: string | {string}, target: (Entity | vector)?, options: { joint: string?, position: vector?, limit: number?, front: vector?, seconds: number? }?): ()
	-- Brings a hand or a foot to an entity or a place, and turns it by `rotation` next to that if it is
	-- given. nil lets go. It gets there and back in some `seconds`, usually 0.25.
	function reach(self, joint: string, target: (Entity | vector)?, options: { joint: string?, position: vector?, rotation: vector?, seconds: number? }?): ()
	-- Where a joint of the figure is in the world, and how it is turned in degrees.
	function joint_place(self, joint: string): (vector, vector)
	-- Plays the cutscene of the level's `sequence` line, or another asset. `from` is seconds from its
	-- beginning, and `roles` names who plays in it besides those of the level.
	function play_sequence(self, options: { sequence: string?, from: number?, speed: number?, roles: { [string]: Entity }? }?): ()
	-- Ends it. With `finish` everything is as if it had played to its end.
	function stop_sequence(self, options: { finish: boolean? }?): ()
	-- Where the cutscene is, or nil if none plays. Another time can be set. Speed 0 lets it stand still.
	sequence_time: number?
	sequence_speed: number?
	-- Read only.
	sequence_length: number?
	-- How long the path of this entity is in metres. nil if it has none.
	function path_length(self): number?
	-- The place after so many metres of its path, the way the path goes there, what is up, and how wide
	-- it is. An open path ends at both ends, a closed one goes round and round.
	function path_at(self, distance: number): (vector?, vector?, vector?, number?)
	-- How many metres along the path the place nearest to `point` is, and how far it is from there.
	function path_nearest(self, point: vector): (number?, number?)
	-- Moves this entity along the path of another one, at `speed` metres per second. It begins `start`
	-- metres from the beginning of the path, or at the place nearest to it. `near` is a tag: it stays
	-- next to the nearest thing with that. `turned` keeps -z along the path, `facing` towards what it is
	-- near. At an end of the path its script gets the event `path_end`.
	function ride(self, path: Entity, options: { speed: number, start: number?, at_end: ("stop" | "again" | "back")?, near: string?, turned: boolean?, facing: boolean? }): ()
	function stop_riding(self): ()
	-- Where it is on the path and how fast it goes, or nil if it does not ride. Both can be set.
	ride_distance: number?
	ride_speed: number?
	-- Whether water carries it, for a character that does not stand on anything. Read only.
	swimming: boolean
	-- The part of it that is below the surface of water, from 0 to 1. Read only.
	submerged: number
	function has_tag(self, tag: string): boolean
	-- Gives it a tag or takes one away, for everybody. `world.find_all` knows at once.
	function add_tag(self, tag: string): ()
	function remove_tag(self, tag: string): ()
	-- Reads a free property from the level or an earlier set.
	function get(self, key: string): any
	function set(self, key: string, value: any): ()
	-- Calls on_event of this entity in the next fixed step, or when it is loaded again.
	function send(self, name: string, data: any?): ()
	-- Runs a call that the script of this entity declares with `calls`, on the server or on the
	-- computers of players. For calls to one player, the player comes before the arguments.
	function call(self, name: string, ...: any): ()
	-- Goes away at the end of this step, together with its children.
	function destroy(self): ()
	-- Something that those with `senses` hear up to so many metres away. Behind a wall it is half as far.
	function make_noise(self, metres: number): ()
	-- Lets one with `senses` know of another one, such as whoever hit it.
	function notice(self, other: Entity): ()
	-- Whom it has noticed, those in sight first. `at` is where they were `ago` seconds ago.
	function sensed(self): { { entity: Entity, seen: boolean, at: vector, ago: number } }
	-- Gives it another mind from the assets of the level. nil lets it stop.
	function use_mind(self, mind: string?): ()
	-- What its mind does right now, to show it while the game is made.
	function doing(self): { string }
	-- Whether it stays loaded wherever the players are.
	function keep_loaded(self, keep: boolean): ()
	function look_at(self, point: vector): ()
	-- Plays a clip of the model. Over an animation graph, a clip without loop gives way to the
	-- graph again at its end.
	function play_animation(self, clip: string, options: { loop: boolean?, speed: number?, blend: number? }?): ()
	-- Goes back to the animation graph, in 0.2 seconds unless said otherwise.
	function stop_animation(self, blend: number?): ()
	-- Gives the animation graph a number or a boolean. Without one, it sets a trigger.
	function animate(self, name: string, value: (number | boolean)?): ()
	-- Sets how much there is of a shape of the model, such as a smile, usually from 0 to 1. Clips
	-- do not change it any more until it is set to nil.
	function set_shape(self, name: string, weight: number?): ()
	-- How much there is of each shape of the model now.
	function shapes(self): { [string]: number }
	-- Whether it is seen, with all that hangs on it: models, lights and effects. It still collides,
	-- and its scripts go on. One that is `hidden` in the level begins with false.
	visible: boolean
	-- Changes its light. What is left out stays, and without a table it is as the level has it.
	-- `color` is linear, `range` in metres.
	function set_light(self, change: LightChange?): ()
	-- Its light as it is now, or nil if it has none.
	function light(self): { on: boolean, color: vector, intensity: number, range: number? }?
	-- Changes its camera. `fov` is upright, in degrees. Things are sharp `focus` metres away, or everywhere at 0,
	-- and the smaller the `stop` of the lens is, the more is blurred elsewhere, from 0.7 to 64.
	function set_camera(self, change: CameraChange?): ()
	-- Its camera as it is now, or nil if it has none.
	function camera(self): { fov: number, focus: number, stop: number }?
	-- Factors for the colours of its model, in linear red, green and blue. Without them it is as
	-- before. `material` is the name of one in the model that alone changes, on top of the rest. It gets
	-- there in some `seconds`, usually at once.
	function set_tint(self, tint: vector?, options: ColorOptions?): ()
	-- Linear light that the surface of its model gives off, besides that of its materials.
	function set_glow(self, glow: vector?, options: ColorOptions?): ()
	-- Puts a material of nodes on its model, `on` one of the materials that the model has or on all
	-- that wear nothing else. "" is for the model's own, and without one it is as the level has it.
	function set_material(self, material: string?, options: { on: string? }?): ()
	-- Gives a parameter of what its model wears another value, and without one that of the material.
	-- One number is also a gray. It gets there in some `seconds`, usually at once.
	function set_material_value(
		self,
		name: string,
		value: (number | vector | { number })?,
		options: { on: string?, seconds: number? }?
	): ()
	-- Changes the effect that the level gave it. What is left out stays, and without a table it is
	-- as the level has it. While `on` is false, no new particles appear.
	function set_effect(self, change: OwnEffectChange?): ()
	-- The state that a machine of the animation graph is in or going to.
	function animation_state(self, machine: string): string?
	-- Lets the next stretch of a clip that the animation graph calls `name` under "warps" end at a
	-- place, looking `facing` degrees about y. `animation_motion` leads there. Without a place it is
	-- as the clip has it again.
	function warp(self, name: string, place: vector?, facing: number?): ()
	-- How the animation graph moves the entity: metres per second in world space, and degrees per
	-- second around the upright axis. For graphs with root motion.
	function animation_motion(self): (vector, number)
end

export type CameraChange = { fov: number?, focus: number?, stop: number? }
export type LightChange = { on: boolean?, color: vector?, intensity: number?, range: number? }
export type ColorOptions = { material: string?, seconds: number? }
export type OwnEffectChange = {
	on: boolean?,
	amount: number?,
	size: number?,
	speed: number?,
	tint: vector?,
	opacity: number?,
}
export type WalkOptions = { speed: number?, arrive: number?, size: string? }
-- See "Joints" in the level format. `kind` is "fixed", "ball", "hinge", "slider", "rope" or
-- "spring".
export type Joint = {
	kind: string,
	-- What it holds, if not this entity, and what to. Without `to` that is the world.
	of: Entity?,
	to: Entity?,
	at: vector?,
	-- Hinges and sliders need one.
	axis: vector?,
	limits: { number }?,
	-- How far a ball joint leans and turns.
	swing: number?,
	twist: { number }?,
	-- Speed and force.
	motor: { number }?,
	-- The angle or place to go to.
	spring: number?,
	-- Where a rope or spring is fastened to the other thing, in the space of this entity.
	end_at: vector?,
	length: number?,
	hertz: number?,
	damping: number?,
	force: number?,
	break_force: number?,
	break_torque: number?,
	-- Whether the two still collide with each other.
	touch: boolean?,
}
export type Wheel = {
	entity: Entity,
	on_ground: boolean,
	-- Of the ground below it, where there is any.
	position: vector?,
	normal: vector?,
	ground: Entity?,
	material: GroundMaterial?,
	-- Newtons.
	load: number,
	-- Metres per second at which its tyre slides.
	slides_along: number,
	slides_across: number,
}
export type RayHit = {
	entity: Entity,
	point: vector,
	-- Of length 1. For a ray that starts within the thing it points back along the ray.
	normal: vector,
	distance: number,
	-- Of the ground, if it hit that.
	material: GroundMaterial?,
}
-- A layer of the ground, as the level describes it. Where layers mix, it is the one there is most of.
export type GroundMaterial = {
	name: string,
	friction: number,
	bounce: number,
	-- How well tyres hold, 1 as on a dry road.
	grip: number,
	-- What a foot sounds like on it, and what hits it, for audio.play.
	step: string?,
	hit: string?,
	-- The effect of what flies up, for effects.play.
	dust: string?,
}
-- `limb` is the name of its joint.
export type LimbHit = { limb: string, point: vector, normal: vector, distance: number }
export type Break = {
	position: vector,
	-- Newton seconds behind it.
	strength: number,
	-- Square metres that came apart.
	area: number,
	-- How much of all joints has given way so far, from 0 to 1.
	share: number,
	-- "impact", "blast", "script", or "load" if it could not carry itself.
	cause: string,
}
export type Hit = {
	point: vector,
	normal: vector,
	impulse: number,
	-- Of the ground, if it hit that.
	material: GroundMaterial?,
}

-- The entity this script belongs to.
declare entity: Entity

-- Declares the parameters a level can set, with defaults. Use `entity` as default for an entity.
declare function parameters<T>(defaults: T): T
-- Declares state that a hot reload keeps, and a part of the world that is not loaded for a while.
declare function persist<T>(defaults: T): T

-- Lists the properties that players see, by entity:get. "owner" is for the entity's owner only.
declare function replicate(keys: { [string]: "all" | "owner" }): ()

export type CallRules = {
	-- "server" is for players to call. The others are for the server to call.
	to: "server" | "owner" | "player" | "all",
	-- "number", "string", "boolean", "vector", "entity" or "table", with ? at the end if it can be nil.
	args: { string }?,
	-- Who may call the server: the owner of the entity, unless this is "anyone".
	from: ("owner" | "anyone")?,
	-- Most calls of one player for one entity. 20 without it, 60 at most.
	per_second: number?,
	-- Longest arguments. 1024 without it, 32768 at most.
	max_bytes: number?,
	-- false: may get lost, but never waits for others.
	reliable: boolean?,
	-- For "server" the player who called comes before the arguments.
	run: (...any) -> (),
}
-- Declares what can be called with entity:call.
declare function calls(rules: { [string]: CallRules }): ()

declare world: {
	-- Seconds of fixed steps since the level started.
	time: () -> number,
	-- The entity with this name, the oldest if there are several.
	find: (name: string) -> Entity?,
	find_all: (tag: string) -> { Entity },
	spawn: (
		prefab: string,
		position: vector,
		-- After `lifetime` seconds it is destroyed.
		options: { rotation: vector?, scale: vector?, properties: { [string]: any }?, lifetime: number? }?
	) -> Entity,
	-- Calls on_event of every scripted entity in the next fixed step.
	broadcast: (name: string, data: any?) -> (),
	-- The nearest solid thing. Skips `ignore` and its children.
	raycast: (origin: vector, direction: vector, distance: number, ignore: Entity?) -> RayHit?,
	-- The layer of the ground at a place, however far above or below it. Nil without layers, beside
	-- the ground and in a hole.
	ground_material: (at: vector) -> GroundMaterial?,
	-- An explosion. Breaks what is breakable within `radius` metres with up to `impulse` newton
	-- seconds, and throws what is loose outwards at up to `speed` metres per second, usually 10.
	blast: (at: vector, radius: number, impulse: number, speed: number?) -> (),
	-- As `entity:make_noise`, from a place. `by` is whom it gives away.
	noise: (at: vector, metres: number, options: { by: Entity? }?) -> (),
	-- For worlds that are loaded in parts. Loads what is within `reach` metres of a place or an
	-- entity as if a player were there, until the same name is given another place or nil.
	load_around: (name: string, center: (Entity | vector)?, reach: number?) -> (),
	-- Whether everything within `reach` metres is loaded, 0 without it.
	is_loaded: (place: vector, reach: number?) -> boolean,
	-- Reads the models of a prefab ahead of time. Returns whether they are there.
	preload: (prefab: string) -> boolean,
	-- Layers are groups of entities that the level names.
	layer: (name: string) -> boolean,
	set_layer: (name: string, on: boolean) -> (),
	-- The next three are about the picture at this computer, so they do not work in `control`.
	-- Places in it are shares of its width and height from the top left corner.
	-- Where a line starts that goes from the camera through a place in the picture, and its
	-- direction, for `raycast`.
	screen_ray: (x: number, y: number) -> (vector, vector),
	-- Where a point of the level is in the picture, which may be outside of it. Nil behind the camera.
	on_screen: (point: vector) -> (number?, number?),
	-- The sun, the sky and the air, within some seconds, so that a day can go by. What is left out is
	-- as in the level, and without anything all is. A new level starts with its own.
	daylight: (
		light: {
			-- The way to the sun. In a sky with air the colours of the sky and the light follow from
			-- how high it stands, and it is night when it is well below the horizon.
			from: vector?,
			color: vector?,
			-- Leave it alone in a sky with air, where a weaker sun makes the evening black.
			strength: number?,
			-- The light that the sky itself gives, as `ambient` in the level.
			sky: number?,
			-- These three only show in a sky with air: how much of it is behind clouds, how much has thin
			-- clouds of ice far above them, and how bright the stars are.
			clouds: number?,
			ice: number?,
			stars: number?,
			-- How dense the mist is, in a level that has some.
			mist: number?,
			-- The moon of a sky with air: its day of the month, from 0 for a new one over 14.8 for a full
			-- one to 29.5, and how strong it shines, 0 for none. By itself it is full and comes up when
			-- the sun sets.
			moon: number?,
			moonlight: number?,
			-- The way to it, instead of the place that follows from its day and the sun.
			moon_from: vector?,
		}?,
		seconds: number?
	) -> (),
	-- How the picture is finished, within some seconds. What is left out is as usual, and without
	-- anything all is. The usual values are 1, 1, 1, 0.05 and 0. A new level starts with them.
	picture: (
		finish: {
			exposure: number?,
			saturation: number?,
			contrast: number?,
			bloom: number?,
			vignette: number?,
			-- From -1 for cold and green to 1 for warm and pink.
			warmth: number?,
			tint: number?,
			-- How far colours go to those in the color table of the level, up to 1.
			table: number?,
			grain: number?,
			fringe: number?,
			-- For what share of the time between two pictures the shutter is open, which blurs what moves.
			shutter: number?,
			-- What the light of dark, middle and bright parts of the picture is multiplied by.
			dark: vector?,
			middle: vector?,
			bright: vector?,
		}?,
		seconds: number?
	) -> (),
}

export type SoundOptions = {
	at: vector?,
	on: Entity?,
	volume: number?,
	pitch: number?,
	loop: boolean?,
	params: { [string]: number }?,
	state: { [string]: string }?,
}

export type MusicOptions = {
	fade: number?,
	sync: ("immediate" | "beat" | "bar" | "grid" | "end")?,
	grid: number?,
	marker: number?,
	stinger: string?,
	everyone: boolean?,
}

export type StingerOptions = {
	sync: ("immediate" | "beat" | "bar" | "grid")?,
	grid: number?,
	volume: number?,
	everyone: boolean?,
}

declare audio: {
	-- Plays a sound asset or an event from a sound bank, optionally at a place or on an entity.
	play: (sound: string, options: SoundOptions?) -> number,
	-- Posts an event from a sound bank (or a plain sound), optionally at a place or on an entity.
	post: (event: string, options: SoundOptions?) -> number,
	-- Stops a playing sound, fading out over `fade` seconds if given.
	stop: (sound: number, fade: number?) -> (),
	-- Sets a numeric parameter globally, or on one playing sound if `sound` is given.
	set_param: (name: string, value: number, sound: number?) -> (),
	-- Sets a switch state globally, or on one playing sound if `sound` is given.
	set_state: (name: string, value: string, sound: number?) -> (),
	-- Starts or switches interactive music (segment, playlist or state). Local unless `everyone = true` on server.
	music: (name: string, options: MusicOptions?) -> (),
	-- Stops interactive music with an optional fade in seconds.
	stop_music: (fade: number?, everyone: boolean?) -> (),
	-- Plays a one-shot musical stinger synced to the current music grid.
	stinger: (sound: string, options: StingerOptions?) -> (),
	-- Sets a mixer bus volume (`master`, `music`, `effects`, `voice`, `interface`) with optional fade.
	bus: (name: string, volume: number, fade: number?) -> (),
	-- Smoothly applies a named mixer snapshot from a sound bank.
	snapshot: (name: string, fade: number?) -> (),
}

export type EffectChange = { amount: number?, size: number?, speed: number?, tint: vector?, opacity: number? }

declare effects: {
	-- Particles from an effect of the level. With `on` they go along with an entity, and `at` and
	-- `direction` are in its space. The effect's up points along `direction`.
	play: (
		effect: string,
		options: {
			at: vector?,
			on: Entity?,
			direction: vector?,
			amount: number?,
			size: number?,
			speed: number?,
			tint: vector?,
			opacity: number?,
		}
	) -> number,
	-- Changes an effect that `play` started. What is left out stays.
	change: (effect: number, change: EffectChange) -> (),
	-- No new particles appear. Those that are there live on.
	stop: (effect: number) -> (),
}

declare decals: {
	-- A mark on what is at a place: bullet holes, burns, blood. `at` and `normal`, which points out of
	-- the surface, are in the level, as `world.raycast` gives them. With `on` it goes along with an
	-- entity, and is gone with it. `turn` is in degrees. `size`, `tint` and `opacity` are times what
	-- the file says, and `seconds` instead of it, 0 for ever.
	place: (
		decal: string,
		options: {
			at: vector,
			normal: vector?,
			on: Entity?,
			turn: number?,
			size: number?,
			tint: vector?,
			opacity: number?,
			seconds: number?,
		}
	) -> number,
	-- Lets a mark or a track fade at once.
	remove: (decal: number) -> (),
	-- A band along the way of a wheel or a foot, for this computer only.
	track: (decal: string, options: { width: number?, tint: vector?, opacity: number? }?) -> number,
	-- Lets a track go on to a place. `strength` is from 0 to 1.
	extend: (track: number, at: vector, normal: vector?, strength: number?) -> (),
	-- Ends a track. It stays as long as its file says.
	finish: (track: number) -> (),
}

-- A tree, a bush or a stone that grows on the ground of the level.
export type PlantFound = {
	-- The name that the level gives its kind.
	kind: string,
	-- Its foot.
	at: vector,
	-- Times the size of its model.
	size: number,
	-- Around the vertical, in degrees.
	turn: number,
}

declare plants: {
	-- What stands within `radius` metres along the ground, the nearest first. With `kind` only plants
	-- of that name. Grass is not told blade by blade.
	near: (at: vector, radius: number, kind: string?) -> { PlantFound },
	-- Takes away what stands there for good, for everybody who plays along and in saved games that keep
	-- the level. Grass goes too, unless `kind` says otherwise. Returns what was there.
	clear: (at: vector, radius: number, kind: string?) -> { PlantFound },
}

export type WaterSpot = {
	-- Of the surface, with its waves.
	height: number,
	-- Metres from the place that was asked for up to the surface. Below 0 above the water.
	depth: number,
	-- Away from the water.
	normal: vector,
	-- How fast the water moves.
	flow: vector,
	-- What is the sea, the lake or the river.
	entity: Entity,
}

declare water: {
	-- The surface above or below a place, or nil if there is none.
	at: (at: vector) -> WaterSpot?,
}

declare input: {
	value: (action: string) -> number,
	down: (action: string) -> boolean,
	pressed: (action: string) -> boolean,
	released: (action: string) -> boolean,
	-- Hides the mouse and keeps it in the window, for games that turn a view with it. Menus and
	-- modal screens get it back for as long as they are open. A new level starts without.
	hold_mouse: (held: boolean) -> (),
	-- Where the pointer is, as shares of the width and height of the picture from its top left
	-- corner. Nil while the game holds the mouse and when it is outside. For one computer only, like
	-- the three below, so not in `control`.
	mouse: () -> (number?, number?),
	-- What the player used last.
	device: () -> "keyboard" | "gamepad",
	-- Whose gamepad it is that was used last, for pictures of its buttons. `other` works but is
	-- unknown. Nil without a gamepad.
	gamepad: () -> ("xbox" | "playstation" | "nintendo" | "other")?,
	-- What drives an action on a device, by default the one that was used last: a name to read, such
	-- as `Left mouse button`, and the control as in `input.toml`, such as `mouse:left`. The names of
	-- buttons are those on the gamepad in use: `pad:south` is `A`, `Cross`, `B` or `Bottom button`.
	controls: (
		action: string,
		device: ("keyboard" | "gamepad")?
	) -> { { label: string, control: string } },
}

-- What `ui.row` and the like take and give back.
type UiPart = { [any]: any }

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

	-- Screens of your own, built from parts. A plain text or number is a part, too, and `false` and
	-- nil are none. docs/SCREENS.md of game-ui lists what parts can have.
	row: (part: UiPart?) -> UiPart,
	column: (part: UiPart?) -> UiPart,
	stack: (part: UiPart?) -> UiPart,
	-- columns = 2
	grid: (part: UiPart?) -> UiPart,
	-- across = false
	scroll: (part: UiPart?) -> UiPart,
	-- Pieces of text, plain or as { text, color = "#fc0", weight = 700 }.
	label: (part: (UiPart | string | number)?) -> UiPart,
	-- { "texture", fit = "contain" | "cover" | "fill" } or { "texture", slices = { 8, 8, 8, 8 } }
	image: (part: UiPart | string) -> UiPart,
	button: (part: (UiPart | string | number)?) -> UiPart,
	-- on = false
	toggle: (part: UiPart?) -> UiPart,
	-- value, min = 0, max = 1, step = 0
	slider: (part: UiPart?) -> UiPart,
	-- text = "", hint = "", limit = 200, secret = false
	field: (part: UiPart?) -> UiPart,

	-- Opens a screen or changes the one with that name.
	show: (
		name: string,
		part: UiPart | string | number,
		options: { layer: number?, modal: boolean?, on: Entity?, at: vector? }?
	) -> (),
	close: (name: string) -> (),
	is_open: (name: string) -> boolean,

	-- Opens a screen that was made in the editor, by its asset name. `parts` says what to change,
	-- by the names of its parts: a text or number is what is inside, a table has the same entries
	-- as a part (such as on_press), another part goes in its place, and false leaves it out.
	-- The layer and whether it is modal are those of the file. The screen is called like the file.
	open: (
		file: string,
		parts: { [string]: UiPart | string | number | boolean }?,
		options: { name: string?, layer: number?, modal: boolean?, on: Entity?, at: vector? }?
	) -> (),
	-- The same as a part, to put it into others, such as one row of a list.
	part: (file: string, parts: { [string]: UiPart | string | number | boolean }?) -> UiPart,
}

declare save: {
	set: (key: string, value: any) -> (),
	get: (key: string, default: any?) -> any,
}

-- Texts in the language of each player, from the files in the folder `words` of the project.
declare text: {
	-- A text by its key, with values for the places in it: text.get("chest.found", { count = 3 }).
	-- The result is an ordinary string that knows its key. It becomes words where somebody reads it:
	-- on a screen, in a menu or as a subtitle, in the language of each player, and follows when that
	-- changes. Join it to others, save it and send it as it is. Values may be such texts, too.
	get: (key: string, values: { [string]: string | number | boolean | { any } }?) -> string,
	-- The same for a message that needs no translation:
	-- text.format("{part, number, percent}", { part = 0.5 }) is 50% or 50 %.
	format: (message: string, values: { [string]: string | number | boolean | { any } }?) -> string,
	has: (key: string) -> boolean,
	-- The finished words for the player here, to count or change their letters. This and the next do
	-- not work in `control`, and differ from one computer to the other.
	plain: (text: string) -> string,
	-- The language now, such as "de".
	language: () -> string,
	-- `done` is the share of all texts that it has, from 0 to 1.
	languages: () -> { { code: string, name: string, done: number } },
	-- Shows everything in this language from now on, and remembers it. Without one it is that of the
	-- computer.
	set_language: (code: string?) -> (),
}

declare game: {
	win: (message: string?) -> (),
	lose: (message: string?) -> (),
	load_level: (name: string) -> (),
	restart: () -> (),
	-- The next five are about the program of the player here, so they do not work in `control`.
	-- Stops time or lets it go on. In a pause menus, events, calls and frame_update still work, while
	-- fixed_update, timers, physics, animation and particles wait. Returns whether time stands still:
	-- it never does while others are in the game, and goes on by itself when somebody joins.
	pause: (on: boolean?) -> boolean,
	is_paused: () -> boolean,
	-- How fast time goes, from 0.05 to 4, until the next level. Returns whether that works, which is
	-- as for a pause.
	set_speed: (speed: number) -> boolean,
	-- 1 as usual, 0 in a pause.
	speed: () -> number,
	-- Ends the program. The game is saved.
	quit: () -> (),
	-- How much work a picture is on this computer, for a menu with settings. "high" at first.
	set_quality: (level: "low" | "medium" | "high" | "best") -> (),
	-- How edges get smooth on this computer. "temporal" adds up pictures over time, so it also finds
	-- detail when a picture is drawn with fewer pixels. "samples" looks at each pixel four times and
	-- leaves nothing behind what moves. nil is what the quality says.
	set_smoothing: (way: ("temporal" | "samples")?) -> (),
	-- Whether this computer blurs what moves, and what a camera is not focused at, where the level or a
	-- script asks for that. Some players get dizzy from it, so a menu should have both. nil is what the
	-- quality says.
	set_blur: (what: "motion" | "focus", on: boolean?) -> (),
	-- How many milliseconds the graphics card may take for a picture before it is drawn with fewer
	-- pixels. 8 at first, which is half of the time at 60 pictures a second. nil is no limit.
	set_gpu_time: (ms: number?) -> (),
}

-- Playing together. A player is a number from 1 on.
declare net: {
	-- Whether this computer decides what happens. True when playing alone.
	is_server: () -> boolean,
	-- Whether somebody plays at this computer. False on a dedicated server.
	is_client: () -> boolean,
	-- Who plays at this computer.
	player: () -> number?,
	players: () -> { number },
	player_name: (player: number) -> string?,
	-- False while a player whose connection broke may still come back.
	is_connected: (player: number) -> boolean,
	-- Seconds to the player and back.
	ping: (player: number) -> number,
	-- Children belong to the owner of what they hang on.
	owner: (of: Entity) -> number?,
	is_mine: (of: Entity) -> boolean,
	set_owner: (of: Entity, player: number?) -> (),
	-- Who gets to see an entity. `distance` in metres, `priority` 2 is updated twice as often as 1
	-- when there is little room. The owner always sees it.
	set_rules: (
		of: Entity,
		rules: { distance: number?, priority: number?, visible_to: { number }? }
	) -> (),
	-- Like world.raycast. On the server, everything is where the player saw it who calls or whose
	-- entity is controlled.
	raycast: (origin: vector, direction: vector, distance: number, ignore: Entity?) -> RayHit?,
	-- Lets others join, and goes to `level`, or starts this one over. Returns false and the reason if
	-- that does not work. `players` counts the one here. A `hidden` game is not in net.nearby.
	host: (
		options: { level: string?, name: string?, players: number?, port: number?, hidden: boolean? }?
	) -> (boolean, string?),
	-- `address`, `address:port`, or either with # and the key of the server. This game goes on until
	-- the server lets the player in. Returns false and the reason if the address is wrong.
	join: (address: string, options: { name: string? }?) -> (boolean, string?),
	-- Goes to the first level alone. While joining, it only gives up.
	leave: () -> (),
	-- How things are, and why the last connection ended or did not come about.
	state: () -> ("alone" | "hosting" | "joining" | "playing" | "ended", string?),
	-- Where others can join this game while it is hosted, and the key that proves it is this one.
	address: () -> (string?, string?),
	-- Hosted copies of this game in the local network. It looks for them while somebody keeps asking.
	-- `address` is for net.join, `name` that of the player who hosts.
	nearby: () -> { { address: string, name: string, level: string, players: number, most: number } },
}

-- The ground that walkers walk on. `size` names a navigation size of the level.
declare nav: {
	-- Corners of the way, and whether it reaches `to`. The step waits for it.
	path: (from: vector, to: vector, options: { size: string? }?) -> ({ vector }, boolean),
	-- The same, looked for a piece in each step while the task waits, so that a long way holds up
	-- nothing. Only inside task.spawn, task.delay or task.every.
	path_async: (from: vector, to: vector, options: { size: string? }?) -> ({ vector }, boolean),
	-- The closest point on the ground within `reach` metres, usually 4.
	nearest: (point: vector, reach: number?, options: { size: string? }?) -> vector?,
	-- A point that can be walked to, from the seeded random numbers of the script.
	random_point: (around: vector, radius: number, options: { size: string? }?) -> vector?,
	-- Walks straight from `from` toward `to`: whether something stopped it, and where it ends.
	raycast: (from: vector, to: vector, options: { size: string? }?) -> (boolean, vector),
	-- Sends several walkers to places around a point.
	group: (entities: { Entity }, point: vector, options: WalkOptions?) -> boolean,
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

-- Hooks. Define the ones you need as global functions. In a game of several players they run on
-- the server, except where it says otherwise.
declare start: () -> ()
declare fixed_update: (dt: number) -> ()
-- On every player's computer. `dt` is how far the time of the game went, which is 0 in a pause, and
-- `real` how long the picture took.
declare frame_update: (dt: number, real: number) -> ()
declare on_trigger_enter: (other: Entity) -> ()
declare on_trigger_exit: (other: Entity) -> ()
declare on_collision: (other: Entity, hit: Hit) -> ()
-- For breakable entities, once for everything that came apart in a step.
declare on_break: (event: Break) -> ()
-- For the entity that a joint belonged to and the one it held.
declare on_joint_break: (event: { joint: Entity, force: number, torque: number }) -> ()
-- Where the event was sent.
declare on_event: (name: string, data: any, sender: Entity?) -> ()
declare on_reload: () -> ()
-- In place of `start` when the entity was there before and is loaded again.
declare on_return: () -> ()
declare on_destroy: () -> ()
-- Steers an entity by the input of its owner, on the server and at once on the owner's computer.
declare control: (dt: number) -> ()
-- On every player's computer, when the entity appears there.
declare client_start: () -> ()
-- On every player's computer, when a replicated property has changed.
declare on_net_change: (key: string, new: any, old: any) -> ()
declare on_player_joined: (player: number) -> ()
declare on_player_left: (player: number) -> ()
-- A walker got where it was sent, or within its distance of what it follows.
declare on_arrived: () -> ()
-- A walker cannot get there now. It goes as close as it can, and on when the ground changes.
declare on_unreachable: () -> ()
-- A walker is at the start of a `nav-link`. A script with this hook takes it to `to` itself;
-- without it the game carries the walker across.
declare on_link: (from: vector, to: vector) -> ()
-- On the computer of whoever pressed the action `quit`, which is Escape unless a level says
-- otherwise. A script with this hook decides what happens, such as a menu; `game.quit` ends the
-- program. Without it the program ends.
declare on_quit: () -> ()
