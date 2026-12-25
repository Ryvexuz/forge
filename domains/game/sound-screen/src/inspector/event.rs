//! An event, and the parts of its tree.

use std::f32::consts::TAU;

use game_audio::{
    ClipRef, ContainerNode, DistanceModel, EventDef, LoopRegion, ParamBinding, ParamCurve,
    ParamTarget, SoundCone, VirtualizeMode,
};
use game_runtime::world::{BUSES, BankPart, SoundBank};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::{Axis, Points};
use studio_ui::controls::property::Rows;

use super::{NONE, Work, add, bus_title, decibels, hertz, names, note, seconds, semitones, twice};
use crate::nodes::{self, Group, Key, ROOT};

fn change(bank: &mut SoundBank, name: &str, change: impl FnOnce(&mut EventDef)) {
    if let Some(event) = bank.event_mut(name) {
        change(event);
    }
}

pub fn show(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(event) = bank.event(name) else {
        return;
    };
    if let [key] = work.selected[..]
        && (key != ROOT || matches!(event.root, ContainerNode::Clip(_)))
    {
        one_part(rows, work, event, key);
    } else if work.selected.len() < 2 {
        rows.section("Plays", |rows| group(rows, work, event, ROOT));
    }
    rows.section("Event", |rows| {
        work.name(rows, BankPart::Event(name));
        let titles = BUSES.map(bus_title);
        let titles = [0, 1, 2, 3, 4].map(|at| titles[at].as_str());
        let mut buses = BUSES.iter();
        let now = buses.position(|bus| bus.eq_ignore_ascii_case(&event.bus_name));
        work.document
            .choice(rows, "Goes to", &titles, now, |bank, at| {
                change(bank, name, |event| event.bus_name = BUSES[at].to_owned());
                Ok(())
            });
        repeats(rows, work, bank, event);
        let spec = NumberSpec::whole().range(0.0, 255.0);
        let now = f64::from(event.priority);
        let document = &mut *work.document;
        document.number(rows, "Importance", spec, Some(128.0), now, |bank, to| {
            change(bank, name, |event| event.priority = to as u8);
        });
        let limits = names(&bank.events.concurrency_groups);
        let now = event.concurrency_group.as_deref();
        document.named(rows, "Limit", &limits, Some(NONE), now, |bank, to| {
            change(bank, name, |event| event.concurrency_group = to);
        });
        const SILENT: [(&str, VirtualizeMode); 3] = [
            ("Plays all the same", VirtualizeMode::Disabled),
            ("Goes on unheard", VirtualizeMode::PlayWhenSilent),
            ("Starts again later", VirtualizeMode::RestartOnResume),
        ];
        let options = SILENT.map(|(name, _)| name);
        let now = SILENT
            .iter()
            .position(|(_, mode)| *mode == event.virtualize);
        document.choice(rows, "Unheard", &options, now, |bank, at| {
            change(bank, name, |event| event.virtualize = SILENT[at].1);
            Ok(())
        });
    });
    rows.section("Sound", |rows| {
        spread(
            rows,
            work,
            ("Volume", decibels()),
            event.volume_db,
            |bank, to| {
                change(bank, name, |event| event.volume_db = to);
            },
        );
        spread(
            rows,
            work,
            ("Pitch", semitones()),
            event.pitch_st,
            |bank, to| {
                change(bank, name, |event| event.pitch_st = to);
            },
        );
        let (from, to) = event.delay_ms;
        let (from, to) = (f64::from(from) / 1e3, f64::from(to) / 1e3);
        let document = &mut *work.document;
        document.number(rows, "Waits", seconds(), Some(0.0), from, |bank, new| {
            change(bank, name, |event| {
                // As much longer at most as before.
                let longest = new + (to - from);
                event.delay_ms = ((new * 1e3) as f32, (longest * 1e3) as f32);
            });
        });
        let spec = seconds().range(from, 600.0);
        document.number(rows, "At most", spec, Some(from), to, |bank, new| {
            change(bank, name, |event| event.delay_ms.1 = (new * 1e3) as f32);
        });
        let (share, now) = (NumberSpec::percent(), f64::from(event.reverb_send));
        document.number(rows, "Reverb", share, Some(0.0), now, |bank, to| {
            change(bank, name, |event| event.reverb_send = to as f32);
        });
    });
    distance(rows, work, event);
    direction(rows, work, event);
    follows(rows, work, bank, event);
}

