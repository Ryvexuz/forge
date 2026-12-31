//! The sound bank editor, used through mouse and keyboard only. What it plays
//! is measured.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use game_audio::{
    AudioEngine, ContainerNode, DistanceModel, EngineConfig, ParamTarget, PlaylistMode, SyncPoint,
    load_wav_bytes,
};
use game_runtime::world::SoundBank;
use sound_screen::{Chosen, SoundScreen, Sounds};
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::software::Image;
use studio_ui::{Key, Modifiers, pos2, vec2};

const RATE: u32 = 48_000;
/// Frames of the engine for one frame of the screen.
const STEP: usize = 800;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A tone as a file, 16 bits, one channel.
fn tone(hertz: f64, rate: u32, seconds: f64, loud: f64) -> Vec<u8> {
    let frames = (seconds * f64::from(rate)) as u32;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + frames * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2_u16.to_le_bytes());
    out.extend(16_u16.to_le_bytes());
    out.extend(b"data");
    out.extend((frames * 2).to_le_bytes());
    for frame in 0..frames {
        let turn = f64::from(frame) * hertz / f64::from(rate) * std::f64::consts::TAU;
        out.extend(((turn.sin() * loud * 32767.0) as i16).to_le_bytes());
    }
    assert!(load_wav_bytes(&out, &game_audio::AudioLimits::for_memory()).is_ok());
    out
}

const BANK: &str = r#"{
  "format": "sound-bank", "version": 1,
  "params": [{ "name": "danger", "min": 0, "max": 10 }],
  "events": {
    "door": { "sound": "low.wav" },
    "wind": {
      "container": { "type": "layered", "layers": [
        { "name": "soft", "sound": "low.wav" },
        { "name": "hard", "sound": "high.wav" }
      ] },
      "bindings": [{
        "param": "danger", "target": "layer_blend", "layer": "hard",
        "curve": [[0, 0], [10, 1]]
      }],
      "loop": true
    }
  },
  "music": {
    "segments": {
      "calm": { "sound": "low.wav", "bpm": 120, "length_frames": 48000 },
      "fight": { "sound": "high.wav", "bpm": 120, "length_frames": 48000 }
    },
    "transitions": [{ "from": "calm", "to": "fight", "sync": "beat" }]
  },
  "snapshots": { "underwater": { "buses": { "effects": { "volume": 0 } } } }
}"#;

const PATH: &str = "sounds/main.bsbank";
const FILES: [&str; 3] = ["sounds/high.wav", "sounds/low.wav", "sounds/old.wav"];

fn folder(name: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-sound-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("sounds")).unwrap();
    fs::write(to.join(FILES[0]), tone(2000.0, RATE, 2.0, 0.2)).unwrap();
    fs::write(to.join(FILES[1]), tone(200.0, RATE, 2.0, 0.2)).unwrap();
    // At the rate of a compact disc.
    fs::write(to.join(FILES[2]), tone(441.0, 44_100, 1.0, 0.2)).unwrap();
    fs::write(to.join(PATH), BANK).unwrap();
    Folder(to.canonicalize().unwrap())
}

type Screen = Harness<SoundScreen>;

fn open(folder: &Folder) -> Screen {
    let mut screen = SoundScreen::open(&folder.0, PATH).unwrap();
    screen.play_through(Box::new(|| {
        let mut config = EngineConfig::default();
        config.mixer.reverb.wet_level = 0.0;
        AudioEngine::try_new_offline(config).map_err(|e| e.to_string())
    }));
    let files = FILES.map(str::to_owned);
    let names = BTreeMap::new();
    let mut h = Harness::new([1360.0, 860.0], screen, move |ui, screen| {
        let sounds = Sounds {
            files: &files,
            names: &names,
        };
        screen.show(ui, sounds);
    });
    h.settle();
    h
}

