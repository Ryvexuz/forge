use super::{Bounce, MidiTrack, Project, RATE, Result, Strip, floats, insert::BLOCK, lane, sample};
use crate::AutomationLane;
use crate::{DawSession, MASTER_BUS, MidiClip, MidiNote};
use audio_dsp::plugin::ClapPluginInstance;

fn wav(samples: &[[f64; 2]]) -> Result<Vec<u8>> {
    // Use the signed 16-bit scale both ways, preserving the code -32768.
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for &v in samples.iter().flatten() {
        if !v.is_finite() || v.abs() > 1.0 + 1e-12 {
            return Err("stem overload, lower the strip level".into());
        }
        pcm.push((v * 32768.).round() as i16);
    }
    Ok(mediaio::encode_pcm16_stereo_wav_bytes(RATE, &pcm))
}

/// Places `source` at `start` on an `n`-frame timeline through one strip.
fn route(
    name: &str,
    strip: &Strip,
    start: usize,
    n: usize,
    source: Vec<[f64; 2]>,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<Vec<[f64; 2]>> {
    // One stem includes both the direct fader and its own pre-fader
    // delay return. Keep headroom until the master session limits the sum.
    let mut session = DawSession::new(RATE, 2, 2, 32.);
    if !strip.send.is_empty() {
        let delay = strip.delay_samples as usize;
        let aux = session
            .add_bus("Echo", 1., delay, strip.feedback)
            .map_err(|e| e.to_string())?;
        let id = session.add_track("Send").map_err(|e| e.to_string())?;
        let send = session.tracks.get_mut(&id).unwrap();
        send.output_bus = aux;
        send.pan = strip.pan;
        send.mute = strip.mute;
        let amount = lane(&strip.send, n, 0.)?;
        send.audio_clip.resize(n, [0.; 2]);
        for (i, frame) in source.iter().enumerate() {
            if i.is_multiple_of(BLOCK) {
                checkpoint()?;
            }
            let dry = start + i;
            if dry + delay >= n {
                break;
            }
            send.audio_clip[dry + delay] = frame.map(|s| s * amount.value_at(dry as u64));
        }
    }
    let id = session.add_track(name).map_err(|e| e.to_string())?;
    let track = session.tracks.get_mut(&id).unwrap();
    track.pan = strip.pan;
    track.mute = strip.mute;
    track.gain_lane = lane(&strip.gain, n, 1.)?;
    if start == 0 {
        track.audio_clip = source;
    } else {
        track.audio_clip.reserve(start + source.len());
        track.audio_clip.resize(start, [0.; 2]);
        track.audio_clip.extend(source);
    }
    checkpoint()?;
    session
        .mixdown_stereo(n, 120.)
        .map(|(out, _)| out)
        .map_err(|e| e.to_string())
}

impl MidiTrack {
    /// Built-in synth over the whole song. One clip tick is one sample
    /// (`ticks_per_beat` = rate at 60 BPM), so note edges are sample-exact.
    fn synth(&self, n: usize) -> Result<Vec<[f64; 2]>> {
        let mut clip = MidiClip::new(RATE);
        for note in &self.notes {
            clip.add_note(MidiNote {
                pitch: note.pitch as u8,
                velocity: note.velocity as u8,
                start_tick: sample(note.tick)? as u64,
                duration_ticks: sample(note.length)? as u64,
            })
            .map_err(|e| e.to_string())?;
        }
        Ok(clip.render_stereo(n, RATE, 60.))
    }
}

/// Floating-point stereo stems of one offline pass, before PCM16 encoding.
///
/// Every stem lands in the master at unity, so below the limiter ceiling
/// `master` equals the master gain times the sum of `tracks` and `buses`.
#[derive(Debug, Clone, PartialEq)]
pub struct StemRender {
    /// Take and MIDI track stems in stem order, each its post-fader signal
    /// plus its own strip delay return.
    pub tracks: Vec<(String, Vec<[f64; 2]>)>,
    /// Aux bus returns in [`Project::aux_buses`] order, after bus gain and mute.
    pub buses: Vec<(String, Vec<[f64; 2]>)>,
    /// Master after master gain, mute and the soft limiter (ceiling 0.98).
    pub master: Vec<[f64; 2]>,
}

impl Project {
    /// Send the post-insert signal to each return before moving it into
    /// the direct strip. This keeps a second full copy of every routed take
    /// out of the render, including when the direct controls are deferred.
    fn feed_returns(
        &self,
        inputs: &mut [Vec<[f64; 2]>],
        name: &str,
        strip: &Strip,
        start: usize,
        source: &[[f64; 2]],
        checkpoint: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if strip.mute || inputs.is_empty() {
            return Ok(());
        }
        let n = inputs[0].len();
        let gain = lane(&strip.gain, n, 1.)?;
        // The same constant-power pan law as DawSession::mixdown_stereo.
        let angle = (strip.pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
        let (pan_l, pan_r) = (angle.cos(), angle.sin());
        for send in self.routing.sends.iter().filter(|s| s.track == name) {
            let bus = self
                .routing
                .bus(&send.bus)
                .ok_or("send to an unknown aux bus")?;
            let level: AutomationLane = lane(&send.automation, n, send.level)?;
            for (i, frame) in source.iter().enumerate() {
                if i.is_multiple_of(BLOCK) {
                    checkpoint()?;
                }
                let at = start + i;
                if at >= n {
                    break;
                }
                let tapped = if send.pre_fader {
                    *frame
                } else {
                    let g = gain.value_at(at as u64) * std::f64::consts::SQRT_2;
                    [frame[0] * g * pan_l, frame[1] * g * pan_r]
                };
                let amount = level.value_at(at as u64);
                inputs[bus][at][0] += tapped[0] * amount;
                inputs[bus][at][1] += tapped[1] * amount;
            }
        }
        Ok(())
    }

    /// Render floating-point track and aux stems once for an external mixer.
    /// That mixer applies pan and mute, and applies gain wherever the matching
    /// entry of external_gain is true (tracks followed by buses). Sends still
    /// tap the original post-insert signal with the song's actual strip settings.
    /// No master is mixed here. Convert each stem on completion so that output
    /// in a smaller representation does not require an entire intermediate mix.
    /// The progress callback receives the number of completed stems and the
    /// total. Returning an error interrupts the pass.
    pub fn render_mixdown_stems<T>(
        &self,
        plugins: Vec<ClapPluginInstance>,
        external_gain: &[bool],
        mut progress: impl FnMut(usize, usize) -> Result<()>,
        convert: impl FnMut(&str, Vec<[f64; 2]>) -> T,
    ) -> Result<Vec<T>> {
        if external_gain.len() != self.data.tracks() + self.routing.buses.len() {
            return Err("expected one gain setting per track and aux bus".into());
        }
        self.stems(plugins, Some(external_gain), &mut progress, convert)
    }

    fn stems<T>(
        &self,
        plugins: Vec<ClapPluginInstance>,
        external_gain: Option<&[bool]>,
        progress: &mut dyn FnMut(usize, usize) -> Result<()>,
        mut convert: impl FnMut(&str, Vec<[f64; 2]>) -> T,
    ) -> Result<Vec<T>> {
        self.check(&self.data)?;
        if self.data.tracks() == 0 {
            return Err("no takes".into());
        }
        if self.data.inserts.len() != plugins.len() {
            return Err("expected one instance per saved insert".into());
        }
        let mut plugins: Vec<Option<ClapPluginInstance>> = plugins.into_iter().map(Some).collect();
        let states = self.state_ranges();
        let n = sample(self.data.duration)?;
        let total = self.data.tracks() + self.routing.buses.len();
        progress(0, total)?;
        let mut inputs = Vec::with_capacity(self.routing.buses.len());
        for _ in &self.routing.buses {
            inputs.push(vec![[0.0_f64; 2]; n]);
            progress(0, total)?;
        }
        let mut out = Vec::with_capacity(total);
        let mut track =
            |name: &str, strip: &Strip, start: usize, mut source: Vec<[f64; 2]>| -> Result<()> {
                let index = out.len();
                let mut checkpoint = || progress(index, total);
                checkpoint()?;
                for (i, fx) in self.data.inserts.iter().enumerate() {
                    if fx.track == name {
                        checkpoint()?;
                        let plugin = plugins[i].take().ok_or("missing CLAP insert")?;
                        fx.process(
                            plugin,
                            &self.state[states[i].clone()],
                            start,
                            &mut source,
                            &mut checkpoint,
                        )?;
                    }
                }
                self.feed_returns(&mut inputs, name, strip, start, &source, &mut checkpoint)?;
                let mut neutral;
                let direct = if let Some(external) = external_gain {
                    neutral = strip.clone();
                    neutral.pan = 0.;
                    neutral.mute = false;
                    if external[index] {
                        neutral.gain.clear();
                    }
                    &neutral
                } else {
                    strip
                };
                checkpoint()?;
                let stem = route(name, direct, start, n, source, &mut checkpoint)?;
                checkpoint()?;
                out.push(convert(name, stem));
                progress(out.len(), total)
            };
        for (t, audio) in self.data.takes.iter().zip(&self.audio) {
            let offset = sample(t.source_in)?;
            let source = floats(&audio[offset..offset + sample(t.length)?]);
            track(&t.name, &t.strip, sample(t.start)?, source)?;
        }
        for m in &self.data.midi {
            track(&m.name, &m.strip, 0, m.synth(n)?)?;
        }
        for (bus, input) in self.routing.buses.iter().zip(inputs) {
            let delay = bus.delay_samples as usize;
            let mut wet = if delay == 0 {
                input
            } else {
                let mut wet = vec![[0.0_f64; 2]; n];
                for i in delay..n {
                    if i.is_multiple_of(BLOCK) {
                        progress(out.len(), total)?;
                    }
                    for ch in 0..2 {
                        wet[i][ch] = input[i - delay][ch] + bus.feedback * wet[i - delay][ch];
                    }
                }
                wet
            };
            let gain = match external_gain {
                Some(external) if external[out.len()] => 1.,
                None if bus.mute => 0.,
                _ => bus.gain,
            };
            if gain != 1. {
                for block in wet.chunks_mut(BLOCK) {
                    progress(out.len(), total)?;
                    for frame in block {
                        *frame = frame.map(|v| v * gain);
                    }
                }
            }
            progress(out.len(), total)?;
            out.push(convert(&bus.name, wet));
            progress(out.len(), total)?;
        }
        Ok(out)
    }

    /// Renders every track stem, every aux bus return and the master of one
    /// fresh offline pass in floating point, with one fresh matching CLAP
    /// instance per insert in [`Project::inserts`] order. Without aux buses
    /// the tracks and master are exactly what [`Project::bounce_chain`]
    /// encodes.
    pub fn render_bus_stems(&self, plugins: Vec<ClapPluginInstance>) -> Result<StemRender> {
        let mut tracks = self.stems(plugins, None, &mut |_, _| Ok(()), |name, stem| {
            (name.to_owned(), stem)
        })?;
        let buses = tracks.split_off(self.data.tracks());
        let n = sample(self.data.duration)?;
        let mut session = DawSession::new(RATE, tracks.len() + buses.len(), 1, 0.98);
        let master = session.buses.get_mut(&MASTER_BUS).unwrap();
        master.gain = self.data.master_gain;
        master.mute = self.data.master_mute;
        let names: Vec<String> = tracks
            .iter()
            .chain(&buses)
            .map(|(name, _)| name.clone())
            .collect();
        let track_count = tracks.len();
        // Stems move into the session and back, so no stem is copied.
        for (name, samples) in tracks.into_iter().chain(buses) {
            let id = session.add_track(&name).map_err(|e| e.to_string())?;
            session.tracks.get_mut(&id).unwrap().audio_clip = samples;
        }
        let (master, _) = session.mixdown_stereo(n, 120.).map_err(|e| e.to_string())?;
        // Track ids ascend in insertion order.
        let mut stems: Vec<(String, Vec<[f64; 2]>)> = names
            .into_iter()
            .zip(
                std::mem::take(&mut session.tracks)
                    .into_values()
                    .map(|t| t.audio_clip),
            )
            .collect();
        let buses = stems.split_off(track_count);
        Ok(StemRender {
            tracks: stems,
            buses,
            master,
        })
    }

    /// Render a fresh offline pass. A project with a CLAP insert requires a
    /// matching fresh instance supplied by the caller. Failed passes return no audio.
    pub fn bounce(&self, plugin: Option<ClapPluginInstance>) -> Result<Bounce> {
        self.bounce_chain(plugin.into_iter().collect())
    }

    /// Render with one fresh matching instance per insert, in
    /// [`Project::inserts`] order. Each track runs its chain in that order
    /// before its strip. Failed passes return no audio.
    pub fn bounce_chain(&self, plugins: Vec<ClapPluginInstance>) -> Result<Bounce> {
        let render = self.render_bus_stems(plugins)?;
        let mut stems = vec![];
        for (name, samples) in render.tracks.iter().chain(&render.buses) {
            stems.push((name.clone(), wav(samples)?));
        }
        Ok(Bounce {
            master: wav(&render.master)?,
            stems,
        })
    }
}

#[cfg(test)]
mod mixdown_worker {
    use super::*;
    use crate::project::{Bus, Point, TrackSend};
    use std::cell::Cell;
    use timeline::time::Time;

    #[test]
    fn converted_stems_keep_the_original_send_and_can_be_interrupted_between_outputs() {
        let time = |n| Time::from_samples(n, i64::from(RATE)).unwrap();
        let mut song = Project::new_v2(time(1024)).unwrap();
        song.record("input", time(5), &[[8192, -4096]]).unwrap();
        song.set_strip(
            "input",
            Strip {
                gain: vec![Point {
                    tick: 0,
                    value: 0.5,
                }],
                pan: 1.,
                ..Strip::default()
            },
        )
        .unwrap();
        song.add_aux_bus(Bus {
            gain: 0.25,
            delay_samples: 8,
            ..Bus::new("aux")
        })
        .unwrap();
        song.add_track_send(TrackSend::new("input", "aux", 0.5))
            .unwrap();

        // Only the sampled frames survive conversion. Progress must not
        // report a stem finished while the renderer still holds it.
        let converted = Cell::new(0);
        let first = |name: &str, frames: Vec<[f64; 2]>| {
            converted.set(converted.get() + 1);
            let index = if name == "input" { 5 } else { 13 };
            frames[index]
        };
        let frames = song
            .render_mixdown_stems(
                vec![],
                &[true, true],
                |done, total| {
                    assert_eq!(total, 2);
                    assert_eq!(done, converted.get());
                    Ok(())
                },
                first,
            )
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert!((frames[0][0] - 0.25).abs() < 1e-12);
        assert!((frames[0][1] + 0.125).abs() < 1e-12);
        // Full right pan, 0.5 track gain and 0.5 send. The bus fader is
        // applied later by the delivery mixer.
        assert!(frames[1][0].abs() < 1e-12);
        assert!((frames[1][1] + 0.125 * 0.25 * std::f64::consts::SQRT_2).abs() < 1e-12);
        converted.set(0);
        let result = song.render_mixdown_stems(
            vec![],
            &[true, true],
            |done, _| {
                if done == 1 {
                    Err("cancelled".into())
                } else {
                    Ok(())
                }
            },
            first,
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(converted.get(), 1);
    }
}
