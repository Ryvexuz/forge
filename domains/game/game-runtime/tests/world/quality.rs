//! How much work a picture is, as the settings of a game say.
use crate::support::{Folder, start, wait};
use gpu::scene::Quality;

#[test]
fn a_script_chooses_the_quality() {
    let folder = Folder::new("quality");
    folder.write(
        "scripts/settings.luau",
        br#"
local step = 0
function fixed_update()
    step += 1
    if step == 2 then
        game.set_quality("low")
    elseif step == 4 then
        local fine, message = pcall(game.set_quality, "ultra")
        assert(not fine and string.find(tostring(message), "low, medium, high, best"), message)
        game.set_quality("best")
    end
end
"#,
    );
    let level = folder.level(
        "settings",
        &[("settings", "scripts/settings.luau")],
        "entity 1 \"Cam\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"Settings\"\n  script settings\n",
    );
    let mut game = start(&level);
    assert_eq!(game.quality(), Quality::HIGH);
    wait(&mut game, 3);
    assert_eq!(game.quality(), Quality::LOW);
    wait(&mut game, 3);
    assert_eq!(game.quality(), Quality::BEST);
}
