//! A level asset stores the authored spawn, not an in-flight solver checkpoint.
//! The referenced document supplies authoritative CAD and FEM assets on open.
use crate::capability_pipeline::default_rigid_settings;
use asset_db::sha256_hex;
use game_runtime::{
    RuntimeEntity,
    play::{FIXED_DT, PlayableGame, SolvedBox},
    win32_game::InputState,
};
use live_link::{BoundGameBody, LiveDocument, level::PlayableLevel};
use rigid_body::{
    Vec3,
    body::{Body, BodyDesc, BodyId},
    step::World,
};

pub struct StudyLevel {
    game: PlayableGame,
    entity: u64,
    source: BoundGameBody,
    physics: World,
    rigid: BodyId,
    asset_hash: u64,
    placement: [f64; 3],
    impulse_y_ns: f64,
}

fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn binding(doc: &LiveDocument, body: &BoundGameBody) -> Result<String, String> {
    if doc.in_transaction() {
        return Err("commit the document before playing the level".into());
    }
    doc.validate_game_body(body).map_err(message)?;
    let p = &body.part;
    let result = p.fem_asset.as_ref().ok_or("analyzed part required")?;
    // A derived FEM asset cannot use the standalone source manifest.
    // validate_game_body checked its single dependency and exact record.
    let mut digest_input = Vec::new();
    let mut field = |bytes: &[u8]| {
        digest_input.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        digest_input.extend_from_slice(bytes);
    };
    field(result.uri.as_bytes());
    field(result.kind.as_str().as_bytes());
    field(&result.payload);
    for (key, value) in &result.metadata {
        field(key.as_bytes());
        field(value.as_bytes());
    }
    Ok(format!(
        "{} {} {} {} {}",
        p.asset_id.0,
        p.source.manifest_sha256,
        result.id.0,
        result.version,
        sha256_hex(&digest_input)
    ))
}

impl StudyLevel {
    /// One solver-driven rectangular solid on an authored flat Habit field.
    /// The spawn is the center of mass in metres, with a vertical impulse in N s.
    pub fn spawn(
        doc: &LiveDocument,
        level: &PlayableLevel,
        source: &BoundGameBody,
        placement: [f64; 3],
        impulse_y_ns: f64,
    ) -> Result<Self, String> {
        binding(doc, source)?;
        if !level.sculpt_stamps.is_empty() || level.heightfield.is_some() {
            return Err("the study level needs a flat field".into());
        }
        if source.part.part_id.contains(['\n', '\r']) || source.part.part_id.len() > 512 {
            return Err("invalid study part name".into());
        }
        PlayableGame::validate_habit(level)?;
        if &PlayableLevel::from_text(&level.to_text().map_err(message)?).map_err(message)? != level
        {
            return Err("level coordinates must round trip through the level format".into());
        }
        let mut game = PlayableGame::from_habit(level)?;
        let (physics, rigid) = Self::make_world(&game, source, placement, impulse_y_ns)?;
        let entity = game.world.spawn_from_live_link(
            doc,
            &source.part.part_id,
            &source.part.part_id,
            placement,
        )?;
        let asset_hash = game.world.entities[&entity].asset_hash;
        let mut this = Self {
            game,
            asset_hash,
            entity,
            source: source.clone(),
            physics,
            rigid,
            placement,
            impulse_y_ns,
        };
        this.sync();
        Ok(this)
    }

    fn make_world(
        game: &PlayableGame,
        source: &BoundGameBody,
        [x, y, z]: [f64; 3],
        impulse: f64,
    ) -> Result<(World, BodyId), String> {
        let d = &source.desc;
        let [a, b, c] = d.half_extents_m;
        if ![x, y, z, impulse].into_iter().all(f64::is_finite)
            || x.abs() + a > 48.
            || z.abs() + c > 48.
        {
            return Err("invalid study placement or impulse".into());
        }
        let ground = f64::from(game.terrain_height_at(x as f32, z as f32));
        if y - b < ground {
            return Err("part intersects the ground at spawn".into());
        }
        let mut physics = World::new_determinism_oracle(
            default_rigid_settings()?,
            Vec3::new(0., game.world.gravity_mps2, 0.),
        )
        .map_err(message)?;
        physics
            .add_body(&BodyDesc::static_plane(Vec3::Y, ground))
            .map_err(message)?;
        let mut shape = BodyDesc::dynamic_box(d.mass_kg, Vec3::new(a, b, c), Vec3::new(x, y, z));
        shape.friction = d.friction_coeff;
        shape.restitution = d.restitution_coeff;
        let rigid = physics.add_body(&shape).map_err(message)?;
        physics
            .apply_impulse(rigid, Vec3::new(0., impulse, 0.), Vec3::ZERO)
            .map_err(message)?;
        Ok((physics, rigid))
    }