/// Shows frames, as long as the engine plays this many seconds of sound.
fn listen(h: &mut Screen, seconds: f64) -> Vec<f32> {
    let mut out = Vec::new();
    for _ in 0..(seconds * f64::from(RATE)) as usize / STEP {
        h.frame();
        if let Some(engine) = h.state.trial().engine() {
            out.extend(engine.render_frames(STEP).unwrap());
        }
    }
    out
}

/// Waits until the sounds that were asked for are read, and play.
fn started(h: &mut Screen) {
    let end = Instant::now() + Duration::from_secs(30);
    h.frame();
    while h.state.trial().waits() {
        assert!(Instant::now() < end, "waited too long for the sounds");
        std::thread::sleep(Duration::from_millis(2));
        h.frame();
    }
    assert_eq!(h.state.trial().problem, None);
}

/// How much of a tone there is in sound for two speakers.
fn amount(sound: &[f32], hertz: f64) -> f64 {
    let left = sound.iter().step_by(2);
    let (mut sine, mut cosine, mut count) = (0.0, 0.0, 0.0);
    for (frame, &sample) in left.enumerate() {
        let turn = frame as f64 * hertz / f64::from(RATE) * std::f64::consts::TAU;
        sine += turn.sin() * f64::from(sample);
        cosine += turn.cos() * f64::from(sample);
        count += 1.0;
    }
    2.0 * f64::hypot(sine, cosine) / count
}

