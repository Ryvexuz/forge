--!strict
-- Brings in what the landing is made with. The program was started with `--from` for the folders of the
-- scans (ph), of the wood, the foundry and the night watch, of the ready-made decals, of the Rocketbox people (out),
-- and of the rock, the font and what sources/make_sounds.py and make_pictures.py make (own). ASSETS.md says where all of it comes from.
local function bring(into: string, from: string, files: { string })
	for number, file in files do
		files[number] = from .. file
	end
	for _, note in file.bring_in({ files = files, into = into }).notes do
		print(note)
	end
end
bring("scans", "ph/", {
	"barrel_03", "wooden_crate_01", "wooden_bucket_01", "wicker_basket_01", "Lantern_01", "WoodenTable_03", "wooden_stool_01",
	"bench_vice_01", "stone_fire_pit",
})
bring("models", "wood/models/", {
	"birch.glb", "pine.glb", "bush.glb", "fir_young.glb", "nettles.glb", "flower.glb", "stone_high.glb", "stone_small.glb", "twigs.glb",
	"oak.glb", "trunk.glb", "stump.glb", "sticks.glb", "pebbles.glb",
})
bring("materials", "wood/materials/", { "turf_ground.bsmat", "path_ground.bsmat" })
bring("textures", "own/textures/", { "rock.jpg", "rock_normal.jpg" })
bring("people", "out/people/", { "Gardener_Male_01.glb", "Delivery_Male_01.glb", "Male_Adult_03.glb" })
bring("people", "out/moves/", {
	"m_walk_stroll_01.glb", "m_walk_neutral_01.glb", "m_walk_neutral_02.glb", "m_run_neutral.glb", "m_idle_neutral_01.glb", "m_idle_neutral_03.glb", "m_idle_look_around_01.glb",
	"m_wave_01.glb",
})
bring("people", "night_watch/models/", { "Rocketbox-MIT.txt" })
bring("sounds", "foundry/sounds/", { "bell_1.ogg", "horn_1.ogg", "won_1.ogg", "lost_1.ogg", "ui_press_1.wav" })
bring("sounds", "own/", { "water_1.ogg", "wind_1.ogg", "crickets_1.ogg", "engine_1.ogg", "match_1.wav" })
bring("fonts", "own/fonts/", { "Limelight-Regular.ttf", "Limelight-OFL.txt" })
bring("pictures", "own/pictures/", { "ferry.png" })
bring("decals", "own/pictures/", { "board.png", "signs.png", "trodden.png", "ruts.png" })
bring("decals", "decals/", { "puddle.png", "puddle_normal.png", "puddle_surface.png" })
bring("effects", "foundry/textures/", { "smoke.png" })
for _, name in { "plaster", "stones", "planks", "roof", "gravel", "rusty_metal", "metal", "bark" } do
	file.create({ kind = "material", path = `materials/{name}`, ready = name })
end