    /// Respawn only the part. A rejected edit leaves the old entity and solver intact.
    pub fn replace(&mut self, doc: &LiveDocument, next: &BoundGameBody) -> Result<(), String> {
        if next.part.part_id != self.source.part.part_id
            || next.part.asset_id != self.source.part.asset_id
        {
            return Err("different study part".into());
        }
        binding(doc, next)?;
        let (physics, rigid) =
            Self::make_world(&self.game, next, self.placement, self.impulse_y_ns)?;
        self.asset_hash = doc
            .db
            .get(next.part.asset_id)
            .ok_or("missing source asset")?
            .content_hash;
        self.physics = physics;
        self.rigid = rigid;
        self.source = next.clone();
        self.sync();
        Ok(())
    }

    fn sync(&mut self) {
        let body = self
            .physics
            .arena
            .get(self.rigid)
            .expect("private study body");
        let entity = self
            .game
            .world
            .entities
            .get_mut(&self.entity)
            .expect("private study entity");
        entity.mass_kg = body.kind.mass();
        entity.restitution = body.restitution;
        entity.pos = body.position.to_array();
        entity.vel = body.linear_velocity.to_array();
        entity.asset_hash = self.asset_hash;
        entity.asset_version = self.source.part.source.version;
        let [x, y, z] = self.source.desc.half_extents_m;
        self.game.solved_box = Some(SolvedBox {
            entity_id: self.entity,
            half_axes: [Vec3::X * x, Vec3::Y * y, Vec3::Z * z]
                .map(|v| body.orientation.rotate_vec3(v).to_array().map(|q| q as f32)),
        });
    }

    pub fn step(&mut self, doc: &LiveDocument, input: &InputState) -> Result<(), String> {
        if input.next_level_pressed || input.reset_pressed {
            return Err("use a fresh study level for restart or level changes".into());
        }
        if ![input.mouse_dx, input.mouse_dy]
            .into_iter()
            .all(|v| v.abs() <= std::f32::consts::TAU)
        {
            return Err("expected at most one turn of camera motion per tick".into());
        }
        if doc.in_transaction() {
            return Err("finish the live transaction before playing".into());
        }
        doc.validate_game_body(&self.source).map_err(message)?;
        self.advance_box(f64::from(FIXED_DT))?;
        self.sync();
        self.game.step(input, FIXED_DT);
        Ok(())
    }

    /// Contact detection runs before integration. Split a crossing tick where
    /// the free lower face reaches the flat field, so no rendered tick shows a
    /// buried box. This is the vertical, gravity-only case for this level.
    fn advance_box(&mut self, dt: f64) -> Result<(), String> {
        let limits = &self.physics.settings;
        let ground = f64::from(self.game.terrain_height_at(0., 0.));
        let gap = self.body().world_aabb(limits.rigid31_coord_abs_max).min.y - ground;
        let v = self.body().linear_velocity.y;
        let g = -self.physics.gravity.y;
        if gap <= 0. && v == 0. {
            // Static balance. There are no other forces or moving supports.
            return Ok(());
        }
        if gap + dt * (v - g * dt) > 0. {
            return self.physics.step(dt).map_err(message);
        }

        // Solve gap + t*(v - g*t) = 0 for the solver's velocity-first step.
        let gap = gap.max(0.);
        let speed = (v * v + 4. * g * gap).sqrt();
        let hit = if v < 0. {
            2. * gap / (speed - v)
        } else {
            (speed + v) / (2. * g)
        };
        let mut remaining = (dt - hit).max(limits.rigid31_dt_min);
        let mut next = self.physics.clone();
        if dt - remaining >= limits.rigid31_dt_min {
            next.step(dt - remaining).map_err(message)?;
        } else {
            remaining = dt;
        }
        // Resolve endpoint rounding and sub-minimum intervals at the plane.
        // The actual solver applies gravity, restitution and friction. Publish
        // neither step if the second one reaches a solver limit.
        let body = next.arena.get_mut(self.rigid).map_err(message)?;
        body.position.y += ground - body.world_aabb(limits.rigid31_coord_abs_max).min.y;
        next.step(remaining).map_err(message)?;
        // This level has one degree of freedom. The load and contact resultant
        // pass through the centre. Project out the tiny asymmetric impulses
        // from sequential corner solves before they grow on later rebounds.
        let body = next.arena.get_mut(self.rigid).map_err(message)?;
        body.orientation = rigid_body::Quat::IDENTITY;
        body.angular_velocity = Vec3::ZERO;
        body.position.x = self.placement[0];
        body.position.z = self.placement[2];
        body.linear_velocity.x = 0.;
        body.linear_velocity.z = 0.;
        let support = ground + self.source.desc.half_extents_m[1];
        // Below one tick of gravity a rebound cannot lift off in the
        // velocity-first integrator. Keep contact instead of feeding the
        // next gravity increment back into restitution indefinitely.
        if body.linear_velocity.y <= g * dt && body.restitution < 1. {
            body.position.y = support;
            body.linear_velocity.y = 0.;
        }
        self.physics = next;
        Ok(())
    }