/// A value and how far chance may take it from there.
fn spread(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    (name, spec): (&str, NumberSpec),
    (low, high): (f32, f32),
    set: impl Fn(&mut SoundBank, (f32, f32)),
) {
    let (low, high) = (f64::from(low), f64::from(high));
    // What the file says in decimals comes back in decimals.
    let tidy = |value: f64| (value * 1e4).round() / 1e4;
    let (middle, away) = (tidy((low + high) / 2.0), tidy((high - low) / 2.0));
    let ends = |middle: f64, away: f64| {
        let (low, high) = (tidy(middle - away), tidy(middle + away));
        (low as f32, high as f32)
    };
    let document = &mut *work.document;
    document.number(rows, name, spec, Some(0.0), middle, |bank, to| {
        set(bank, ends(to, away));
    });
    let label = format!("{name} ±");
    let spec = spec.range(0.0, spec.max);
    document.number(rows, &label, spec, Some(0.0), away, |bank, to| {
        set(bank, ends(middle, to));
    });
}

fn repeats(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, event: &EventDef) {
    let name = event.name.as_str();
    const LOOPS: [&str; 3] = ["Once", "Again and again", "Repeats a part"];
    let now = match event.loop_region {
        Some(_) => 2,
        None => usize::from(bank.loop_whole_events.contains(name)),
    };
    let document = &mut *work.document;
    document.choice(rows, "Plays", &LOOPS, Some(now), |bank, at| {
        if at == 1 {
            bank.loop_whole_events.insert(name.to_owned());
        } else {
            bank.loop_whole_events.remove(name);
        }
        change(bank, name, |event| {
            event.loop_region = (at == 2).then(|| LoopRegion::new(0, 48_000)).flatten();
        });
        Ok(())
    });
    if let Some(part) = event.loop_region {
        // The ends can be dragged in the picture as well.
        let whole = NumberSpec::whole().speed(10.0);
        let (from, to) = (part.start_frame, part.end_frame);
        let spec = whole.range(0.0, to as f64 - 1.0);
        document.number(rows, "From sample", spec, None, from as f64, |bank, new| {
            change(bank, name, |event| {
                event.loop_region = LoopRegion::new(new as u64, to);
            });
        });
        let spec = whole.range(from as f64 + 1.0, 1e12);
        document.number(rows, "To sample", spec, None, to as f64, |bank, new| {
            change(bank, name, |event| {
                event.loop_region = LoopRegion::new(from, new as u64);
            });
        });
    }
}

fn metres() -> NumberSpec {
    NumberSpec::length().range(0.01, 10_000.0).speed(0.1)
}

