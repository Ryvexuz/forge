//! How much work a picture is, as the settings of a game say.
use crate::support::{Folder, start, wait};
use gpu::scene::{Quality, Smoothing};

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
        game.set_gpu_time(12)
        game.set_smoothing("temporal")
    elseif step == 4 then
        local fine, message = pcall(game.set_quality, "ultra")
        assert(not fine and string.find(tostring(message), "low, medium, high, best"), message)
        assert(not pcall(game.set_gpu_time, 0))
        fine, message = pcall(game.set_smoothing, "a lot")
        assert(not fine and string.find(tostring(message), "samples or temporal"), message)
        game.set_quality("medium")
        game.set_gpu_time(nil)
    elseif step == 6 then
        game.set_quality("best")
        game.set_smoothing("samples")
    elseif step == 8 then
        game.set_smoothing(nil)
        game.set_blur("motion", false)
        game.set_blur("focus", false)
    elseif step == 10 then
        game.set_blur("motion")
        assert(not pcall(game.set_blur, "all", false))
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
    assert_eq!((game.quality(), game.gpu_ms()), (Quality::HIGH, Some(8.0)));
    let with = |quality, smoothing| Quality {
        smoothing,
        ..quality
    };
    wait(&mut game, 3);
    let low = with(Quality::LOW, Smoothing::Temporal);
    assert_eq!((game.quality(), game.gpu_ms()), (low, Some(12.0)));
    // What a player has chosen stays when the level of quality changes.
    wait(&mut game, 2);
    let medium = with(Quality::MEDIUM, Smoothing::Temporal);
    assert_eq!((game.quality(), game.gpu_ms()), (medium, None));
    wait(&mut game, 2);
    assert_eq!(game.quality(), with(Quality::BEST, Smoothing::Samples));
    // Without a choice the level says it: pictures add up at the upper two.
    wait(&mut game, 2);
    assert_eq!(Quality::BEST.smoothing, Smoothing::Temporal);
    assert_eq!(Quality::HIGH.smoothing, Smoothing::Temporal);
    let sharp = Quality {
        focus: false,
        ..Quality::BEST
    };
    let still = Quality {
        shutter: false,
        ..sharp
    };
    assert_eq!(game.quality(), still);
    wait(&mut game, 2);
    assert_eq!(game.quality(), sharp);
}
