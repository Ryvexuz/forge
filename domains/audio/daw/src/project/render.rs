use super::{Bounce, MidiTrack, Project, RATE, Result, Strip, Take, floats, lane, sample};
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

impl Project {
    /// Render a fresh offline pass. A project with a CLAP insert requires a
    /// matching fresh instance supplied by the caller. Failed passes return no audio.
    pub fn bounce(&self, plugin: Option<ClapPluginInstance>) -> Result<Bounce> {
        self.bounce_chain(plugin.into_iter().collect())
    }

    /// Render with one fresh matching instance per insert, in
    /// [`Project::inserts`] order. Each track runs its chain in that order
    /// before its strip. Failed passes return no audio.
    pub fn bounce_chain(&self, plugins: Vec<ClapPluginInstance>) -> Result<Bounce> {
        self.data.validate(self.format)?;
        if self.data.tracks() == 0 {
            return Err("no takes".into());
        }
        if self.data.inserts.len() != plugins.len() {
            return Err("expected one instance per saved insert".into());
        }
        let mut plugins: Vec<Option<ClapPluginInstance>> = plugins.into_iter().map(Some).collect();
        let states = self.state_ranges();
        let n = sample(self.data.duration)?;
        let mut session = DawSession::new(RATE, self.data.tracks(), 1, 0.98);
        let master = session.buses.get_mut(&MASTER_BUS).unwrap();
        master.gain = self.data.master_gain;
        master.mute = self.data.master_mute;
        let mut stems = vec![];
        let mut chain = |name: &str, start: usize, source: &mut [[f64; 2]]| -> Result<()> {
            for (i, fx) in self.data.inserts.iter().enumerate() {
                if fx.track == name {
                    let plugin = plugins[i].take().ok_or("missing CLAP insert")?;
                    fx.process(plugin, &self.state[states[i].clone()], start, source)?;
                }
            }
            Ok(())
        };
        let mut tracks = vec![];
        for (t, audio) in self.data.takes.iter().zip(&self.audio) {
            let offset = sample(t.source_in)?;
            let mut source = floats(&audio[offset..offset + sample(t.length)?]);
            chain(&t.name, sample(t.start)?, &mut source)?;
            tracks.push((t.name.clone(), t.route(n, source)?));
        }
        for m in &self.data.midi {
            let mut source = m.synth(n)?;
            chain(&m.name, 0, &mut source)?;
            tracks.push((m.name.clone(), route(&m.name, &m.strip, 0, n, source)?));
        }
        for (name, samples) in tracks {
            stems.push((name.clone(), wav(&samples)?));
            let id = session.add_track(&name).map_err(|e| e.to_string())?;
            session.tracks.get_mut(&id).unwrap().audio_clip = samples;
        }
        let (mix, _) = session.mixdown_stereo(n, 120.).map_err(|e| e.to_string())?;
        Ok(Bounce {
            master: wav(&mix)?,
            stems,
        })
    }
}
