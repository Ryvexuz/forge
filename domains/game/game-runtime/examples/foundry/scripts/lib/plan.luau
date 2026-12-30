-- All numbers that decide how the game plays.
local plan = {}

-- hp, metres per second, damage to people and to the furnace, scrap that is left behind.
plan.machines = {
	scrapper = { title = "Scrapper", hp = 42, speed = 3.7, bite = 8, burn = 1.1, every = 1.0, scrap = 4, score = 10 },
	breaker = { title = "Breaker", hp = 260, speed = 1.9, bite = 30, burn = 3.5, every = 2.4, scrap = 12, score = 50 },
	spitter = { title = "Spitter", hp = 115, speed = 2.3, bite = 20, burn = 3.5, every = 3.6, scrap = 8, score = 30 },
	colossus = { title = "Colossus", hp = 2100, speed = 1.5, bite = 42, burn = 11, every = 3.4, scrap = 60, score = 400 },
}

-- What comes, in this order, and how many seconds lie between two of them.
local function wave(gap, ...)
	return { gap = gap, groups = { ... } }
end
plan.shifts = {
	day = {
		wave(2.2, { "scrapper", 7 }),
		wave(1.9, { "scrapper", 6 }, { "breaker", 1 }, { "scrapper", 5 }),
		wave(1.8, { "scrapper", 5 }, { "spitter", 2 }, { "scrapper", 5 }, { "breaker", 1 }),
		wave(1.6, { "breaker", 2 }, { "scrapper", 9 }, { "spitter", 2 }, { "scrapper", 4 }),
		wave(1.4, { "spitter", 3 }, { "scrapper", 9 }, { "breaker", 2 }, { "scrapper", 6 }),
		wave(2.0, { "scrapper", 5 }, { "colossus", 1 }, { "spitter", 2 }, { "scrapper", 8 }, { "breaker", 1 }),
	},
	night = {
		wave(1.7, { "scrapper", 10 }),
		wave(1.6, { "breaker", 2 }, { "scrapper", 9 }),
		wave(1.5, { "spitter", 3 }, { "scrapper", 10 }, { "breaker", 1 }),
		wave(1.4, { "breaker", 3 }, { "scrapper", 10 }, { "spitter", 2 }),
		wave(1.6, { "scrapper", 6 }, { "colossus", 1 }, { "scrapper", 8 }, { "spitter", 2 }),
		wave(1.2, { "spitter", 4 }, { "scrapper", 14 }, { "breaker", 3 }),
		wave(1.8, { "colossus", 1 }, { "scrapper", 10 }, { "colossus", 1 }, { "breaker", 2 }, { "spitter", 3 }),
	},
}

-- How strong machines are, how fast the fire dies and how long a break lasts.
plan.grades = {
	{ title = "Apprentice", hp = 0.7, harm = 0.55, cooling = 0.7, rest = 34, score = 0.6 },
	{ title = "Founder", hp = 1, harm = 0.85, cooling = 1, rest = 28, score = 1 },
	{ title = "Master", hp = 1.35, harm = 1.4, cooling = 1.25, rest = 22, score = 1.6 },
}

plan.first_rest = 24
plan.iron = 100
plan.heat = 70
plan.heat_per_second = 0.85
plan.coal = 45
plan.scrap = 40
plan.wall_cost = 10
plan.barricade_cost = 15
-- To build a steam gun, and to make it better twice. What a shot of each does.
plan.gun_costs = { 70, 60, 90 }
plan.gun_harm = { 11, 17, 25 }
-- Mending is hot work: it takes this much of the fire's heat, and cold iron cannot be mended.
plan.iron_cost, plan.iron_mended, plan.iron_heat = 10, 12, 8

-- Below `cold` rivets are weak, steam guns slow, and the furnace cracks, the faster the colder it is:
-- `cracks` a second without any heat. Above `hot` rivets and steam guns are at their best.
plan.cracks = 2.4
plan.cold, plan.hot = 25, 60

function plan.fire(heat)
	return if heat < plan.cold then 0.6 elseif heat < plan.hot then 1 else 1.25
end

-- Shots of a steam gun in a second. It gets slower with the fire and stops only when that is out.
function plan.steam(heat)
	return if heat <= 2 then 0 else 0.8 + 3.2 * math.min(1, heat / plan.hot)
end

-- Cards between waves. Those with `mine` count for whoever takes them, the others for all.
plan.cards = {
	rivets = { title = "Harder rivets", text = "Your rivets hit a quarter harder.", icon = "icon_rivet", mine = true },
	jacket = { title = "Water jacket", text = "Your gun stays cool for longer.", icon = "icon_drop", mine = true },
	boots = { title = "Light boots", text = "You run faster, with coal too.", icon = "icon_boot", mine = true },
	heart = { title = "Leather coat", text = "You take 35 more harm before you fall.", icon = "icon_heart", mine = true },
	plates = { title = "Thick plates", text = "The furnace is mended and holds 30 more.", icon = "icon_shield" },
	bellows = { title = "New bellows", text = "The fire dies a quarter more slowly.", icon = "icon_flame" },
	masons = { title = "Masons", text = "All broken walls stand again.", icon = "icon_brick" },
	steam = { title = "Steam gun", text = "Another steam gun, or a better one.", icon = "icon_gun" },
}
plan.card_names = { "rivets", "jacket", "boots", "heart", "plates", "bellows", "masons", "steam" }

return plan