    pub fn game(&self) -> &PlayableGame {
        &self.game
    }
    pub fn entity(&self) -> &RuntimeEntity {
        &self.game.world.entities[&self.entity]
    }
    pub fn body(&self) -> &Body {
        self.physics
            .arena
            .get(self.rigid)
            .expect("private study body")
    }
    pub fn source(&self) -> &BoundGameBody {
        &self.source
    }
    pub fn render(
        &mut self,
        doc: &LiveDocument,
        buf: &mut [u8],
        width: usize,
        height: usize,
    ) -> Result<(), String> {
        if !(1..=4096).contains(&width)
            || !(1..=4096).contains(&height)
            || buf.len() != width * height * 4
        {
            return Err("expected a bounded BGRA8 frame".into());
        }
        binding(doc, &self.source)?;
        self.game.render_frame(buf, width, height);
        Ok(())
    }

    pub fn save(&self, doc: &LiveDocument) -> Result<Vec<u8>, String> {
        let pin = binding(doc, &self.source)?;
        let level = self
            .game
            .authored_level
            .as_ref()
            .ok_or("missing authored level")?
            .to_text()
            .map_err(message)?;
        let [x, y, z] = self.placement;
        let body = format!(
            "{}\n{pin}\n{x} {y} {z} {}\n{level}",
            self.source.part.part_id, self.impulse_y_ns
        );
        Ok(format!("BSTUDY1 {}\n{body}", sha256_hex(body.as_bytes())).into_bytes())
    }

    pub fn open(doc: &LiveDocument, bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > 128 * 1024 {
            return Err("study level too large".into());
        }
        let mut lines = std::str::from_utf8(bytes).map_err(message)?.splitn(2, '\n');
        let header = lines.next().ok_or("missing header")?;
        let data = lines.next().ok_or("missing level")?;
        if header != format!("BSTUDY1 {}", sha256_hex(data.as_bytes())) {
            return Err("bad study level checksum".into());
        }
        let mut fields = data.splitn(4, '\n');
        let part = fields.next().ok_or("missing part")?;
        let source = doc.spawn_bound_game_body(part).map_err(message)?;
        if fields.next().ok_or("missing pin")? != binding(doc, &source)? {
            return Err("stale CAD or FEM revision".into());
        }
        let mut nums = fields.next().ok_or("missing placement")?.split(' ');
        let mut next = || {
            nums.next()
                .ok_or("missing coordinate".to_owned())?
                .parse::<f64>()
                .map_err(message)
        };
        let placement = [next()?, next()?, next()?];
        let impulse = next()?;
        if nums.next().is_some() {
            return Err("extra placement fields".into());
        }
        let level =
            PlayableLevel::from_text(fields.next().ok_or("missing scene")?).map_err(message)?;
        let loaded = Self::spawn(doc, &level, &source, placement, impulse)?;
        if loaded.save(doc)? != bytes {
            return Err("noncanonical study level".into());
        }
        Ok(loaded)
    }
}
