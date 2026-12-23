//! BSLEVEL 1 must be readable after a successful save and safe to keep editing.
use live_link::level::{LevelEntityKind, LevelError, PlayableLevel};

const WORLD: &str = "BSLEVEL 1\nworld,old,96.000000,10.000000,0.000000,4.000000,28.000000\n";
const STAMP: &str = "stamp,1.000000,-2.000000,3.000000,4.000000,0.250000\n";

fn entity(id: u64, kind: &str) -> String {
    format!("entity,{id},{kind},item,1.000000,0.000000,3.000000,0.000000,0.000000\n")
}

#[test]
fn old_bytes_and_role_semantics_survive_extreme_valid_ids() {
    let text = [
        WORLD,
        STAMP,
        &entity(1, "spawn"),
        &entity(u64::MAX - 1, "crystal"),
        &entity(3, "drone"),
        &entity(2, "prop"),
        &entity(4, "spawn"),
    ]
    .concat();
    let level = PlayableLevel::from_text(&text).unwrap();
    assert_eq!(level.entities[1].id, u64::MAX - 1);
    assert_eq!(level.entities[2].kind, LevelEntityKind::PatrolDrone);
    assert_eq!(level.entities[4].kind, LevelEntityKind::PlayerSpawn);
    assert_eq!(level.to_text().unwrap(), text);
}

#[test]
fn duplicate_and_unusable_ids_fail_for_files_and_live_authored_data() {
    let first = format!("{WORLD}{}", entity(42, "prop"));
    let mut level = PlayableLevel::from_text(&format!("{first}{}", entity(3, "spawn"))).unwrap();
    for id in [42, 0, u64::MAX] {
        let text = format!("{first}{}", entity(id, "spawn"));
        let read = PlayableLevel::from_text(&text).unwrap_err();
        assert!(read.to_string().contains("entity"), "{id}: {read}");
        level.entities[1].id = id;
        assert_eq!(level.validate().unwrap_err(), read);
        assert_eq!(level.to_text().unwrap_err(), read);
    }
}

#[test]
fn positive_world_sizes_and_radii_that_round_to_zero_still_reopen() {
    let mut level = PlayableLevel::from_text(&format!("{WORLD}{STAMP}")).unwrap();
    for size in [1e-8, f32::MIN_POSITIVE, f32::from_bits(1)] {
        level.terrain_world_size = size;
        level.sculpt_stamps[0].radius = size;
        let encoded = level.to_text().unwrap();
        let decoded = PlayableLevel::from_text(&encoded).unwrap();
        assert_eq!(decoded, level);
        assert_eq!(decoded.to_text().unwrap(), encoded);
    }
}

#[test]
fn nonfinite_coordinates_are_rejected_in_memory_and_on_disk() {
    let text = format!("{WORLD}{STAMP}{}", entity(1, "drone"));
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for index in 0..3 {
            for which in 0..3 {
                let mut level = PlayableLevel::from_text(&text).unwrap();
                match which {
                    0 => level.player_spawn[index] = invalid,
                    1 => level.sculpt_stamps[0].center[index] = invalid,
                    _ => level.entities[0].pos[index] = invalid,
                }
                assert!(matches!(level.to_text(), Err(LevelError::NonFinite(_))));
            }
        }
        for (row, col) in [(1, 6), (2, 2), (3, 6)] {
            let mut rows: Vec<_> = text.lines().map(str::to_owned).collect();
            let mut fields: Vec<_> = rows[row].split(',').map(str::to_owned).collect();
            fields[col] = invalid.to_string();
            rows[row] = fields.join(",");
            assert!(matches!(
                PlayableLevel::from_text(&rows.join("\n")),
                Err(LevelError::NonFinite(_))
            ));
        }
    }
}
