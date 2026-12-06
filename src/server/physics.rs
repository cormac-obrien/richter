//! Entity physics and movement, ported from `sv_phys.c`.
//!
//! Monster movement (`sv_move.c`) lives in [`super::ai`].

use std::{
    cell::RefCell,
    ops::{Bound, RangeBounds as _},
    time::Duration,
};

use bevy::prelude::*;
use bevy_mod_scripting_qcvm::QcString;
use hashbrown::HashMap;
use seismon_utils::{duration_from_f32, duration_to_f32};

use crate::{
    common::{math::CollisionResult, net::ServerCmd},
    server::{
        EntCallbacks, EntPhysics, PlayerVars, ServerCtx, ServerVars, accelerate, calc_roll,
        clip_velocity,
        error::ServerError,
        is_liquid,
        math::{AngleVectors, angle_vectors},
        no_such_entity,
        qc::{
            self,
            fields::{QcTables, QcValue},
        },
        quake_contents,
        world::{self, EntityFlags, EntitySolid, MoveKind, hull::BspLeafContents, phys::Trace},
    },
};

use super::MoveCmd;
use crate::common::world::player::{self, PlayerCtx};

impl ServerCtx<'_> {
    /// Link an entity into the area tree.
    ///
    /// If `touch_triggers` is `true`, this will invoke the touch function of
    /// any trigger the entity is touching.
    pub fn link_entity(&mut self, ent_id: Entity, touch_triggers: bool) -> Result<(), ServerError> {
        self.link_raw(ent_id)?;

        if touch_triggers {
            self.touch_triggers(ent_id)?;
        }

        Ok(())
    }

    pub fn spawn_entity(&mut self) -> Result<Entity, ServerError> {
        let ent_id = self.alloc_uninitialized()?;

        self.link_entity(ent_id, false)?;

        Ok(ent_id)
    }

    pub fn set_entity_origin(&mut self, ent_id: Entity, origin: Vec3) -> Result<(), ServerError> {
        self.phys_mut(ent_id)?.set_origin(origin);
        self.link_entity(ent_id, false)?;

        Ok(())
    }

    /// Sets an entity's size, relinking it so that collisions use the new size.
    ///
    /// Equivalent to `PF_setsize`.
    pub fn set_entity_size(
        &mut self,
        ent_id: Entity,
        mins: Vec3,
        maxs: Vec3,
    ) -> Result<(), ServerError> {
        self.world.entity_mut(ent_id).remove::<super::PendingModelBounds>();
        self.phys_mut(ent_id)?.set_min_max_size(mins, maxs);
        self.link_entity(ent_id, false)
    }

    /// Sets an entity's model/size.
    ///
    /// Equivalent to `PF_setmodel`.
    pub fn set_entity_model(
        &mut self,
        ent_id: Entity,
        model_name: QcString,
    ) -> Result<(), ServerError> {
        /// The server ignores the actual model data and assigns this size
        /// to all alias models (i.e. models loaded from `.mdl` files).
        const ALIAS_MODEL_HALF_SIZE: f32 = 16.;

        let model_id = self.level().model_index(model_name.clone()).unwrap_or_else(|e| {
            error!("{e}");
            0
        });

        let mut render = self.render_mut(ent_id)?;
        render.model = model_name;
        render.modelindex = model_id as _;

        // Brush models (which the server has loaded) use their actual size, and the null model has
        // no size. Likewise for non-precached models.
        // TODO: Quake uses the frame size for sprites, we should actually load those.
        // TODO: Feels brittle, maybe we can clean this up.
        let bounds = self.world.resource::<world::LevelCollision>().model_bounds(model_id);
        // A brush model that's still loading gets its size once it has loaded.
        if self.level().brush_model_pending(model_id) {
            self.world.entity_mut(ent_id).insert(super::PendingModelBounds(model_id));
        } else {
            self.world.entity_mut(ent_id).remove::<super::PendingModelBounds>();
        }
        let (mins, maxs) = bounds
            .unwrap_or((Vec3::splat(-ALIAS_MODEL_HALF_SIZE), Vec3::splat(ALIAS_MODEL_HALF_SIZE)));
        self.phys_mut(ent_id)?.set_min_max_size(mins, maxs);

        self.link_entity(ent_id, false)
    }

    /// Runs an entity's think function if it is due this frame.
    ///
    /// Like Quake (but unlike QuakeWorld), this thinks at most once per frame. Returns `false` if
    /// the entity was removed by its think function.
    ///
    /// Equivalent to `SV_RunThink`.
    // TODO: Should we implement QW's think mechanism as an option?
    pub fn think(&mut self, ent_id: Entity, frame_time: Duration) -> Result<bool, ServerError> {
        let time = self.time();
        let think_time = self.callbacks(ent_id)?.nextthink;

        if think_time <= 0. || think_time > duration_to_f32(time + frame_time) {
            // Think either already happened or isn't due yet.
            return Ok(true);
        }

        // TODO: Is this actually correct? Check quake.
        let think_time = think_time.max(duration_to_f32(time));

        // Deschedule next think.
        let mut callbacks = self.callbacks_mut(ent_id)?;
        callbacks.nextthink = 0.0;

        // Call entity's think function.
        let think = callbacks.think.clone();
        let worldspawn = self.worldspawn();
        let mut globals = self.globals_mut();
        globals.time = think_time;
        globals.self_ = ent_id;
        globals.other = worldspawn;
        self.call(think)?;

        Ok(self.exists(ent_id))
    }

    pub fn start_frame(&mut self) -> Result<(), ServerError> {
        let worldspawn = self.worldspawn();
        let time = duration_to_f32(self.time());
        let mut globals = self.globals_mut();
        globals.self_ = worldspawn;
        globals.other = worldspawn;
        globals.world = worldspawn;
        globals.time = time;

        let start_frame = globals.start_frame.clone();
        self.call(start_frame)?;

        Ok(())
    }

    /// Moves an entity along its velocity for `frame_time`, sliding along anything it hits.
    ///
    /// If the entity lands on a brush entity, it is marked as on the ground. The returned
    /// metadata is the last trace which hit a wall or step, if any.
    ///
    /// Equivalent to `SV_FlyMove`.
    fn physics_player_fly(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
    ) -> Result<CollisionResult<Option<Trace>>, ServerError> {
        player::fly_move(self, ent_id, frame_time)
    }

    fn physics_walk(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
        server_vars: &ServerVars,
    ) -> Result<(), ServerError> {
        player::walk(self, ent_id, frame_time, server_vars.max_step)
    }

    /// If the entity starts the frame inside a solid, moves it back to its last good position
    /// (`oldorigin`) or to a nearby free spot.
    ///
    /// Equivalent to `SV_CheckStuck`.
    fn check_stuck(&mut self, ent_id: Entity) -> Result<(), ServerError> {
        player::check_stuck(self, ent_id)
    }

    fn ent_physics(&mut self, ent_id: Entity, frame_time: Duration) -> Result<(), ServerError> {
        let server_vars = self.server_vars()?;

        match self.phys(ent_id)?.move_kind()? {
            MoveKind::Walk => self.physics_walk(ent_id, frame_time, &server_vars)?,

            MoveKind::Push => self.physics_push(ent_id, frame_time)?,
            MoveKind::NoClip => self.physics_noclip(ent_id, frame_time)?,
            MoveKind::Step => self.physics_step(ent_id, frame_time)?,
            MoveKind::Fly | MoveKind::FlyMissile | MoveKind::Bounce | MoveKind::Toss => {
                self.physics_toss(ent_id, frame_time)?
            }
            // No actual physics for this entity, but still let it think.
            MoveKind::None => {
                self.think(ent_id, frame_time)?;
            }

            MoveKind::AngleNoClip | MoveKind::AngleClip => {
                warn!("TODO: Fly physics");
                self.think(ent_id, frame_time)?;
            }
        }

        Ok(())
    }

    /// Applies gravity to the entity.
    ///
    /// The effect depends on the provided value of the `sv_gravity` cvar, the
    /// amount of time being simulated, and the entity's own `gravity` field
    /// value.
    fn apply_gravity(
        &mut self,
        ent_id: Entity,
        sv_gravity: f32,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        // Gravity set to 0 means normal gravity rather than no gravity.
        let tables = self.world.resource::<QcTables>();
        let gravity =
            tables.gravity.and_then(|field| tables.fields.get_by(self.world, ent_id, field).ok());
        let ent_gravity = match gravity {
            Some(QcValue::Float(gravity)) if gravity != 0. => gravity,
            _ => 1.0,
        };

        let mut ent = self.phys_mut(ent_id)?;
        let mut vel = ent.velocity;
        vel.z -= ent_gravity * sv_gravity * duration_to_f32(frame_time);
        ent.set_velocity(vel);

        Ok(())
    }

    pub fn physics_client(
        &mut self,
        player_id: Entity,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        let server_vars = self.server_vars()?;

        let time = duration_to_f32(self.time());
        let mut globals = self.globals_mut();
        let pre_think = globals.player_pre_think.clone();
        globals.time = time;
        globals.self_ = player_id;
        self.call(pre_think)?;

        let mut player = self.phys_mut(player_id)?;

        player.limit_velocity(server_vars.max_entity_velocity);

        match player.move_kind()? {
            MoveKind::None => {
                if !self.think(player_id, frame_time)? {
                    return Ok(());
                }
            }
            MoveKind::Walk => {
                if !self.think(player_id, frame_time)? {
                    return Ok(());
                }

                if !self.check_water(player_id)?
                    && !self.phys(player_id)?.has_flag(EntityFlags::WATER_JUMP)
                {
                    self.apply_gravity(player_id, server_vars.gravity, frame_time)?;
                }

                self.check_stuck(player_id)?;
                self.physics_walk(player_id, frame_time, &server_vars)?;
            }
            // e.g. dead players.
            MoveKind::Toss | MoveKind::Bounce => {
                self.physics_toss(player_id, frame_time)?;
            }
            MoveKind::Fly => {
                if !self.think(player_id, frame_time)? {
                    return Ok(());
                }

                self.physics_player_fly(player_id, frame_time)?;
            }
            MoveKind::NoClip => {
                if !self.think(player_id, frame_time)? {
                    return Ok(());
                }

                let mut player = self.phys_mut(player_id)?;
                let origin = player.origin + duration_to_f32(frame_time) * player.velocity;
                player.set_origin(origin);
            }
            other => {
                return Err(ServerError::with_msg(format!(
                    "physics_client: bad movetype {other:?}"
                )));
            }
        }

        if !self.exists(player_id) {
            return Ok(());
        }

        self.link_entity(player_id, true)?;

        let time = duration_to_f32(self.time());
        let mut globals = self.globals_mut();
        let post_think = globals.player_post_think.clone();
        globals.time = time;
        globals.self_ = player_id;
        self.call(post_think)?;

        Ok(())
    }

    pub fn physics(
        &mut self,
        clients: &[Entity],
        frame_time: Duration,
    ) -> Result<HashMap<Entity, ServerError>, ServerError> {
        self.globals_mut().frametime = duration_to_f32(frame_time);

        let mut ent_error_map = HashMap::<Entity, ServerError>::new();

        // Apply movement once per frame, before physics
        for &entity_id in clients {
            let cmd = self.client_cmd(entity_id);
            if let Err(e) = self.client_think(entity_id, &cmd, frame_time) {
                ent_error_map.insert(entity_id, e);
            }
        }

        self.start_frame()?;

        for &entity_id in clients {
            if let Err(e) = self.physics_client(entity_id, frame_time) {
                ent_error_map.insert(entity_id, e);
            }
        }

        let max_clients = self.world.resource::<super::Session>().max_clients();

        for (edict, ent_id) in self.edicts().iter().collect::<Vec<_>>() {
            if self.globals().force_retouch != 0.0 {
                // Force all entities to touch triggers, even if they didn't
                // move. This is required when e.g. creating new triggers, as
                // stationary entities typically do not get relinked, and so
                // will ignore new triggers even when touching them.
                //
                // TODO: this may have a subtle ordering bug. If entity 2 has
                // physics run, sets ForceRetouch and spawns entity 1, then
                // entity 1 will not have a chance to touch triggers this frame.
                // Quake solves this by using a linked list and always spawning
                // at the end so that newly spawned entities always have physics
                // run this frame.
                if let Err(e) = self.link_entity(ent_id, true) {
                    ent_error_map.insert(ent_id, e);
                    continue;
                }
            }

            if !self.exists(ent_id) {
                continue;
            }

            if edict != 0
                && edict as usize > max_clients
                && let Err(e) = self.ent_physics(ent_id, frame_time)
            {
                ent_error_map.insert(ent_id, e);
            }
        }

        // QuakeC sets this to 2 so that entities retouch for two frames.
        let force_retouch = self.globals().force_retouch;
        if force_retouch != 0.0 {
            self.globals_mut().force_retouch = force_retouch - 1.;
        }

        self.level_mut().time += frame_time;

        Ok(ent_error_map)
    }

    /// The latest movement command of the client controlling `entity`.
    fn client_cmd(&self, entity: Entity) -> MoveCmd {
        super::active_clients(self.world)
            .find(|(_, _, client)| client.entity == entity)
            .map(|(_, _, client)| client.cmd)
            .unwrap_or_default()
    }

    /// Applies ground friction to a player.
    ///
    /// This should only be called when the player is on the ground and not swimming.
    ///
    /// Equivalent to `SV_UserFriction`.
    fn player_apply_friction(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
        player_vars: &PlayerVars,
    ) -> Result<(), ServerError> {
        player::apply_friction(self, ent_id, frame_time, player_vars)
    }

    /// Applies a client's latest movement command to its player entity
    ///
    /// Equivalent to `SV_ClientThink`.
    pub fn client_think(
        &mut self,
        ent_id: Entity,
        cmd: &MoveCmd,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        /// How fast the view kick (`punchangle`) decays, in degrees per second.
        const PUNCH_ANGLE_DECAY: f32 = 10.;

        let player_vars = self.player_vars()?;
        let dt = duration_to_f32(frame_time);
        let time = duration_to_f32(self.time());

        let move_kind = self.phys(ent_id)?.move_kind()?;
        if move_kind == MoveKind::None {
            return Ok(());
        }

        let on_ground = self.phys(ent_id)?.has_flag(EntityFlags::ON_GROUND);

        // `DropPunchAngle`
        let mut player = self.player_mut(ent_id)?;
        let punch_angle = player.punchangle;
        let punch_len = (punch_angle.length() - PUNCH_ANGLE_DECAY * dt).max(0.);
        player.set_punchangle(punch_angle.normalize_or_zero() * punch_len);

        // Dead players can't move.
        if player.health <= 0. {
            return Ok(());
        }

        // Show the player model with 1/3 of the view pitch, and roll it when strafing.
        // Swimming uses the view angle without the view kick.
        let swim_angle = player.v_angle;
        let v_angle = swim_angle + player.punchangle;
        let fix_angle = player.fixangle != 0.;
        let move_dir = self.ai(ent_id)?.movedir;
        let teleport_time = self.player(ent_id)?.teleport_time;
        let mut ent = self.phys_mut(ent_id)?;
        let mut angles = ent.angles;
        angles.z = calc_roll(angles, ent.velocity) * 4.;
        if !fix_angle {
            angles.x = -v_angle.x / 3.;
            angles.y = v_angle.y;
        }
        ent.set_angles(angles);

        if ent.has_flag(EntityFlags::WATER_JUMP) {
            // `SV_WaterJump`
            if time > teleport_time || ent.waterlevel == 0. {
                ent.remove_flags(EntityFlags::WATER_JUMP);
                self.player_mut(ent_id)?.teleport_time = 0.;
            }

            let mut ent = self.phys_mut(ent_id)?;
            let jump_velocity = move_dir;
            let velocity = ent.velocity;
            ent.set_velocity(jump_velocity.xy().extend(velocity.z));

            return Ok(());
        }

        if ent.waterlevel >= 2. && move_kind != MoveKind::NoClip {
            let velocity = super::water_move(
                ent.velocity,
                &angle_vectors(swim_angle),
                cmd,
                player_vars.max_speed,
                player_vars.ground_friction,
                player_vars.accel,
                dt,
            );
            ent.set_velocity(velocity);
            return Ok(());
        }

        // `SV_AirMove`
        let AngleVectors { forward, right, .. } = angle_vectors(angles);

        let mut fwd_move = cmd.forward;
        // If the player is still in a teleporter, wait until they leave it
        // before allowing them to teleport again.
        if time < teleport_time && fwd_move < 0. {
            fwd_move = 0.;
        }

        let mut wish_vel = forward * fwd_move + right * cmd.side;
        wish_vel.z = if move_kind == MoveKind::Walk { 0. } else { cmd.up };

        let mut wish_speed = wish_vel.length();
        if wish_speed > player_vars.max_speed {
            wish_vel *= player_vars.max_speed / wish_speed;
            wish_speed = player_vars.max_speed;
        }
        let wish_dir = wish_vel.normalize_or_zero();

        let accel_speed = player_vars.accel * dt * wish_speed;

        if move_kind == MoveKind::NoClip {
            ent.set_velocity(wish_vel);
        } else if on_ground {
            self.player_apply_friction(ent_id, frame_time, &player_vars)?;

            let mut ent = self.phys_mut(ent_id)?;
            let velocity = accelerate(ent.velocity, wish_dir, wish_speed, accel_speed);
            ent.set_velocity(velocity);
        } else {
            // Not on the ground, so there is little effect on velocity.
            let wish_speed = wish_speed.min(player_vars.max_air_speed);
            let velocity = accelerate(ent.velocity, wish_dir, wish_speed, accel_speed);
            ent.set_velocity(velocity);
        }

        Ok(())
    }

    /// Returns the contents of the world at `point`.
    ///
    /// Currents count as water.
    ///
    /// Equivalent to `SV_PointContents`.
    pub fn point_contents(&self, point: Vec3) -> BspLeafContents {
        match self.point_contents_raw(point) {
            c if c as i32 >= BspLeafContents::Current0 as i32 => BspLeafContents::Water,
            c => c,
        }
    }

    /// Updates an entity's `waterlevel` and `watertype`.
    ///
    /// Returns whether the entity is swimming (`waterlevel > 1`).
    ///
    /// Equivalent to `SV_CheckWater`.
    fn check_water(&mut self, ent_id: Entity) -> Result<bool, ServerError> {
        player::check_water(self, ent_id)
    }

    /// Updates a non-player entity's `watertype` and plays a splash sound if it entered or left
    /// water.
    ///
    /// Equivalent to `SV_CheckWaterTransition`.
    fn check_water_transition(&mut self, ent_id: Entity) -> Result<(), ServerError> {
        const SPLASH_SOUND: &str = "misc/h2ohit1.wav";

        let origin = self.phys(ent_id)?.origin;
        let contents = self.point_contents(origin);

        let mut ent = self.phys_mut(ent_id)?;
        let old_water_type = ent.watertype;

        if old_water_type == 0. {
            // Just spawned here.
            ent.watertype = quake_contents(contents);
            ent.waterlevel = 1.;
            return Ok(());
        }

        let splash = if is_liquid(contents) {
            ent.watertype = quake_contents(contents);
            ent.waterlevel = 1.;
            old_water_type == quake_contents(BspLeafContents::Empty)
        } else {
            ent.watertype = quake_contents(BspLeafContents::Empty);
            // Quake stores the contents here rather than a water level.
            ent.waterlevel = quake_contents(contents);
            old_water_type != quake_contents(BspLeafContents::Empty)
        };

        if splash {
            self.sound(ent_id, 0, SPLASH_SOUND, 1., 1.)?;
        }

        Ok(())
    }

    pub fn physics_push(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        let old_local_time = duration_from_f32(self.phys(ent_id)?.ltime);
        let next_think_secs: f32 = self.callbacks(ent_id)?.nextthink;

        if next_think_secs == 0. {
            return Ok(());
        }

        let next_think = duration_from_f32(next_think_secs);

        let new_local_time = old_local_time + frame_time;

        let move_time = if next_think < new_local_time {
            // If the think is overdue, dt is zero
            next_think.saturating_sub(old_local_time)
        } else {
            frame_time
        };

        if move_time > Duration::ZERO {
            self.move_push(ent_id, move_time)?;
        }

        let new_local_time = duration_from_f32(self.phys(ent_id)?.ltime);

        if (Bound::Excluded(old_local_time), Bound::Included(new_local_time)).contains(&next_think)
        {
            // Deschedule next think
            let mut callbacks = self.callbacks_mut(ent_id)?;
            callbacks.nextthink = 0.;

            // Call entity's think function.
            let think = callbacks.think.clone();
            let time = duration_to_f32(self.time());
            let worldspawn = self.worldspawn();
            let mut globals = self.globals_mut();
            globals.time = time;
            globals.self_ = ent_id;
            globals.other = worldspawn;
            self.call(think)?;
        }

        Ok(())
    }

    /// Moves an entity with `MOVETYPE_NOCLIP`.
    ///
    /// Equivalent to `SV_Physics_Noclip`.
    pub fn physics_noclip(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        if !self.think(ent_id, frame_time)? {
            // Entity was removed by its think function.
            return Ok(());
        }

        let mut ent = self.phys_mut(ent_id)?;

        let frame_time_f = duration_to_f32(frame_time);

        let angles = ent.angles;
        let angle_vel = ent.avelocity;
        ent.set_angles(angles + frame_time_f * angle_vel);

        let orig = ent.origin;
        let vel = ent.velocity;
        ent.set_origin(orig + frame_time_f * vel);

        self.link_entity(ent_id, false)
    }

    /// Runs physics for a monster.
    ///
    /// Monsters only fall when they aren't on the ground (or flying/swimming): otherwise they are
    /// moved by `walkmove`/`movetogoal`.
    ///
    /// Equivalent to `SV_Physics_Step`.
    pub fn physics_step(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        const LAND_SOUND: &str = "demon/dland2.wav";

        let ServerVars { gravity, max_entity_velocity: max_velocity, .. } = self.server_vars()?;

        let in_freefall = !self
            .phys(ent_id)?
            .flags()
            .intersects(EntityFlags::ON_GROUND | EntityFlags::FLY | EntityFlags::SWIM);

        if in_freefall {
            let vel = self.phys(ent_id)?.velocity;

            // If true, play an impact sound when the entity hits the ground.
            let hit_sound = vel.z < -0.1 * gravity;

            self.apply_gravity(ent_id, gravity, frame_time)?;

            self.phys_mut(ent_id)?.limit_velocity(max_velocity);

            // Move the entity and relink it.
            self.physics_player_fly(ent_id, frame_time)?;
            self.link_entity(ent_id, true)?;

            if !self.exists(ent_id) {
                return Ok(());
            }

            if self.phys(ent_id)?.has_flag(EntityFlags::ON_GROUND) && hit_sound {
                // Entity hit the ground this frame.
                self.sound(ent_id, 0, LAND_SOUND, 1., 1.)?;
            }
        }

        if !self.think(ent_id, frame_time)? {
            return Ok(());
        }

        self.check_water_transition(ent_id)
    }

    /// Runs physics for a projectile or other free-moving entity.
    ///
    /// This handles `MOVETYPE_TOSS`, `MOVETYPE_BOUNCE`, `MOVETYPE_FLY` and `MOVETYPE_FLYMISSILE`.
    ///
    /// Equivalent to `SV_Physics_Toss`.
    pub fn physics_toss(
        &mut self,
        ent_id: Entity,
        frame_time: Duration,
    ) -> Result<(), ServerError> {
        /// Bouncing entities with a lower upward speed than this after a bounce come to rest.
        const BOUNCE_STOP_SPEED: f32 = 60.;

        let ServerVars { gravity, max_entity_velocity: max_velocity, .. } = self.server_vars()?;

        if !self.think(ent_id, frame_time)? {
            return Ok(());
        }

        let mut ent = self.phys_mut(ent_id)?;

        // If on the ground, don't move.
        if ent.has_flag(EntityFlags::ON_GROUND) {
            return Ok(());
        }

        ent.limit_velocity(max_velocity);

        if !matches!(ent.move_kind()?, MoveKind::Fly | MoveKind::FlyMissile) {
            self.apply_gravity(ent_id, gravity, frame_time)?;
        }

        let dt = duration_to_f32(frame_time);

        let mut ent = self.phys_mut(ent_id)?;
        let angles = ent.angles;
        let angular_velocity = ent.avelocity;
        ent.set_angles(angles + dt * angular_velocity);

        let frame_velocity = ent.velocity * dt;

        let (trace, hit) = self.push_entity(ent_id, frame_velocity)?;

        let Some(plane) = trace.plane() else {
            // Didn't hit anything.
            return Ok(());
        };

        if !self.exists(ent_id) {
            return Ok(());
        }

        let normal = -plane.normal();

        let worldspawn = self.worldspawn();
        let mut ent = self.phys_mut(ent_id)?;
        let is_bounce = ent.move_kind()? == MoveKind::Bounce;
        let overbounce = if is_bounce { 1.5 } else { 1. };
        let velocity = clip_velocity(ent.velocity, normal, overbounce);
        ent.set_velocity(velocity);

        // Stop if on the ground.
        if normal.z > 0.7 && (velocity.z < BOUNCE_STOP_SPEED || !is_bounce) {
            ent.add_flags(EntityFlags::ON_GROUND);
            ent.groundentity = hit.unwrap_or(worldspawn);
            ent.set_velocity(Vec3::ZERO);
            ent.set_avelocity(Vec3::ZERO);
        }

        self.check_water_transition(ent_id)
    }

    fn push_entity(
        &mut self,
        ent_id: Entity,
        move_dir: Vec3,
    ) -> Result<(Trace, Option<Entity>), ServerError> {
        player::push_entity(self, ent_id, move_dir)
    }

    /// Moves a pusher (e.g. a door or platform) and anything it pushes.
    ///
    /// If the pusher is blocked, everything is moved back and the pusher's `blocked` function is
    /// called.
    ///
    /// Equivalent to `SV_PushMove`.
    fn move_push(&mut self, pusher_id: Entity, move_time: Duration) -> Result<(), ServerError> {
        let mut pusher = self.phys_mut(pusher_id)?;

        let move_time_f32 = duration_to_f32(move_time);
        let velocity = pusher.velocity;

        let new_local_time = pusher.ltime + move_time_f32;
        pusher.ltime = new_local_time;

        if velocity == Vec3::ZERO {
            return Ok(());
        }

        let move_amt = velocity * move_time_f32;

        // The pusher's bounds at its final position.
        let push_min = pusher.absmin + move_amt;
        let push_max = pusher.absmax + move_amt;

        let pusher_origin = pusher.origin;

        // Move the pusher to its final position.
        debug!("Moving pusher by {move_amt}");
        pusher.set_origin(pusher_origin + move_amt);
        self.link_entity(pusher_id, false)?;

        // Entities which have been moved, and where they were moved from.
        let mut moved = Vec::<(Entity, Vec3)>::new();

        // See if any solid entities are inside the final position.
        for other_id in
            self.edicts().range(1..).map(|(_, e)| e).filter(|e| *e != pusher_id).collect::<Vec<_>>()
        {
            if !self.exists(other_id) {
                continue;
            }

            let other = self.phys(other_id)?;

            if matches!(other.move_kind()?, MoveKind::Push | MoveKind::None | MoveKind::NoClip) {
                continue;
            }

            // If the entity is standing on the pusher, it will definitely be moved.
            if !(other.has_flag(EntityFlags::ON_GROUND) && other.groundentity == pusher_id) {
                let other_min = other.absmin;
                let other_max = other.absmax;
                let outside =
                    (0..3).any(|i| other_min[i] >= push_max[i] || other_max[i] <= push_min[i]);

                // Skip the entity unless it's inside the pusher's final position.
                if outside || !self.entity_is_stuck(other_id)? {
                    continue;
                }
            }

            let mut other = self.phys_mut(other_id)?;

            // Remove the ground flag for non-players.
            if other.move_kind()? != MoveKind::Walk {
                other.remove_flags(EntityFlags::ON_GROUND);
            }

            let old_origin = other.origin;
            moved.push((other_id, old_origin));

            // Try moving the other entity, ignoring the pusher.
            self.phys_mut(pusher_id)?.set_solid(EntitySolid::Not);
            let push_result = self.push_entity(other_id, move_amt);
            if self.exists(pusher_id) {
                self.phys_mut(pusher_id)?.set_solid(EntitySolid::Bsp);
            }
            push_result?;

            if !self.exists(pusher_id) {
                // Removed by a touch function.
                return Ok(());
            }

            if !self.exists(other_id) {
                // Removed by a touch function.
                moved.pop();
                continue;
            }

            // If it is still inside the pusher, the pusher is blocked.
            if !self.entity_is_stuck(other_id)? {
                continue;
            }

            let mut other = self.phys_mut(other_id)?;

            if other.mins.x == other.maxs.x {
                continue;
            }

            let solid = other.solid()?;
            if solid == EntitySolid::Not || solid == EntitySolid::Trigger {
                // This is a corpse.
                let mins = Vec3 { x: 0., y: 0., z: other.mins.z };

                other.set_mins(mins);
                other.set_maxs(mins);
                continue;
            }

            other.set_origin(old_origin);
            self.link_entity(other_id, true)?;

            debug!("Resetting pusher origin");
            self.phys_mut(pusher_id)?.set_origin(pusher_origin);
            self.link_entity(pusher_id, false)?;

            let mut pusher = self.phys_mut(pusher_id)?;
            let new_local_time = pusher.ltime - move_time_f32;
            pusher.ltime = new_local_time;

            // If the pusher has a `blocked` function, call it. Otherwise, just stay in place until
            // the obstacle is gone.
            let pusher_blocked_fn = self.callbacks(pusher_id)?.blocked.clone();

            if !pusher_blocked_fn.is_null() {
                let worldspawn = self.worldspawn();
                let mut globals = self.globals_mut();
                globals.self_ = pusher_id;
                globals.other = other_id;
                globals.world = worldspawn;
                self.call(pusher_blocked_fn)?;
            }

            // Move back any entities we already moved.
            debug!("Resetting all positions");
            for (ent, original_position) in moved {
                if !self.exists(ent) {
                    continue;
                }

                self.phys_mut(ent)?.set_origin(original_position);
                self.link_entity(ent, false)?;
            }

            return Ok(());
        }

        Ok(())
    }

    /// Moves an entity straight down until it collides with a solid surface.
    ///
    /// Returns `true` if the entity hit the floor, `false` otherwise.
    ///
    /// ## Notes
    /// - The drop distance is limited to 256, so entities which are more than 256 units above a
    ///   solid surface will not actually hit the ground.
    pub fn drop_entity_to_floor(&mut self, ent_id: Entity) -> Result<bool, ServerError> {
        crate::common::world::movement::drop_to_floor(self, ent_id)
    }

    pub fn touch_triggers(&mut self, ent_id: Entity) -> Result<(), ServerError> {
        thread_local! {
            static TOUCHED_TRIGGERS_BUF: RefCell<Vec<Entity>> = Vec::new().into();
        }

        let Some(area) = self.world.get::<qc::fields::AreaLink>(ent_id).map(|link| link.0) else {
            return Err(no_such_entity(ent_id));
        };
        if area.is_none() {
            // Unlinked entities touch nothing.
            return Ok(());
        }

        // The buffer is taken out so that nested calls (from touch functions) can use it too.
        let mut touched = TOUCHED_TRIGGERS_BUF.with_borrow_mut(std::mem::take);
        touched.clear();

        // Start from area ID 0, like `SV_TouchLinks`
        let result = self
            .collision()
            .list_touched_triggers(&world::ServerEnts, self.world, &mut touched, ent_id, 0)
            .map_err(ServerError::from);

        let result = result.and_then(|()| {
            // Save state.
            let restore_self = self.globals().self_;
            let restore_other = self.globals().other;

            // Activate the touched triggers.
            let result = touched.iter().try_for_each(|&trigger_id| {
                // An earlier touch may have freed or changed this trigger, so check it again.
                let Some(trigger_touch) =
                    self.world.get::<EntCallbacks>(trigger_id).map(|cb| cb.touch.clone())
                else {
                    return Ok(());
                };
                let still_trigger = self
                    .world
                    .get::<EntPhysics>(trigger_id)
                    .is_some_and(|phys| phys.solid().ok() == Some(EntitySolid::Trigger));
                if trigger_touch.is_null() || !still_trigger {
                    return Ok(());
                }

                let mut globals = self.globals_mut();
                globals.self_ = trigger_id;
                globals.other = ent_id;
                self.call(trigger_touch)
            });

            // Restore state, even if a touch function failed.
            let mut globals = self.globals_mut();
            globals.self_ = restore_self;
            globals.other = restore_other;

            result
        });

        TOUCHED_TRIGGERS_BUF.with_borrow_mut(|buf| *buf = touched);

        result
    }

    /// Runs two entities' touch functions.
    pub fn impact_entities(&mut self, ent_a: Entity, ent_b: Entity) -> Result<(), ServerError> {
        let restore_self = self.globals().self_;
        let restore_other = self.globals().other;
        let worldspawn = self.worldspawn();

        let time = duration_to_f32(self.time());
        self.globals_mut().time = time;

        // Set up and run Entity A's touch function.
        let touch_a = self.callbacks(ent_a)?.touch.clone();
        let solid_a = self.phys(ent_a)?.solid()?;
        if !touch_a.is_null() && solid_a != EntitySolid::Not {
            let mut globals = self.globals_mut();
            globals.self_ = ent_a;
            globals.other = ent_b;
            globals.world = worldspawn;
            self.call(touch_a)?;
        }

        // Set up and run Entity B's touch function.
        let touch_b = self.callbacks(ent_b)?.touch.clone();
        let solid_b = self.phys(ent_b)?.solid()?;
        if !touch_b.is_null() && solid_b != EntitySolid::Not {
            let mut globals = self.globals_mut();
            globals.self_ = ent_b;
            globals.other = ent_a;
            globals.world = worldspawn;
            self.call(touch_b)?;
        }

        let mut globals = self.globals_mut();
        globals.self_ = restore_self;
        globals.other = restore_other;
        globals.world = worldspawn;

        Ok(())
    }

    /// Starts a sound on an entity.
    ///
    /// `volume` is in `[0, 1]` and `attenuation` is in `[0, 4)`.
    ///
    /// Equivalent to `sv_startsound`.
    pub fn sound(
        &mut self,
        entity: Entity,
        channel: i8,
        sound_name: &str,
        volume: f32,
        attenuation: f32,
    ) -> Result<(), ServerError> {
        let volume = (volume * 255.) as _;

        let Some(sound_id) = self.level().sound_precache.find(sound_name) else {
            error!("Cannot find sound {sound_name} in precache");
            return Ok(());
        };

        // Use the centre of the entity's bounds, as brush entities (doors, platforms etc.) usually
        // have their origin at the world origin.
        let ent = self.phys(entity)?;
        let position = ent.origin + 0.5 * (ent.mins + ent.maxs);
        // Like FTE, sounds from brush entities aren't culled: doors and platforms start looping
        // sounds that only stop when another sound plays on the same channel, so a client that
        // missed the second sound would hear the loop forever. Sounds without attenuation can be
        // heard everywhere.
        let from_brush = ent.solid().is_ok_and(|solid| solid == EntitySolid::Bsp);
        let entity_id = self.edict(entity)?;

        // Like QuakeWorld's `SV_StartSound`, attenuated sounds are only sent to clients in their
        // potentially hearable set.
        let phs_enabled = super::cached_cvars::<super::VisVars>(self.world, self.server())
            .is_ok_and(|vars| vars.phs != 0 && vars.no_vis == 0);
        let mut audible = default();
        let cull = phs_enabled
            && attenuation != 0.
            && !from_brush
            && self.vis().is_some_and(|vis| {
                vis.leaf_audible(position, &mut audible);
                true
            });

        self.level_mut().sounds.push(super::BufferedSound {
            cmd: ServerCmd::Sound {
                volume: Some(volume),
                attenuation: Some(attenuation),
                entity_id: entity_id as _,
                channel: channel.into(),
                sound_id: sound_id as _,
                position,
            },
            cull,
            audible,
        });

        Ok(())
    }
}