fn distance(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, event: &EventDef) {
    let name = event.name.as_str();
    let set = |bank: &mut SoundBank, to: Option<DistanceModel>| {
        change(bank, name, |event| event.attenuation = to);
    };
    rows.section("Distance", |rows| {
        const KINDS: [&str; 4] = ["As usual", "Like in nature", "Evenly", "By a curve"];
        let now = match event.attenuation {
            None => 0,
            Some(DistanceModel::Inverse { .. }) => 1,
            Some(DistanceModel::Linear { .. }) => 2,
            Some(DistanceModel::CustomCurve { .. }) => 3,
        };
        // As far as it was heard before.
        let (near, far) = match event.attenuation {
            None => (1.0, 30.0),
            Some(
                DistanceModel::Inverse {
                    ref_distance,
                    max_distance,
                    ..
                }
                | DistanceModel::Linear {
                    ref_distance,
                    max_distance,
                },
            ) => (ref_distance, max_distance.max(ref_distance + 0.01)),
            Some(DistanceModel::CustomCurve { points, len }) => {
                let points = &points[..len.min(points.len())];
                let first = points.first().map_or(1.0, |point| point.0.max(0.01));
                let last = points.last().map_or(30.0, |point| point.0);
                (first, last.max(first + 0.01))
            }
        };
        let document = &mut *work.document;
        document.choice(rows, "Gets quieter", &KINDS, Some(now), |bank, at| {
            let to = match at {
                0 => None,
                1 => Some(DistanceModel::Inverse {
                    ref_distance: near,
                    max_distance: far,
                    rolloff: 1.0,
                }),
                2 => Some(DistanceModel::Linear {
                    ref_distance: near,
                    max_distance: far,
                }),
                _ => Some(DistanceModel::custom_curve(&[(near, 1.0), (far, 0.0)])),
            };
            set(bank, to);
            Ok(())
        });
        match event.attenuation {
            None => {}
            Some(DistanceModel::Inverse {
                ref_distance,
                max_distance,
                rolloff,
            }) => {
                let model = move |near: f64, far: f64, rolloff: f64| {
                    Some(DistanceModel::Inverse {
                        ref_distance: near as f32,
                        max_distance: far.max(near) as f32,
                        rolloff: rolloff as f32,
                    })
                };
                let near = f64::from(ref_distance);
                let (far, steep) = (f64::from(max_distance), f64::from(rolloff));
                document.number(rows, "In full up to", metres(), None, near, |bank, to| {
                    set(bank, model(to, far, steep));
                });
                let spec = metres().range(near, 10_000.0);
                document.number(rows, "No quieter after", spec, None, far, |bank, to| {
                    set(bank, model(near, to, steep));
                });
                let spec = NumberSpec::default().range(0.0, 10.0);
                let spec = spec.speed(0.01).decimals(0, 2);
                document.number(rows, "How fast", spec, Some(1.0), steep, |bank, to| {
                    set(bank, model(near, far, to));
                });
            }
            Some(DistanceModel::Linear {
                ref_distance,
                max_distance,
            }) => {
                let model = |near: f64, far: f64| {
                    Some(DistanceModel::Linear {
                        ref_distance: near as f32,
                        max_distance: far.max(near + 0.01) as f32,
                    })
                };
                let (near, far) = (f64::from(ref_distance), f64::from(max_distance));
                document.number(rows, "In full up to", metres(), None, near, |bank, to| {
                    set(bank, model(to, far));
                });
                let spec = metres().range(near + 0.01, 10_000.0);
                document.number(rows, "Silent after", spec, None, far, |bank, to| {
                    set(bank, model(near, to));
                });
            }
            Some(DistanceModel::CustomCurve { points, len }) => {
                let known = &points[..len.min(points.len())];
                let mut points: Vec<[f64; 2]> = (known.iter())
                    .map(|&(x, y)| [f64::from(x), f64::from(y)])
                    .collect();
                // With room to go on, but not while the last point is dragged.
                let far = f64::from(far);
                let room = 10.0_f64.powf(far.log10().floor());
                let across = NumberSpec::length().range(0.0, (far / room).ceil() * room);
                let done = Points::new(
                    "Volume by distance",
                    Axis::new("Metres", across.speed(far / 200.0)),
                    Axis::new("Loudness", NumberSpec::percent()),
                )
                .most(game_audio::MAX_CURVE_POINTS)
                .now(Some(f64::from(work.trial.distance)))
                .show(rows.ui(), &mut points);
                document.apply("Volume by distance", done.edit, |bank| {
                    let points = points.iter().map(|&[x, y]| (x as f32, y as f32));
                    let points: Vec<(f32, f32)> = points.collect();
                    set(bank, Some(DistanceModel::custom_curve(&points)));
                    Ok(())
                });
                let spec = metres().range(0.02, 10_000.0);
                document.number(rows, "Reaches", spec, None, far, |bank, to| {
                    // The whole curve becomes wider.
                    let points = known.iter().map(|&(x, y)| (x * (to / far) as f32, y));
                    let points: Vec<(f32, f32)> = points.collect();
                    set(bank, Some(DistanceModel::custom_curve(&points)));
                });
            }
        }
    });
}

