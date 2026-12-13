use super::{Event, Insert, MAX_EVENTS, Project, RATE, Result, Take, sample};
use audio_dsp::{
    block::Block,
    plugin::{CLAP_PARAM_IS_AUTOMATABLE, ClapEvent, ClapPluginInstance},
};

const BLOCK: usize = 256;
impl Insert {
    pub(super) fn validate(&self, t: &Take) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 256
            || self.version.len() > 128
            || !(1..=65536).contains(&self.state_bytes)
            || self.events.len() > MAX_EVENTS
        {
            return Err("invalid CLAP insert".into());
        }
        let mut prev = None;
        for e in &self.events {
            let loc = (sample(e.tick)?, e.param);
            if e.tick < t.start
                || e.tick >= t.start + t.length
                || e.param >= u64::from(u32::MAX)
                || !e.value.is_finite()
                || prev.is_some_and(|p| p >= loc)
            {
                return Err("invalid CLAP event placement or order".into());
            }
            prev = Some(loc);
        }
        Ok(())
    }
    fn check(&self, p: &ClapPluginInstance) -> Result<()> {
        if p.identity().id != self.id
            || p.identity().version != self.version
            || !p.supports_state()
            || [p.input_ports(), p.output_ports()]
                .iter()
                .any(|ports| ports.len() != 1 || !ports[0].is_main || ports[0].channel_count != 2)
        {
            return Err("missing or incompatible stereo CLAP insert".into());
        }
        for ev in &self.events {
            let param = p
                .params()
                .iter()
                .find(|q| u64::from(q.id) == ev.param)
                .ok_or("unknown CLAP parameter")?;
            if param.flags & CLAP_PARAM_IS_AUTOMATABLE == 0
                || !(param.min_value..=param.max_value).contains(&ev.value)
            {
                return Err("invalid CLAP automation".into());
            }
        }
        Ok(())
    }
    pub(super) fn process(
        &self,
        mut p: ClapPluginInstance,
        state: &[u8],
        start: usize,
        src: &mut [[f64; 2]],
    ) -> Result<()> {
        self.check(&p)?;
        p.flush_params().map_err(|e| e.to_string())?;
        p.load_state(state).map_err(|e| e.to_string())?;
        self.check(&p)?;
        p.activate(f64::from(RATE), 1, BLOCK as u32)
            .map_err(|e| e.to_string())?;
        let mut events = self.events.iter().peekable();
        for (index, frames) in src.chunks_mut(BLOCK).enumerate() {
            let first = start + index * BLOCK;
            let mut changes = vec![];
            while let Some(ev) = events.peek() {
                let at = sample(ev.tick)?;
                if at >= first + frames.len() {
                    break;
                }
                changes.push(ClapEvent::ParamValue {
                    time: (at - first) as u32,
                    param_id: ev.param as u32,
                    value: ev.value,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                    flags: 0,
                });
                events.next();
            }
            let mut block = Block::from_interleaved(
                frames.len(),
                2,
                RATE,
                frames.iter().flatten().map(|&x| x as f32).collect(),
            )
            .map_err(|e| e.to_string())?;
            p.process_block_with_events(&mut block, &changes)
                .map_err(|e| e.to_string())?;
            for (out, &s) in frames.iter_mut().zip(block.samples().as_chunks::<2>().0) {
                *out = s.map(f64::from);
            }
        }
        p.stop_processing();
        p.deactivate();
        Ok(())
    }
}

impl Project {
    /// Snapshot an explicitly supplied, trusted plugin. No binary path is saved.
    /// There is one insert slot. Events are global ticks ordered by tick then ID.
    pub fn attach(
        &mut self,
        name: &str,
        mut plugin: ClapPluginInstance,
        events: Vec<Event>,
    ) -> Result<()> {
        if self.data.insert.is_some() {
            return Err("insert occupied".into());
        }
        let (mut data, _) = self.edited(name)?;
        plugin.flush_params().map_err(|e| e.to_string())?;
        let state = plugin.save_state().map_err(|e| e.to_string())?;
        let fx = Insert {
            track: name.into(),
            id: plugin.identity().id.clone(),
            version: plugin.identity().version.clone(),
            events,
            state_bytes: state.len() as u64,
        };
        fx.check(&plugin)?;
        data.insert = Some(fx);
        self.update(data)?;
        self.state = state;
        Ok(())
    }
    pub fn detach(&mut self) {
        self.data.insert = None;
        self.state.clear();
    }
}
