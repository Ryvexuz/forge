use super::{Bounce, MidiTrack, Project, RATE, Result, Strip, Take, floats, lane, sample};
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
    track.audio_clip.resize(start, [0.; 2]);
    track.audio_clip.extend(source);
    session
        .mixdown_stereo(n, 120.)
        .map(|(out, _)| out)
        .map_err(|e| e.to_string())
}

impl Take {
    fn route(&self, n: usize, source: Vec<[f64; 2]>) -> Result<Vec<[f64; 2]>> {
        route(&self.name, &self.strip, sample(self.start)?, n, source)
    }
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

/// A track's signal on the full timeline as an aux send sees it.
struct Tap<'a> {
    name: &'a str,
    strip: &'a Strip,
    start: usize,
    source: Vec<[f64; 2]>,
}

impl Project {
    /// Feeds each track's sends into the aux buses and renders the returns.
    fn aux_returns(&self, taps: &[Tap<'_>], n: usize) -> Result<Vec<(String, Vec<[f64; 2]>)>> {
        let mut inputs = vec![vec![[0.0_f64; 2]; n]; self.routing.buses.len()];
        for tap in taps {
            if tap.strip.mute {
                continue;
            }
            let gain = lane(&tap.strip.gain, n, 1.)?;
            // The same constant-power pan law as `DawSession::mixdown_stereo`.
            let angle = (tap.strip.pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
            let (pan_l, pan_r) = (angle.cos(), angle.sin());
            for send in self.routing.sends.iter().filter(|s| s.track == tap.name) {
                let bus = self
                    .routing
                    .bus(&send.bus)
                    .ok_or("send to an unknown aux bus")?;
                let level: AutomationLane = lane(&send.automation, n, send.level)?;
                for (i, frame) in tap.source.iter().enumerate() {
                    let at = tap.start + i;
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
        }
        let mut out = vec![];
        for (bus, input) in self.routing.buses.iter().zip(inputs) {
            let delay = bus.delay_samples as usize;
            let mut wet = if delay == 0 {
                input
            } else {
                let mut wet = vec![[0.0_f64; 2]; n];
                for i in delay..n {
                    for ch in 0..2 {
                        wet[i][ch] = input[i - delay][ch] + bus.feedback * wet[i - delay][ch];
                    }
                }
                wet
            };
            let gain = if bus.mute { 0. } else { bus.gain };
            for frame in &mut wet {
                *frame = frame.map(|v| v * gain);
            }
            out.push((bus.name.clone(), wet));
        }
        Ok(out)
    }

    /// Renders every track stem, every aux bus return and the master of one
    /// fresh offline pass in floating point, with one fresh matching CLAP
    /// instance per insert in [`Project::inserts`] order. Without aux buses
    /// the tracks and master are exactly what [`Project::bounce_chain`]
    /// encodes.
    pub fn render_bus_stems(&self, plugins: Vec<ClapPluginInstance>) -> Result<StemRender> {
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
        let mut chain = |name: &str, start: usize, source: &mut [[f64; 2]]| -> Result<()> {
            for (i, fx) in self.data.inserts.iter().enumerate() {
                if fx.track == name {
                    let plugin = plugins[i].take().ok_or("missing CLAP insert")?;
                    fx.process(plugin, &self.state[states[i].clone()], start, source)?;
                }
            }
            Ok(())
        };
        let sends = |name: &str| self.routing.sends.iter().any(|s| s.track == name);
        let mut tracks = vec![];
        let mut taps = vec![];
        for (t, audio) in self.data.takes.iter().zip(&self.audio) {
            let offset = sample(t.source_in)?;
            let mut source = floats(&audio[offset..offset + sample(t.length)?]);
            let start = sample(t.start)?;
            chain(&t.name, start, &mut source)?;
            if sends(&t.name) {
                taps.push(Tap {
                    name: &t.name,
                    strip: &t.strip,
                    start,
                    source: source.clone(),
                });
            }
            tracks.push((t.name.clone(), t.route(n, source)?));
        }
        for m in &self.data.midi {
            let mut source = m.synth(n)?;
            chain(&m.name, 0, &mut source)?;
            if sends(&m.name) {
                taps.push(Tap {
                    name: &m.name,
                    strip: &m.strip,
                    start: 0,
                    source: source.clone(),
                });
            }
            tracks.push((m.name.clone(), route(&m.name, &m.strip, 0, n, source)?));
        }
        let buses = self.aux_returns(&taps, n)?;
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
