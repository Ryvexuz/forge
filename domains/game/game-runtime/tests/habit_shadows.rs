use game_runtime::{
    play::{FIXED_DT, PlayableGame},
    win32_game::InputState,
};
use live_link::level::{LevelEntity, LevelEntityKind as Kind, PlayableLevel};

const W: usize = 640;
const H: usize = 360;

fn trail() -> PlayableGame {
    let mut level = PlayableLevel::new("Shadow test");
    level.player_spawn = [0., 0., 10.];
    for (id, kind, x, z) in [
        (1, Kind::PlayerSpawn, 0., 10.),
        (2, Kind::Crystal, 0., 0.),
        (3, Kind::Prop, 8., 10.),
    ] {
        level.entities.push(LevelEntity {
            id,
            name: format!("node{id}"),
            kind,
            pos: [x, 0., z],
            yaw: 0.,
            speed: 0.,
        });
    }
    PlayableGame::from_habit(&level).unwrap()
}
fn draw(g: &mut PlayableGame) -> Vec<u8> {
    let mut frame = vec![0; 4 * W * H];
    g.render_frame(&mut frame, W, H);
    frame
}
fn green(buf: &[u8], dx: isize, dy: isize) -> u8 {
    let (x, y) = ((320 + dx) as usize, (180 + dy) as usize);
    buf[4 * (y * W + x) + 1]
}
#[test]
fn shadows_follow_sun_and_lift_off_the_boot_contact() {
    let mut g = trail();
    // Top down at 18 m, 60 degree vertical field. Ground resolution is
    // 17.32 px/m. +screen X,Y point west and south, away from the light.
    g.cam_eye = [0., 18., 10.];
    let over = draw(&mut g);
    g.contact_shadows = false;
    let reference = draw(&mut g);
    // At 1 m down-sun we are outside the old 0.72 m opaque footprint.
    let lit = green(&reference, 14, 9);
    let shade = green(&over, 14, 9);
    assert!(
        lit > 60 && shade > 20 && u16::from(shade) * 4 < u16::from(lit) * 3,
        "sun side {shade}/{lit}"
    );
    assert_eq!(green(&over, -15, -10), green(&reference, -15, -10));
    // Prop at world x=8, sampled 3.3 m down-sun beyond the canopy.
    let prop = green(&reference, -91, 32);
    let darker = green(&over, -91, 32);
    assert!(darker < prop, "prop {darker}/{prop}");
    assert!(
        over == {
            g.contact_shadows = true;
            draw(&mut g)
        }
    );
    g.player_pos[1] = 2.;
    g.grounded = false;
    let jump = draw(&mut g);
    // The outer edge of the airborne penumbra still reaches the 1 m
    // probe. Its attenuation must be strictly between clear and grounded.
    assert!(shade < green(&jump, 14, 9) && green(&jump, 14, 9) < lit);
    // At the original contact, 0.2 m west and 0.43 m south, ground
    // must brighten once the player is in the air.

    assert!(green(&jump, 3, 7) > 90 && green(&over, 3, 7) < 70);
    assert!(green(&jump, 26, 18) < green(&over, 26, 18));
}

#[test]
fn motion_and_stereo_blocks_match_the_reference_through_pickup() {
    let mut a = trail();
    let mut b = trail();
    b.contact_shadows = false;
    let mut nonzero = false;
    for tick in 1..=43 {
        let input = InputState {
            forward: true,
            ..Default::default()
        };
        a.step(&input, FIXED_DT);
        b.step(&input, FIXED_DT);
        if tick % 10 == 0 || tick == 43 {
            let _ = draw(&mut a);
            let _ = draw(&mut b);
        }
        assert_eq!(a.player_pos, b.player_pos);
        assert_eq!(a.cam_eye, b.cam_eye);
        assert_eq!(a.score(), usize::from(tick == 43));
        assert_eq!(a.score(), b.score());
        let pcm = a.audio.mix_pcm16_block(44_100, 735);
        assert_eq!(pcm.len(), 1470);
        nonzero |= pcm.iter().any(|&v| v != 0);
        assert_eq!(pcm, b.audio.mix_pcm16_block(44_100, 735));
    }
    assert!(nonzero);
    assert!((a.player_pos[2] - 2.0571365).abs() < 0.00001);
}