fn direction(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, event: &EventDef) {
    let name = event.name.as_str();
    rows.section("Direction", |rows| {
        let document = &mut *work.document;
        let on = event.cone.is_some();
        document.toggle(rows, "In front", on, |bank, on| {
            change(bank, name, |event| {
                event.cone = on.then_some(SoundCone {
                    inner_angle_rad: 90.0_f32.to_radians(),
                    outer_angle_rad: 180.0_f32.to_radians(),
                    outer_gain: 0.25,
                    outer_lpf_hz: None,
                });
            });
        });
        let Some(cone) = event.cone else {
            return;
        };
        let set = |bank: &mut SoundBank, change_cone: &dyn Fn(&mut SoundCone)| {
            change(bank, name, |event| {
                event.cone.as_mut().map(change_cone);
            });
        };
        let (inner, outer) = (cone.inner_angle_rad, cone.outer_angle_rad);
        let spec = NumberSpec::angle().range(0.0, f64::from(outer));
        document.number(
            rows,
            "In full within",
            spec,
            None,
            inner.into(),
            |bank, to| {
                set(bank, &|cone| cone.inner_angle_rad = to as f32);
            },
        );
        let spec = NumberSpec::angle().range(inner.into(), TAU.into());
        document.number(
            rows,
            "Quiet outside",
            spec,
            None,
            outer.into(),
            |bank, to| {
                set(bank, &|cone| cone.outer_angle_rad = to as f32);
            },
        );
        let (share, gain) = (NumberSpec::percent(), f64::from(cone.outer_gain));
        document.number(rows, "Volume behind", share, None, gain, |bank, to| {
            set(bank, &|cone| cone.outer_gain = to as f32);
        });
        let muffled = cone.outer_lpf_hz;
        document.toggle(rows, "Muffled behind", muffled.is_some(), |bank, on| {
            set(bank, &|cone| cone.outer_lpf_hz = on.then_some(2000.0));
        });
        if let Some(cutoff) = muffled {
            document.number(rows, "Up to", hertz(), None, cutoff.into(), |bank, to| {
                set(bank, &|cone| cone.outer_lpf_hz = Some(to as f32));
            });
        }
    });
}

const TARGETS: [&str; 4] = ["Volume", "Pitch", "Filter", "A layer"];

/// The values that a target can have, and the two ends of a new curve.
fn target(at: usize, layer: &str) -> (ParamTarget, [f32; 2]) {
    match at {
        0 => (ParamTarget::VolumeDb, [-24.0, 0.0]),
        1 => (ParamTarget::PitchSt, [-12.0, 12.0]),
        2 => (ParamTarget::LowPassHz, [500.0, 20_000.0]),
        _ => (ParamTarget::LayerBlend(layer.to_owned()), [0.0, 1.0]),
    }
}

