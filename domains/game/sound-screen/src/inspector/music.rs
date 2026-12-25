//! Pieces of music, and how one goes over to another.

use game_audio::{MarkerPoint, ParamCurve, PlaylistMode, SyncPoint};
use game_runtime::world::{
    BankPart, MusicLayerDef, MusicPlaylistDef, MusicStateDef, MusicTransitionDef, SoundBank,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::Axis;
use studio_ui::controls::property::Rows;
use studio_ui::units::Unit;
use studio_ui::{Icon, Palette, Ui};

use super::{NONE, Work, add, names, note, seconds, twice};
use crate::nodes;
use crate::timeline::{bar, change, rate};

fn bars() -> NumberSpec {
    NumberSpec::default().speed(0.05).decimals(0, 3)
}

pub fn segment(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(segment) = bank.music.segments.get(name) else {
        return;
    };
    // Frames of one bar.
    let bar = bar(segment) * rate();
    rows.section("Music", |rows| {
        work.name(rows, BankPart::Segment(name));
        let document = &mut *work.document;
        let spec = NumberSpec::default().range(1.0, 1000.0).unit(Unit::TEMPO);
        let spec = spec.speed(0.1).decimals(0, 3);
        document.number(
            rows,
            "Tempo",
            spec,
            None,
            segment.bpm,
            |bank, to| {
                // As many bars as before.
                change(bank, name, |segment| {
                    let longer = segment.bpm / to;
                    segment.bpm = to;
                    let frames = segment.length_frames.iter_mut();
                    for frame in frames.chain(segment.markers.iter_mut().map(|m| &mut m.frame)) {
                        *frame = (*frame as f64 * longer).round() as u64;
                    }
                });
            },
        );
        let spec = NumberSpec::whole().range(1.0, 64.0);
        let beats = f64::from(segment.time_sig.numerator);
        document.number(rows, "Beats in a bar", spec, None, beats, |bank, to| {
            change(bank, name, |segment| segment.time_sig.numerator = to as u32);
        });
        const NOTES: [&str; 6] = ["Whole", "Half", "Quarter", "Eighth", "Sixteenth", "32nd"];
        let now = segment.time_sig.denominator;
        let now = (0..NOTES.len()).find(|at| 1 << at == now);
        document.choice(rows, "A beat is a", &NOTES, now, |bank, at| {
            change(bank, name, |segment| segment.time_sig.denominator = 1 << at);
            Ok(())
        });
        const ENDS: [&str; 2] = ["With its first sound", "After some bars"];
        let own = segment.length_frames;
        let now = Some(usize::from(own.is_some()));
        document.choice(rows, "Begins again", &ENDS, now, |bank, at| {
            let eight = (bar * 8.0).round() as u64;
            change(bank, name, |segment| {
                segment.length_frames = (at == 1).then_some(eight);
            });
            Ok(())
        });
        if let Some(frames) = own {
            let spec = bars().range(0.001, 100_000.0);
            let now = frames as f64 / bar;
            document.number(rows, "Bars", spec, None, now, |bank, to| {
                change(bank, name, |segment| {
                    segment.length_frames = Some(((to * bar).round() as u64).max(1));
                });
            });
        }
    });
    layers(rows, work, bank, name, &segment.layers);
    markers(rows, work, name, &segment.markers, bar);
}

fn layers(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    bank: &SoundBank,
    name: &str,
    layers: &[MusicLayerDef],
) {
    let params = names(&bank.events.params);
    for (index, layer) in layers.iter().enumerate() {
        let set = |bank: &mut SoundBank, to: &dyn Fn(&mut MusicLayerDef)| {
            change(bank, name, |segment| {
                segment.layers.get_mut(index).map(to);
            });
        };
        let title = format!("Layer {}", index + 1);
        let gone = rows.removable_section(&title, |rows| {
            work.document
                .whole_text(rows, "Name", &layer.name, |bank, to| {
                    let to = to.trim();
                    if to.is_empty() {
                        return Err("a layer needs a name".to_owned());
                    }
                    set(bank, &|layer| to.clone_into(&mut layer.name));
                    Ok(())
                });
            work.sound(rows, "Sound", Some(&layer.sound), |bank, to| {
                let to = to.ok_or("a layer needs a sound to play")?;
                set(bank, &|layer| layer.sound.clone_from(&to));
                Ok(())
            });
            let document = &mut *work.document;
            let gain = f64::from(layer.gain);
            document.number(rows, "Volume", twice(), Some(1.0), gain, |bank, to| {
                set(bank, &|layer| layer.gain = to as f32);
            });
            let now = layer.param_curve.as_ref().map(|(param, _)| param.as_str());
            document.named(rows, "Follows", &params, Some(NONE), now, |edited, to| {
                let curve = to.map(|to| {
                    let ends = bank.events.params.get(&to);
                    let (low, high) = ends.map_or((0.0, 1.0), |def| (def.min, def.max));
                    let points = vec![(low, 0.0), (high.max(low), 1.0)];
                    (to, ParamCurve { points })
                });
                set(edited, &|layer| layer.param_curve.clone_from(&curve));
            });
            if let Some((param, curve)) = &layer.param_curve {
                let up = Axis::new("Loudness", twice());
                work.curve(rows, "Curve", param, up, curve, |bank, to| {
                    set(bank, &|layer| {
                        if let Some((_, curve)) = &mut layer.param_curve {
                            curve.clone_from(&to);
                        }
                    });
                });
            }
        });
        if gone {
            work.document.edit("Remove Layer", |bank| {
                change(bank, name, |segment| {
                    segment.layers.remove(index);
                });
                Ok(())
            });
        }
    }
    let files = work.sounds.files;
    if let Some(sound) = files.first()
        && add(rows, "Add Layer")
    {
        // One that is not in it yet, from the folder of the first one.
        let folder = |path: &str| crate::trial::folder(path).to_owned();
        let own = layers.first().map(|layer| folder(&layer.sound));
        let new = files.iter().find(|file| {
            let used = layers.iter().any(|layer| layer.sound == **file);
            !used && Some(folder(file)) == own
        });
        let sound = new.unwrap_or(sound).clone();
        work.document.edit("Add Layer", |bank| {
            change(bank, name, |segment| {
                segment.layers.push(MusicLayerDef {
                    name: nodes::stem(&sound).to_owned(),
                    sound,
                    gain: 1.0,
                    param_curve: None,
                });
            });
            Ok(())
        });
    }
}

fn markers(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    name: &str,
    markers: &[MarkerPoint],
    bar: f64,
) {
    rows.section("Markers", |rows| {
        if markers.is_empty() {
            note(rows, "Double-click the timeline to set one.");
        }
        for (index, marker) in markers.iter().enumerate() {
            let set = |bank: &mut SoundBank, to: &dyn Fn(&mut MarkerPoint)| {
                change(bank, name, |segment| {
                    segment.markers.get_mut(index).map(to);
                });
            };
            let title = format!("At bar {:.2}", marker.frame as f64 / bar + 1.0);
            let gone = rows.removable_section(&title, |rows| {
                let document = &mut *work.document;
                let spec = NumberSpec::whole().range(0.0, f64::from(u32::MAX));
                let now = f64::from(marker.id);
                document.number(rows, "Number", spec, None, now, |bank, to| {
                    set(bank, &|marker| marker.id = to as u32);
                });
                // The first bar is called 1, as on the timeline.
                let spec = bars().range(1.0, 100_000.0);
                let now = marker.frame as f64 / bar + 1.0;
                document.number(rows, "Bar", spec, None, now, |bank, to| {
                    let frame = ((to - 1.0) * bar).round() as u64;
                    set(bank, &|marker| marker.frame = frame);
                });
            });
            if gone {
                work.document.edit("Remove Marker", |bank| {
                    change(bank, name, |segment| {
                        segment.markers.remove(index);
                    });
                    Ok(())
                });
            }
        }
    });
}

pub fn playlist(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(playlist) = bank.music.playlists.get(name) else {
        return;
    };
    let set = |bank: &mut SoundBank, to: &dyn Fn(&mut MusicPlaylistDef)| {
        bank.music.playlists.get_mut(name).map(to);
    };
    rows.section("Playlist", |rows| {
        work.name(rows, BankPart::Playlist(name));
        const MODES: [(&str, PlaylistMode); 3] = [
            ("Again and again", PlaylistMode::Loop),
            ("Once", PlaylistMode::Sequential),
            ("At random", PlaylistMode::RandomNoRepeat),
        ];
        let options = MODES.map(|(name, _)| name);
        let now = MODES.iter().position(|(_, mode)| *mode == playlist.mode);
        let document = &mut *work.document;
        document.choice(rows, "Plays", &options, now, |bank, at| {
            set(bank, &|playlist| playlist.mode = MODES[at].1);
            Ok(())
        });
    });
    let pieces = names(&bank.music.segments);
    let last = playlist.segments.len() - 1;
    rows.section("In this order", |rows| {
        for (index, piece) in playlist.segments.iter().enumerate() {
            let label = format!("{}.", index + 1);
            work.document
                .named(rows, &label, &pieces, None, Some(piece), |bank, to| {
                    if let Some(to) = to {
                        set(bank, &|playlist| playlist.segments[index].clone_from(&to));
                    }
                });
            match arrows(rows.ui(), index, last) {
                Some(Step::Up) => {
                    work.document.edit("Move Music", |bank| {
                        set(bank, &|playlist| playlist.segments.swap(index, index - 1));
                        Ok(())
                    });
                }
                Some(Step::Down) => {
                    work.document.edit("Move Music", |bank| {
                        set(bank, &|playlist| playlist.segments.swap(index, index + 1));
                        Ok(())
                    });
                }
                Some(Step::Out) => {
                    work.document.edit("Remove Music", |bank| {
                        set(bank, &|playlist| {
                            playlist.segments.remove(index);
                        });
                        Ok(())
                    });
                }
                None => {}
            }
        }
        if add(rows, "Add Music to List") {
            let used = |piece: &&String| playlist.segments.contains(piece);
            let new = pieces.iter().find(|piece| !used(piece));
            if let Some(new) = new.or(pieces.first()) {
                work.document.edit("Add Music", |bank| {
                    set(bank, &|playlist| playlist.segments.push(new.clone()));
                    Ok(())
                });
            }
        }
    });
}

enum Step {
    Up,
    Down,
    Out,
}

fn arrows(ui: &mut Ui, index: usize, last: usize) -> Option<Step> {
    let mut step = None;
    ui.horizontal(|ui| {
        let number = index + 1;
        let mut button = |icon, what: &str, enabled, to| {
            let name = format!("{what} {number}");
            let button = Button::icon_only(icon, &name);
            if ui.add_enabled(enabled, button).clicked() {
                step = Some(to);
            }
        };
        button(Icon::ChevronUp, "Earlier", index > 0, Step::Up);
        button(Icon::ChevronDown, "Later", index < last, Step::Down);
        button(Icon::Trash, "Take out", last > 0, Step::Out);
    });
    step
}

pub fn state(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(state) = bank.music.states.get(name) else {
        return;
    };
    let set = |bank: &mut SoundBank, to: &dyn Fn(&mut MusicStateDef)| {
        bank.music.states.get_mut(name).map(to);
    };
    rows.section("Music state", |rows| {
        work.name(rows, BankPart::State(name));
        let lists = names(&bank.music.playlists);
        let mut options = names(&bank.music.segments);
        let count = options.len();
        options.extend(lists.iter().cloned());
        let now = state.segment.as_deref().or(state.playlist.as_deref());
        const SAME: &str = "What plays already";
        let document = &mut *work.document;
        document.named(rows, "Plays", &options, Some(SAME), now, |bank, to| {
            let at = to
                .as_ref()
                .and_then(|to| options.iter().position(|o| o == to));
            let is_list = at.is_some_and(|at| at >= count);
            set(bank, &|state| {
                state.segment = to.clone().filter(|_| !is_list);
                state.playlist = to.clone().filter(|_| is_list);
            });
        });
    });
    rows.section("Sets parameters", |rows| {
        for def in bank.events.params.values() {
            let param = def.name.as_str();
            let now = state.params.get(param).copied();
            let document = &mut *work.document;
            let label = format!("Set {param}");
            document.toggle(rows, &label, now.is_some(), |bank, on| {
                set(bank, &|state| {
                    if on {
                        state.params.insert(param.to_owned(), def.default);
                    } else {
                        state.params.remove(param);
                    }
                });
            });
            let Some(now) = now else {
                continue;
            };
            let (low, high) = (f64::from(def.min), f64::from(def.max));
            let spec = NumberSpec::default().range(low, high);
            let spec = spec.speed((high - low) / 200.0).decimals(0, 3);
            document.number(rows, param, spec, None, now.into(), |bank, to| {
                set(bank, &|state| {
                    state.params.insert(param.to_owned(), to as f32);
                });
            });
        }
        if bank.events.params.is_empty() {
            note(rows, "The bank has no parameters yet.");
        }
    });
}

pub fn transition(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, index: usize) {
    let Some(link) = bank.music.transitions.get(index) else {
        return;
    };
    let set = |bank: &mut SoundBank, to: &dyn Fn(&mut MusicTransitionDef)| {
        bank.music.transitions.get_mut(index).map(to);
    };
    rows.section("Transition", |rows| {
        let pieces = names(&bank.music.segments);
        const ANY: &str = "Any music";
        let document = &mut *work.document;
        let now = link.from.as_deref();
        document.named(rows, "From", &pieces, Some(ANY), now, |bank, to| {
            set(bank, &|link| link.from.clone_from(&to));
        });
        let now = link.to.as_deref();
        document.named(rows, "To", &pieces, Some(ANY), now, |bank, to| {
            set(bank, &|link| link.to.clone_from(&to));
        });
        const SYNC: [&str; 5] = [
            "At once",
            "At the next beat",
            "At the next bar",
            "At a part of a beat",
            "At a marker",
        ];
        let (at, number) = match link.sync {
            SyncPoint::Immediate => (0, 0),
            SyncPoint::NextBeat => (1, 0),
            SyncPoint::NextBar => (2, 0),
            SyncPoint::NextGrid {
                subdivisions_per_beat,
            } => (3, subdivisions_per_beat),
            SyncPoint::NextMarker(id) => (4, id),
        };
        let sync = |at: usize, number: u32| match at {
            0 => SyncPoint::Immediate,
            1 => SyncPoint::NextBeat,
            2 => SyncPoint::NextBar,
            3 => SyncPoint::NextGrid {
                subdivisions_per_beat: number.max(1),
            },
            _ => SyncPoint::NextMarker(number),
        };
        document.choice(rows, "Begins", &SYNC, Some(at), |bank, at| {
            let number = if at == 3 { 4 } else { 1 };
            set(bank, &|link| link.sync = sync(at, number));
            Ok(())
        });
        if at > 2 {
            let label = if at == 3 { "Parts of a beat" } else { "Marker" };
            let low = if at == 3 { 1.0 } else { 0.0 };
            let spec = NumberSpec::whole().range(low, 1e9);
            document.number(rows, label, spec, None, number.into(), |bank, to| {
                set(bank, &|link| link.sync = sync(at, to as u32));
            });
        }
        let fade = f64::from(link.fade_secs);
        document.number(rows, "Fade", seconds(), Some(0.0), fade, |bank, to| {
            set(bank, &|link| link.fade_secs = to as f32);
        });
        let same = link.match_position;
        document.toggle(rows, "At the same place", same, |bank, on| {
            set(bank, &|link| link.match_position = on);
        });
    });
    rows.section("In between", |rows| {
        work.sound(
            rows,
            "Played over it",
            link.stinger.as_deref(),
            |bank, to| {
                set(bank, &|link| link.stinger.clone_from(&to));
            Ok(())
            },
        );
        let bridge = link.bridge.as_ref();
        let now = bridge.map(|(sound, _)| sound.as_str());
        work.sound(rows, "Played before it", now, |bank, to| {
            set(bank, &|link| {
                let gain = link.bridge.as_ref().map_or(1.0, |(_, gain)| *gain);
                link.bridge = to.clone().map(|to| (to, gain));
            });
            Ok(())
        });
        if let Some((_, gain)) = bridge {
            let (gain, spec) = (f64::from(*gain), twice());
            let document = &mut *work.document;
            document.number(rows, "Its volume", spec, Some(1.0), gain, |bank, to| {
                set(bank, &|link| {
                    if let Some((_, gain)) = &mut link.bridge {
                        *gain = to as f32;
                    }
                });
            });
        }
    });
    hear(rows, work, link);
}

/// Goes from one end to the other, if both are known.
fn hear(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, link: &MusicTransitionDef) {
    let now = work.trial.position().map(|(name, _)| name.to_owned());
    let (Some(from), Some(to)) = (&link.from, &link.to) else {
        note(rows, "Choose both ends to hear it here.");
        return;
    };
    let there = now.as_ref() == Some(from);
    let (label, next) = match there {
        true => (format!("Go to {to}"), to),
        false => (format!("Play {from} First"), from),
    };
    let ui = rows.ui();
    if ui.add(Button::new(&label).icon(Icon::Play)).clicked() {
        if !there {
            work.trial.stop();
        }
        work.trial.play(crate::Tune::Music(next.clone()));
    }
    if let Some((name, left)) = work.trial.next() {
        let weak = Palette::of(ui).text_weak;
        ui.colored_label(weak, format!("{name} begins in {left:.1} s"));
    }
}
