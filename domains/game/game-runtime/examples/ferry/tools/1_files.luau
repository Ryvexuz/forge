--!strict
-- Brings in what the landing is made with. The program was started with `--from` for the folders of the
-- scans (ph), of the wood, the foundry and the night watch, of the Rocketbox people (out), and of the rock and
-- the sounds that sources/make_sounds.py makes (own). ASSETS.md says where all of it comes from.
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
})
bring("textures", "wood/textures/", { "turf.jpg", "turf_normal.jpg", "earth.jpg", "earth_normal.jpg" })
bring("textures", "own/textures/", { "rock.jpg", "rock_normal.jpg" })
bring("people", "out/people/", { "Female_Adult_04.glb", "Male_Adult_03.glb", "Male_Adult_20.glb" })
bring("people", "out/moves/", {
	"f_idle_neutral_01.glb", "f_walk_neutral_01.glb", "f_run_neutral_01.glb", "m_walk_stroll_01.glb", "m_walk_neutral_01.glb",
	"m_idle_neutral_01.glb", "m_idle_look_around_01.glb",
})
bring("people", "night_watch/models/", { "Rocketbox-MIT.txt" })
bring("sounds", "foundry/sounds/", { "bell_1.ogg", "horn_1.ogg", "won_1.ogg", "lost_1.ogg", "ui_press_1.wav" })
bring("sounds", "own/", { "water_1.ogg", "wind_1.ogg", "crickets_1.ogg", "engine_1.ogg", "match_1.wav" })
for _, name in { "plaster", "stones", "planks", "roof", "gravel", "rusty_metal", "metal" } do
	file.create({ kind = "material", path = `materials/{name}`, ready = name })
end