/// What follows the parameters of the bank.
fn follows(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, event: &EventDef) {
    let name = event.name.as_str();
    let params = names(&bank.events.params);
    let layers = nodes::layer_names(&event.root);
    let first_layer = layers.first().map_or("", String::as_str);
    let ends = |param: &str| {
        let def = bank.events.params.get(param);
        def.map_or([0.0, 1.0], |def| [def.min, def.max.max(def.min + 1e-3)])
    };
    let line = |param: &str, [low, high]: [f32; 2]| {
        let [from, to] = ends(param);
        ParamCurve {
            points: vec![(from, low), (to, high)],
        }
    };
    rows.section("Follows parameters", |rows| {
        for (index, binding) in event.bindings.iter().enumerate() {
            let at = match &binding.target {
                ParamTarget::VolumeDb => 0,
                ParamTarget::PitchSt => 1,
                ParamTarget::LowPassHz => 2,
                ParamTarget::LayerBlend(_) => 3,
            };
            let set = |bank: &mut SoundBank, to: &dyn Fn(&mut ParamBinding)| {
                change(bank, name, |event| {
                    event.bindings.get_mut(index).map(to);
                });
            };
            let title = format!("{} by {}", TARGETS[at], binding.param);
            let title = match event.bindings[..index].iter().any(|b| b == binding) {
                true => format!("{title} ({})", index + 1),
                false => title,
            };
            let gone = rows.removable_section(&title, |rows| {
                let document = &mut *work.document;
                let now = Some(binding.param.as_str());
                document.named(rows, "Parameter", &params, None, now, |bank, to| {
                    let Some(to) = to else {
                        return;
                    };
                    // The curve keeps its shape over the new values.
                    let ([a, b], [c, d]) = (ends(&binding.param), ends(&to));
                    set(bank, &|binding| {
                        binding.param.clone_from(&to);
                        for point in &mut binding.curve.points {
                            point.0 = c + (point.0 - a) / (b - a) * (d - c);
                        }
                    });
                });
                document.choice(rows, "Changes", &TARGETS, Some(at), |bank, at| {
                    if at == 3 && layers.is_empty() {
                        return Err("the event has no layers".to_owned());
                    }
                    let (target, span) = target(at, first_layer);
                    set(bank, &|binding| {
                        binding.target = target.clone();
                        binding.curve = line(&binding.param, span);
                    });
                    Ok(())
                });
                if let ParamTarget::LayerBlend(layer) = &binding.target {
                    let now = Some(layer.as_str());
                    document.named(rows, "Layer", &layers, None, now, |bank, to| {
                        if let Some(to) = to {
                            set(bank, &|binding| {
                                binding.target = ParamTarget::LayerBlend(to.clone());
                            });
                        }
                    });
                }
                let up = match at {
                    0 => Axis::new("Volume", decibels().range(-60.0, 12.0)),
                    1 => Axis::new("Pitch", semitones()),
                    2 => Axis::new("Up to", hertz()).doubles(),
                    _ => Axis::new("Loudness", twice()),
                };
                let curve = &binding.curve;
                work.curve(rows, "Curve", &binding.param, up, curve, |bank, to| {
                    set(bank, &|binding| binding.curve.clone_from(&to));
                });
            });
            if gone {
                work.document.edit("Remove Curve", |bank| {
                    change(bank, name, |event| {
                        event.bindings.remove(index);
                    });
                    Ok(())
                });
            }
        }
        match params.first() {
            None => note(rows, "The bank has no parameters yet."),
            Some(first) => {
                if add(rows, "Add Curve") {
                    let (target, span) = target(0, first_layer);
                    let new = ParamBinding {
                        param: first.clone(),
                        target,
                        curve: line(first, span),
                    };
                    work.document.edit("Add Curve", |bank| {
                        change(bank, name, |event| event.bindings.push(new));
                        Ok(())
                    });
                }
            }
        }
    });
}