impl PlayerCtx for ServerCtx<'_> {
    fn velocity(&self, entity: Entity) -> Result<Vec3, ServerError> {
        Ok(self.phys(entity)?.velocity)
    }

    fn set_velocity(&mut self, entity: Entity, velocity: Vec3) -> Result<(), ServerError> {
        self.phys_mut(entity)?.set_velocity(velocity);
        Ok(())
    }

    fn water_level(&self, entity: Entity) -> Result<f32, ServerError> {
        Ok(self.phys(entity)?.waterlevel)
    }

    fn set_water(&mut self, entity: Entity, level: f32, kind: f32) -> Result<(), ServerError> {
        let mut phys = self.phys_mut(entity)?;
        phys.waterlevel = level;
        phys.watertype = kind;
        Ok(())
    }

    fn view_ofs(&self, entity: Entity) -> Result<Vec3, ServerError> {
        Ok(self.player(entity)?.view_ofs)
    }

    fn v_angle(&self, entity: Entity) -> Result<Vec3, ServerError> {
        Ok(self.player(entity)?.v_angle)
    }

    fn old_origin(&self, entity: Entity) -> Result<Vec3, ServerError> {
        Ok(self.phys(entity)?.oldorigin)
    }

    fn set_old_origin(&mut self, entity: Entity, origin: Vec3) -> Result<(), ServerError> {
        self.phys_mut(entity)?.oldorigin = origin;
        Ok(())
    }

    fn solid(&self, entity: Entity) -> Result<EntitySolid, ServerError> {
        Ok(self.phys(entity)?.solid()?)
    }

    fn move_kind(&self, entity: Entity) -> Result<MoveKind, ServerError> {
        Ok(self.phys(entity)?.move_kind()?)
    }

    fn exists(&self, entity: Entity) -> bool {
        ServerCtx::exists(self, entity)
    }

    fn is_stuck(&self, entity: Entity) -> Result<bool, ServerError> {
        self.entity_is_stuck(entity)
    }

    fn impact(&mut self, a: Entity, b: Entity) -> Result<(), ServerError> {
        self.impact_entities(a, b)
    }

    fn hit_without_entity(&self, entity: Entity) -> ServerError {
        ServerError::with_msg(format!("fly_move: trace for {entity} hit a surface but no entity"))
    }
}