fn fill(h: &mut Screen, name: &str, value: &str) {
    let node = h.try_find(Role::SpinButton, name);
    let node = node.unwrap_or_else(|| h.find(Role::TextInput, name));
    h.double_click_at(node.rect.center());
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn choose(h: &mut Screen, name: &str, option: &str) {
    h.click(Role::ComboBox, name);
    h.click(Role::ListBoxOption, option);
}

fn picture(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("SOUND_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

#[test]
fn everything_shows_and_has_a_name() {
    let folder = folder("names");
    let mut h = open(&folder);
    assert_eq!(*h.state.chosen(), Chosen::Event("door".into()));
    for part in [
        "Event wind",
        "Music calm",
        "Transition calm to fight",
        "Snapshot underwater",
        "Parameter danger",
        "Event door",
    ] {
        h.click(Role::Button, part);
        h.settle();
        let unnamed = h.unnamed_controls();
        assert!(unnamed.is_empty(), "{part}: {unnamed:?}");
        picture(&h, &part.replace(' ', "_"));
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

#[test]
fn an_event_is_made_from_a_file_and_heard() {
    let folder = folder("event");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Event");
    h.settle();
    h.type_text("high");
    h.key(Key::Enter);
    h.settle();
    assert_eq!(*h.state.chosen(), Chosen::Event("high".into()));
    let event = h.state.bank().event("high").unwrap();
    assert!(event.required_paths().contains("sounds/high.wav"));

    h.click(Role::Button, "Play");
    started(&mut h);
    let sound = listen(&mut h, 0.5);
    let loud = amount(&sound[9600..], 2000.0);
    assert!(loud > 0.1, "{loud}");

    // Half as loud while it plays.
    fill(&mut h, "Volume", "-6.02");
    listen(&mut h, 0.1);
    let sound = listen(&mut h, 0.25);
    let ratio = amount(&sound, 2000.0) / loud;
    assert!((ratio - 0.5).abs() < 0.02, "{ratio}");
    assert_eq!(h.state.trial().event(), Some("high"));

    // Space plays what is chosen in the list, or stops it.
    h.click(Role::Button, "Event high");
    h.key(Key::Space);
    listen(&mut h, 0.1);
    assert!(h.state.trial().is_silent());
    assert!(amount(&listen(&mut h, 0.1), 2000.0) < 1e-4);
    h.key(Key::Space);
    started(&mut h);
    // It ends by itself after two seconds.
    listen(&mut h, 2.2);
    assert!(h.state.trial().is_silent());

    h.state.save().unwrap();
    let text = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert_eq!(&SoundBank::read(&text).unwrap(), h.state.bank());
    h.state.command("undo");
    assert!(h.state.is_dirty());
}

#[test]
fn layers_follow_a_parameter_at_once() {
    let folder = folder("layers");
    let mut h = open(&folder);
    h.click(Role::Button, "Event wind");
    h.settle();
    h.click(Role::Button, "Play");
    started(&mut h);
    listen(&mut h, 0.1);
    let sound = listen(&mut h, 0.25);
    assert!(amount(&sound, 200.0) > 0.1);
    assert!(amount(&sound, 2000.0) < 0.002);

    h.state.trial().set("danger", 10.0);
    listen(&mut h, 0.1);
    let full = amount(&listen(&mut h, 0.25), 2000.0);
    assert!(full > 0.1, "{full}");

    // The parameter goes on to 20 now, so 10 is in the middle of its range,
    // but the curve still ends at 10.
    h.click(Role::Button, "Parameter danger");
    h.settle();
    fill(&mut h, "Highest", "20");
    assert_eq!(h.state.bank().events.params["danger"].max, 20.0);
    // Renamed, and everything goes with it.
    fill(&mut h, "Name", "alarm");
    let wind = h.state.bank().event("wind").unwrap();
    assert_eq!(wind.bindings[0].param, "alarm");
    assert_eq!(*h.state.chosen(), Chosen::Parameter("alarm".into()));
    // It repeats until someone stops it.
    listen(&mut h, 2.5);
    assert_eq!(h.state.trial().event(), Some("wind"));
}

#[test]
fn the_tree_of_sounds_is_built_with_the_mouse() {
    let folder = folder("tree");
    let mut h = open(&folder);
    for name in ["high", "old"] {
        h.click(Role::Button, "Add Sound");
        h.settle();
        h.type_text(name);
        h.key(Key::Enter);
        h.settle();
    }
    let root = |h: &Screen| h.state.bank().event("door").unwrap().root.clone();
    let ContainerNode::Random { children, .. } = root(&h) else {
        panic!("{:?}", root(&h));
    };
    assert_eq!(children.len(), 3);

    // The last one in front of the first.
    let row = |h: &Screen, name: &str| h.find(Role::TreeItem, name).rect;
    let (from, to) = (row(&h, "old.wav"), row(&h, "low.wav"));
    h.drag(from.center(), pos2(from.center().x, to.top() + 1.0));
    h.settle();
    let files = |node: &ContainerNode| match node {
        ContainerNode::Random { children, .. } => children
            .iter()
            .map(|child| match child {
                ContainerNode::Clip(clip) => clip.path.clone(),
                _ => "group".to_owned(),
            })
            .collect::<Vec<_>>(),
        _ => panic!("{node:?}"),
    };
    let order = ["sounds/old.wav", "low.wav", "sounds/high.wav"];
    assert_eq!(files(&root(&h)), order);

    // Two of them in a group of their own.
    h.click_at(row(&h, "low.wav").center());
    h.hold(Modifiers::CTRL);
    h.click_at(row(&h, "high.wav").center());
    h.hold(Modifiers::NONE);
    h.state.command("group");
    h.settle();
    assert_eq!(files(&root(&h)), ["sounds/old.wav", "group"]);
    h.state.command("undo");
    assert_eq!(files(&root(&h)), order);

    // All of them at once, as layers with names.
    h.settle();
    h.click_at(row(&h, "One at Random").center());
    h.settle();
    choose(&mut h, "Its sounds", "All Together");
    h.settle();
    h.click_at(row(&h, "old: old.wav").center());
    h.settle();
    fill(&mut h, "Layer", "bell");
    let ContainerNode::Layered { layers } = root(&h) else {
        panic!("{:?}", root(&h));
    };
    let names: Vec<_> = layers.iter().map(|layer| layer.name.as_str()).collect();
    assert_eq!(names, ["bell", "low", "high"]);
    h.settle();

    // Delete takes the last one away while the keyboard is on the tree.
    h.click_at(row(&h, "high: high.wav").center());
    h.key(Key::Delete);
    h.settle();
    let left = h.state.bank().event("door").unwrap().required_paths();
    assert_eq!(left.len(), 2, "{left:?}");
    h.click(Role::Button, "Play");
    started(&mut h);
    let sound = listen(&mut h, 0.5);
    assert!(amount(&sound, 200.0) > 0.1);
    assert!(amount(&sound, 441.0) > 0.1);
}

#[test]
fn distance_and_the_mixer_are_heard() {
    let folder = folder("distance");
    let mut h = open(&folder);
    choose(&mut h, "Gets quieter", "Evenly");
    fill(&mut h, "Silent after", "11");
    let door = h.state.bank().event("door").unwrap();
    let evenly = DistanceModel::Linear {
        ref_distance: 1.0,
        max_distance: 11.0,
    };
    assert_eq!(door.attenuation, Some(evenly));
    choose(&mut h, "Plays", "Again and again");
    h.click(Role::Button, "Play");
    started(&mut h);
    listen(&mut h, 0.1);
    let near = amount(&listen(&mut h, 0.25), 200.0);
    h.state.trial().go(6.0);
    listen(&mut h, 0.2);
    let far = amount(&listen(&mut h, 0.25), 200.0);
    assert!((far / near - 0.5).abs() < 0.03, "{near} {far}");

    choose(&mut h, "Mixer", "underwater");
    listen(&mut h, 0.5);
    assert!(amount(&listen(&mut h, 0.25), 200.0) < 1e-3);
    choose(&mut h, "Mixer", "None");
    listen(&mut h, 0.5);
    let back = amount(&listen(&mut h, 0.25), 200.0);
    assert!((back / far - 1.0).abs() < 0.03, "{far} {back}");
}

#[test]
fn a_directional_sound_faces_the_ear_until_it_is_turned() {
    let folder = folder("turned");
    let mut h = open(&folder);
    choose(&mut h, "Plays", "Again and again");
    assert!(h.try_find(Role::Slider, "Turned away").is_none());
    h.click(Role::CheckBox, "In front");
    h.click(Role::Button, "Play");
    started(&mut h);
    h.state.trial().go(1.0);
    listen(&mut h, 0.2);
    let front = amount(&listen(&mut h, 0.25), 200.0);
    h.find(Role::Slider, "Turned away");
    h.state.trial().turn(std::f32::consts::PI);
    listen(&mut h, 0.2);
    let back = amount(&listen(&mut h, 0.25), 200.0);
    assert!(front > 0.05 && back < 0.6 * front, "{front} {back}");
}

#[test]
fn music_goes_over_on_the_beat() {
    let folder = folder("music");
    let mut h = open(&folder);
    h.click(Role::Button, "Transition calm to fight");
    h.settle();
    h.click(Role::Button, "Play calm First");
    started(&mut h);
    // A beat is half a second, so the next one is at one second.
    let sound = listen(&mut h, 0.7);
    assert!(amount(&sound[9600..], 200.0) > 0.1);
    h.click(Role::Button, "Go to fight");
    started(&mut h);
    let mut sound = Vec::new();
    let mut frames = 0;
    while h.state.trial().position().map(|(name, _)| name.to_owned()) != Some("fight".into()) {
        sound = listen(&mut h, 0.05);
        frames += 1;
        assert!(frames < 20, "it never went over");
    }
    drop(sound);
    let begun = h.state.trial().position().unwrap().1;
    let now = h.state.trial().engine().unwrap().frame() as f64 / f64::from(RATE);
    // The first beat after the button was pressed.
    let beats = (now - begun) / 0.5;
    assert!((beats - beats.round()).abs() < 0.01, "{beats}");
    let sound = listen(&mut h, 0.25);
    assert!(amount(&sound, 2000.0) > 0.1);
    assert!(amount(&sound, 200.0) < 0.01);

    choose(&mut h, "Begins", "At the next bar");
    let link = &h.state.bank().music.transitions[0];
    assert_eq!(link.sync, SyncPoint::NextBar);
}

#[test]
fn a_piece_of_music_is_cut_on_the_timeline() {
    let folder = folder("timeline");
    let mut h = open(&folder);
    h.click(Role::Button, "Music calm");
    h.settle();
    listen(&mut h, 0.1);
    let area = h.find(Role::Canvas, "Timeline of calm").rect;
    // Two seconds from left to right. The end goes from 1 s to about 1.5 s,
    // and to the beat from there.
    let end = h.find(Role::Splitter, "Begins again").rect.center();
    assert!((end.x - area.center().x).abs() < 2.0, "{end} {area}");
    h.drag(end, pos2(area.left() + area.width() * 0.76, end.y));
    h.settle();
    let calm = |h: &Screen| h.state.bank().music.segments["calm"].clone();
    assert_eq!(calm(&h).length_frames, Some(72_000));
    h.double_click_at(pos2(area.left() + area.width() * 0.26, area.center().y));
    h.settle();
    let markers = calm(&h).markers;
    assert_eq!((markers[0].id, markers[0].frame), (1, 24_000));
    let flag = h.find(Role::Button, "Marker 1").rect.center();
    h.drag(flag, flag + studio_ui::vec2(area.width() * 0.25, 0.0));
    h.settle();
    assert_eq!(calm(&h).markers[0].frame, 48_000);

    // Twice as fast, so bars are half as long, and there are as many.
    fill(&mut h, "Tempo", "240");
    assert_eq!(calm(&h).length_frames, Some(36_000));
    assert_eq!(calm(&h).markers[0].frame, 24_000);
    h.state.command("undo");
    assert_eq!(calm(&h).length_frames, Some(72_000));

    // While it plays it is as loud as the slider says, without a break.
    h.click(Role::Button, "Play");
    started(&mut h);
    listen(&mut h, 0.3);
    let before = amount(&listen(&mut h, 0.25), 200.0);
    fill(&mut h, "Volume", "50");
    listen(&mut h, 0.1);
    let after = amount(&listen(&mut h, 0.25), 200.0);
    assert!((after / before - 0.5).abs() < 0.03, "{before} {after}");
    let (_, passed) = h.state.trial().position().unwrap();
    assert!(passed > 0.8, "it did not start again: {passed}");
}

#[test]
fn a_playlist_ends_and_states_pick_the_music() {
    let folder = folder("lists");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Playlist");
    h.settle();
    choose(&mut h, "Plays", "Once");
    h.click(Role::Button, "Add Music to List");
    h.settle();
    let list = &h.state.bank().music.playlists["playlist"];
    assert_eq!(list.segments, ["calm", "fight"]);
    assert_eq!(list.mode, PlaylistMode::Sequential);
    h.click(Role::Button, "Later 1");
    h.settle();
    let list = &h.state.bank().music.playlists["playlist"];
    assert_eq!(list.segments, ["fight", "calm"]);

    h.click(Role::Button, "Play");
    started(&mut h);
    let sound = listen(&mut h, 0.8);
    assert!(amount(&sound[9600..], 2000.0) > 0.1);
    listen(&mut h, 0.4);
    assert!(amount(&listen(&mut h, 0.5), 200.0) > 0.1);
    listen(&mut h, 0.6);
    assert!(h.state.trial().is_silent(), "the list is over");
    assert!(amount(&listen(&mut h, 0.2), 200.0) < 1e-3);

    h.click(Role::Button, "Add Music State");
    h.settle();
    choose(&mut h, "Plays", "playlist");
    let state = &h.state.bank().music.states["state"];
    assert_eq!(state.playlist.as_deref(), Some("playlist"));
    assert_eq!(state.segment, None);
    // Used by the state, so it stays.
    h.click(Role::Button, "Playlist playlist");
    h.settle();
    h.state.command("delete");
    let problem = h.state.problem().unwrap();
    assert!(problem.contains("music state `state`"), "{problem}");
}

#[test]
fn a_name_that_is_being_typed_stays_with_its_owner() {
    let folder = folder("typing");
    let mut h = open(&folder);
    let name = h.find(Role::TextInput, "Name").rect.center();
    h.double_click_at(name);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("gate");
    h.click(Role::Button, "Event wind");
    h.settle();
    let events: Vec<_> = h.state.bank().events.events.keys().cloned().collect();
    assert_eq!(events, ["gate", "wind"]);
    assert_eq!(*h.state.chosen(), Chosen::Event("wind".into()));
}

#[test]
fn curves_are_added_and_drawn() {
    let folder = folder("curves");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Curve");
    h.settle();
    let door = |h: &Screen| h.state.bank().event("door").unwrap().clone();
    assert_eq!(door(&h).bindings[0].target, ParamTarget::VolumeDb);
    choose(&mut h, "Changes", "A layer");
    let problem = h.state.problem().unwrap();
    assert_eq!(problem, "the event has no layers");
    choose(&mut h, "Changes", "Filter");
    let binding = &door(&h).bindings[0];
    assert_eq!(binding.target, ParamTarget::LowPassHz);
    assert_eq!(binding.curve.points, [(0.0, 500.0), (10.0, 20_000.0)]);
    h.state.command("undo");
    assert_eq!(door(&h).bindings[0].target, ParamTarget::VolumeDb);
}

#[test]
fn little_room_is_enough() {
    let folder = folder("narrow");
    let mut h = open(&folder);
    for (width, least) in [(1000.0, 400.0), (800.0, 480.0), (640.0, 320.0)] {
        h.resize([width, 760.0]);
        for (part, view) in [
            ("Event wind", None),
            ("Music calm", Some("Timeline of calm")),
        ] {
            h.click(Role::Button, part);
            h.wait(0.3);
            picture(&h, &format!("{part}-{width}"));
            assert!(h.unnamed_controls().is_empty(), "{width}: {part}");
            let Some(view) = view else { continue };
            let area = h.find(Role::Canvas, view).rect;
            assert!(area.width() >= least, "{width}: {area}");
            assert!(area.right() <= width, "{width}: {area}");
        }
    }
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

#[test]
fn names_with_numbers_are_listed_as_people_count() {
    let folder = folder("order");
    let mut h = open(&folder);
    for _ in 0..11 {
        h.click(Role::Button, "Add Limit");
        h.settle();
    }
    let top = |h: &Screen, name: &str| h.find(Role::Button, &format!("Limit {name}")).rect.top();
    assert!(
        top(&h, "limit_2") < top(&h, "limit_10"),
        "{}",
        h.tree_text()
    );
}

/// The picture of a sound, once the file is read.
fn wave(h: &mut Screen, path: &str) -> Image {
    let end = Instant::now() + Duration::from_secs(30);
    h.settle();
    loop {
        let at = h.find(Role::Canvas, &format!("Picture of {path}")).rect;
        let part = [at.left(), at.top(), at.width(), at.height()];
        let [x, y, width, height] = part.map(|points| points as usize);
        let picture = h.image().crop(x, y, width, height);
        if picture.pixels.contains(&h.theme().palette().accent) {
            return picture;
        }
        assert!(Instant::now() < end, "waited too long for {path}");
        std::thread::sleep(Duration::from_millis(2));
        h.frame();
    }
}

#[test]
fn the_picture_of_a_sound_is_never_an_old_one() {
    let (low, high) = ("low.wav", "high.wav");
    let folder = folder("wave");
    let mut h = open(&folder);
    h.click(Role::Button, "Event wind");
    h.click(Role::TreeItem, "soft: low.wav");
    let whole = wave(&mut h, low);
    let at = h.find(Role::Canvas, &format!("Picture of {low}")).rect;
    h.move_to(at.center());
    h.wheel(vec2(0.0, 40.0));
    assert!(whole != wave(&mut h, low), "the wheel makes it larger");
    h.wheel(vec2(0.0, -80.0));
    assert!(whole == wave(&mut h, low), "and smaller again");
    // Another sound in the same place.
    h.click(Role::TreeItem, "hard: high.wav");
    assert!(whole != wave(&mut h, high));
    h.click(Role::TreeItem, "soft: low.wav");
    assert!(whole == wave(&mut h, low), "the first one again");
}
