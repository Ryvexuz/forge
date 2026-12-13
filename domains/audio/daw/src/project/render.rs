use super::{Bounce, Project, RATE, Result, Take, floats, lane, sample};
use crate::{DawSession, MASTER_BUS};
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

impl Take {
    fn route(&self, n: usize, source: Vec<[f64; 2]>) -> Result<Vec<[f64; 2]>> {
        let strip = &self.strip;
        let start = sample(self.start)?;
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
        let id = session.add_track(&self.name).map_err(|e| e.to_string())?;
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
}

impl Project {
    /// Render a fresh offline pass. A project with a CLAP insert requires a
    /// matching fresh instance supplied by the caller. Failed passes return no audio.
    pub fn bounce(&self, mut plugin: Option<ClapPluginInstance>) -> Result<Bounce> {
        self.data.validate()?;
        if self.audio.is_empty() {
            return Err("no takes".into());
        }
        if self.data.insert.is_some() != plugin.is_some() {
            return Err("expected one instance per saved insert".into());
        }
        let n = sample(self.data.duration)?;
        let mut session = DawSession::new(RATE, self.audio.len(), 1, 0.98);
        let master = session.buses.get_mut(&MASTER_BUS).unwrap();
        master.gain = self.data.master_gain;
        master.mute = self.data.master_mute;
        let mut stems = vec![];
        for (t, audio) in self.data.takes.iter().zip(&self.audio) {
            let offset = sample(t.source_in)?;
            let mut source = floats(&audio[offset..offset + sample(t.length)?]);
            if let Some(fx) = &self.data.insert
                && fx.track == t.name
            {
                fx.process(
                    plugin.take().ok_or("missing CLAP insert")?,
                    &self.state,
                    sample(t.start)?,
                    &mut source,
                )?;
            }
            let samples = t.route(n, source)?;
            stems.push((t.name.clone(), wav(&samples)?));
            let id = session.add_track(&t.name).map_err(|e| e.to_string())?;
            session.tracks.get_mut(&id).unwrap().audio_clip = samples;
        }
        let (mix, _) = session.mixdown_stereo(n, 120.).map_err(|e| e.to_string())?;
        Ok(Bounce {
            master: wav(&mix)?,
            stems,
        })
    }
}