/// A file or a group in the tree, and what it is in the group around it.
fn one_part(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, event: &EventDef, key: Key) {
    let name = event.name.as_str();
    let Some(node) = nodes::find(&event.root, key) else {
        return;
    };
    let title = match node {
        ContainerNode::Clip(_) => "File",
        _ => "Group",
    };
    rows.section(title, |rows| {
        if let Some(own) = nodes::name_of(&event.root, key) {
            let label = match nodes::layer(&event.root, key) {
                Some(_) => "Layer",
                None => "Plays when it is",
            };
            let document = &mut *work.document;
            document.whole_text(rows, label, own, |bank, to| match bank.event_mut(name) {
                Some(event) => nodes::rename(event, key, &to),
                None => Ok(()),
            });
        }
        if let Some(layer) = nodes::layer(&event.root, key) {
            let gain = f64::from(layer.gain_db);
            let document = &mut *work.document;
            let label = "Layer volume";
            document.number(rows, label, decibels(), Some(0.0), gain, |bank, to| {
                change(bank, name, |event| {
                    if let Some(layer) = nodes::layer_mut(&mut event.root, key) {
                        layer.gain_db = to as f32;
                    }
                });
            });
        }
        match node {
            ContainerNode::Clip(clip) => {
                let around = nodes::group_of(&event.root, key);
                let by_chance = matches!(around, Some(ContainerNode::Random { .. }));
                file(rows, work, (name, key), clip, by_chance);
            }
            _ => group(rows, work, event, key),
        }
    });
}

fn file(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    (name, key): (&str, Key),
    clip: &ClipRef,
    by_chance: bool,
) {
    let set = |bank: &mut SoundBank, to: &dyn Fn(&mut ClipRef)| {
        change(bank, name, |event| {
            if let Some(ContainerNode::Clip(clip)) = nodes::find_mut(&mut event.root, key) {
                to(clip);
            }
        });
    };
    work.sound(rows, "Sound", Some(&clip.path), |bank, to| {
        let to = to.ok_or("an event needs a sound to play")?;
        set(bank, &|clip| clip.path.clone_from(&to));
        Ok(())
    });
    let document = &mut *work.document;
    let gain = f64::from(clip.gain_db);
    document.number(rows, "Volume", decibels(), Some(0.0), gain, |bank, to| {
        set(bank, &|clip| clip.gain_db = to as f32);
    });
    let pitch = f64::from(clip.pitch_st);
    document.number(rows, "Pitch", semitones(), Some(0.0), pitch, |bank, to| {
        set(bank, &|clip| clip.pitch_st = to as f32);
    });
    if by_chance {
        let spec = NumberSpec::default().range(0.0, 100.0);
        let spec = spec.speed(0.02).decimals(0, 2);
        let weight = f64::from(clip.weight);
        document.number(rows, "Chance", spec, Some(1.0), weight, |bank, to| {
            set(bank, &|clip| clip.weight = to as f32);
        });
    }
    document.toggle(rows, "Read while it plays", clip.stream, |bank, on| {
        set(bank, &|clip| clip.stream = on);
    });
}

/// How a group plays its parts.
fn group(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, event: &EventDef, key: Key) {
    let name = event.name.as_str();
    let Some(node) = nodes::find(&event.root, key) else {
        return;
    };
    let set = |bank: &mut SoundBank, to: &dyn Fn(&mut ContainerNode)| {
        change(bank, name, |event| {
            nodes::find_mut(&mut event.root, key).map(to);
        });
    };
    let document = &mut *work.document;
    let Some(now) = Group::of(node) else {
        // A single file.
        return;
    };
    let now = Some(now.index());
    document.choice(rows, "Its sounds", &Group::NAMES, now, |bank, at| {
        set(bank, &|node| nodes::regroup(node, Group::ALL[at]));
        Ok(())
    });
    match node {
        ContainerNode::Random { avoid_repeat, .. } => {
            document.toggle(rows, "Never twice in a row", *avoid_repeat, |bank, on| {
                set(bank, &|node| {
                    if let ContainerNode::Random { avoid_repeat, .. } = node {
                        *avoid_repeat = on;
                    }
                });
            });
        }
        ContainerNode::Switch { state_name, .. } => {
            document.whole_text(rows, "State", state_name, |bank, to| {
                let to = to.trim();
                if to.is_empty() {
                    return Err("the state needs a name".to_owned());
                }
                set(bank, &|node| {
                    if let ContainerNode::Switch { state_name, .. } = node {
                        to.clone_into(state_name);
                    }
                });
                Ok(())
            });
        }
        _ => {}
    }
}
