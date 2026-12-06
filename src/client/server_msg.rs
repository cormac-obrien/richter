//! Handlers for individual [`ServerCmd`]s, dispatched from
//! [`execute_server_msg`](super::systems::frame::execute_server_msg).

use bevy::ecs::{entity_disabling::Disabled, system::SystemParam};
use bevy_mod_mdl::MdlSettings;
use seismon_utils::QString;

use crate::client::{
    ClientRoot,
    hud::MakeHud,
    particles::ParticleEvent,
    systems::frame::{ViewEntities, ViewFor},
};

use super::*;
use crate::client::temp_entity::{BeamKey, TempEntityAssets, temp_entity_effects};
use crate::common::net::EntityState;

/// Everything the server message handlers need access to.
#[derive(SystemParam)]
pub struct ServerMsgCtx<'w, 's> {
    pub commands: Commands<'w, 's>,
    pub conn: ResMut<'w, Connection>,
    pub console_output: ResMut<'w, ConsoleOutput>,
    pub settings: Res<'w, SeismonGameSettings>,
    pub wall_time: Res<'w, Time<Real>>,
    pub asset_server: Res<'w, AssetServer>,
    pub transforms: Query<'w, 's, &'static Transform>,
    pub level_stats: ResMut<'w, LevelStats>,
    pub intermission: ResMut<'w, HudIntermission>,
    /// The loaded CSQC, which may handle some messages instead of the engine.
    pub csqc: Option<Res<'w, crate::client::csqc::Csqc>>,
    pub temp_entity_assets: Option<Res<'w, TempEntityAssets>>,
    /// The client that this connection belongs to.
    // TODO: Get this from the connection once `Connection` is on the client entity.
    pub client: Single<'w, 's, Entity, With<ClientRoot>>,
    /// The entity updates waiting to be applied by [`ServerMsgCtx::flush_entity_updates`].
    pub entity_updates: Local<'s, Vec<EntityUpdate>>,
}

impl ServerMsgCtx<'_, '_> {
    /// Starts a new level. The caller must stop processing messages for this frame afterwards,
    /// so that the level can load.
    pub fn server_info(
        &mut self,
        max_clients: u32,
        game_type: net::GameType,
        message: QString,
        model_precache: Vec<String>,
        sound_precache: Vec<String>,
    ) -> Result<(), ClientError> {
        // New level: reset the level stats (`cl.levelname` is the server's message) and leave
        // any intermission.
        *self.level_stats = LevelStats { level_name: message.clone(), ..default() };
        self.intermission.0 = None;

        if !message.raw.is_empty() {
            self.console_output.println_alert(message.raw, &self.wall_time);
        }

        if let Some(state) = self.conn.client_state.as_ref() {
            self.commands.entity(state.worldspawn).despawn();
        }

        let mut new_worldspawn = self.commands.spawn(Visibility::Hidden);

        let mut state = ClientState::from_server_info(
            &mut new_worldspawn,
            &self.asset_server,
            model_precache,
            sound_precache,
        )?;
        state.max_clients = max_clients;
        state.deathmatch = game_type == net::GameType::Deathmatch;
        state.players = vec![default(); max_clients as usize];
        self.conn.client_state = Some(state);

        self.commands.set_state_if_different(ClientGameState::Loading);
        // CSQC is loaded with each level.
        self.commands.queue(crate::client::csqc::BeginLoad);

        Ok(())
    }

    /// Starts a cutscene, finale or intermission.
    pub fn start_intermission(&mut self, kind: IntermissionKind) {
        // TODO: Typewriter reveal of the text (`SCR_DrawCenterString` in finale mode)
        if let IntermissionKind::Cutscene { text } | IntermissionKind::Finale { text } = &kind {
            self.console_output.set_center_print(text.clone(), &self.wall_time);
        }

        self.intermission.0 =
            Some(IntermissionState { kind, completed_secs: self.conn.last_msg_time.as_secs_f32() });
    }

    pub fn fast_update(&mut self, ent_update: EntityUpdate) {
        self.entity_updates.push(ent_update);
    }

    /// Queues the updates from [`ServerMsgCtx::fast_update`], all of which must be from the same
    /// server message time.
    pub fn flush_entity_updates(&mut self) {
        if self.entity_updates.is_empty() {
            return;
        }

        // first update signals the last sign-on stage
        self.commands.set_state_if_different(SignOn(SignOnStage::Done));

        // The next batch is likely to be the same size.
        let capacity = self.entity_updates.len();
        let updates = std::mem::replace(&mut *self.entity_updates, Vec::with_capacity(capacity));
        self.commands.run_system_cached_with(
            ClientState::apply_entity_updates,
            (updates, self.conn.last_msg_time.as_secs_f64()),
        );
    }

    pub fn set_angle(&mut self, angles: QAngles) {
        let is_demo = matches!(self.conn.target, ConnectionTarget::Demo { .. });
        let msg_time = self.conn.last_msg_time.as_secs_f64();

        // Applied to the view entity's `Transform` by `apply_local_view_angles`.
        if let Some(state) = self.conn.client_state.as_mut() {
            // TODO: This feels a bit hacky, but ensures that view angles are interpolated in demos
            if is_demo && state.view.is_some() {
                self.commands
                    .run_system_cached_with(ClientState::set_view_angles, (angles, msg_time));
            } else {
                state.look_angles = angles;
            }
        }
    }

    pub fn set_view(&mut self, ent_id: u32) {
        let Some(state) = self.conn.client_state.as_mut() else {
            return;
        };

        if let Some(prev_view) = state.view.take()
            && let Some(prev_view) = state.server_entity_to_client_entity.get(&prev_view)
        {
            self.commands.entity(*prev_view).despawn_related::<ViewEntities>();
        }

        state.view = Some(ent_id);

        let mut view_entity = match state.server_entity_to_client_entity.get(&ent_id) {
            Some(ent) => self.commands.entity(*ent),
            None => {
                // This used to be a warning, but it seems like the view is pretty much always
                // set before the player is spawned.
                debug!("Server tried to set view on non-existent entity {ent_id}");
                let entity = self.commands.spawn((Transform::default(), ChildOf(state.worldspawn)));
                state.server_entity_to_client_entity.insert(ent_id, entity.id());
                entity
            }
        };

        // Viewing entity should be invisible (e.g. do not show player model)
        view_entity.insert(Visibility::Hidden).insert_if_new(view::ViewEffects::default());

        let view_entity = view_entity.id();
        let worldspawn = state.worldspawn;

        let world_template = self
            .settings
            .camera_templates
            .world
            .filter(|cam| self.commands.get_entity(*cam).is_ok())
            .unwrap_or(self.settings.default_world_camera_template);
        let Ok(mut world_camera_entity) = self.commands.get_entity(world_template) else {
            warn!("No world camera template");
            return;
        };

        // The world cameras are positioned by the view's `RefDef` (see `view::apply_refdef`),
        // which is relative to the worldspawn, so they don't follow the view entity's rotation.
        world_camera_entity
            .clone_and_spawn_with_opt_out(|builder| {
                builder.deny::<Template>();
            })
            .insert((ViewFor(view_entity), ChildOf(worldspawn)))
            .queue(view::capture_view_base);

        // Renders the same view as the world camera for screenshots.
        let screenshot_camera = world_camera_entity
            .clone_and_spawn_with_opt_out(|builder| {
                builder.deny::<Template>();
            })
            .insert((ViewFor(view_entity), ChildOf(worldspawn)))
            .queue(view::capture_view_base)
            .queue(screenshot::make_screenshot_camera)
            .id();

        let overlay_template = self
            .settings
            .camera_templates
            .overlay
            .filter(|cam| self.commands.get_entity(*cam).is_ok())
            .unwrap_or(self.settings.default_overlay_camera_template);
        let Ok(mut overlay_camera_entity) = self.commands.get_entity(overlay_template) else {
            warn!("No overlay camera template");
            return;
        };

        overlay_camera_entity
            .clone_and_spawn_with_opt_out(|builder| {
                builder.deny::<Template>();
            })
            .insert((ViewFor(view_entity), ChildOf(worldspawn)));

        // Draws over the screenshot camera's image.
        overlay_camera_entity
            .clone_and_spawn_with_opt_out(|builder| {
                builder.deny::<Template>();
            })
            .insert((
                ViewFor(view_entity),
                ChildOf(worldspawn),
                screenshot::ScreenshotOverlayOf(screenshot_camera),
            ))
            .queue(screenshot::make_screenshot_overlay_camera);

        self.commands.queue(MakeHud { owner: view_entity, components: ViewFor(view_entity) });
    }

    pub fn sound(
        &mut self,
        volume: Option<u32>,
        attenuation: Option<f32>,
        entity_id: u32,
        channel: i32,
        sound_id: u32,
        position: Vec3,
    ) {
        let Some(state) = self.conn.client_state.as_ref() else {
            return;
        };

        // Sometimes sounds get started on entities like triggers, which aren't networked.
        // This takes that into account.
        let entity =
            state.server_entity_to_client_entity.get(&entity_id).cloned().unwrap_or_else(|| {
                trace!("starting sound on non-networked entity {entity_id} at {position}");

                state.worldspawn
            });

        trace!("starting sound with id {} on entity {} channel {}", sound_id, entity_id, channel);

        let entity_origin =
            self.transforms.get(entity).map(|trans| trans.translation).unwrap_or_default();

        let origin = position - entity_origin;
        let volume = volume.unwrap_or(DEFAULT_SOUND_PACKET_VOLUME);
        let attenuation = attenuation.unwrap_or(DEFAULT_SOUND_PACKET_ATTENUATION);
        if let Some(sound) = state.sounds.get(sound_id as usize) {
            self.commands.write_message(MixerMessage::StartSound(StartSound {
                entity,
                src: sound.sample.clone(),
                ent_channel: channel,
                volume: volume as f32 / 255.0,
                attenuation,
                origin,
            }));
        }
    }

    pub fn static_sound(&mut self, origin: Vec3, sound_id: u32, volume: u32, attenuation: u32) {
        if let Some(state) = self.conn.client_state.as_ref()
            && let Some(sound) = state.sounds.get(sound_id as usize)
        {
            self.commands.write_message(MixerMessage::StartStaticSound(StartStaticSound {
                world: state.worldspawn,
                src: sound.sample.clone(),
                origin,
                volume: volume as f32 / 255.,
                attenuation: attenuation as f32 / 64.,
            }));
        }
    }

    pub fn stop_sound(&mut self, entity_id: u32, channel: i32) {
        if let Some(state) = self.conn.client_state.as_ref() {
            self.commands.write_message(MixerMessage::StopSound(StopSound {
                entity: state
                    .server_entity_to_client_entity
                    .get(&entity_id)
                    .cloned()
                    .unwrap_or(state.worldspawn),
                ent_channel: channel,
            }));
        }
    }

    pub fn spawn_baseline(&mut self, ent_id: u32, baseline: EntityState) {
        let msg_time = self.conn.last_msg_time.as_secs_f64();
        if let Some(state) = self.conn.client_state.as_mut() {
            state.spawn_entities(self.commands.reborrow(), ent_id, baseline, msg_time);
        }
    }

    pub fn spawn_static(&mut self, static_state: EntityState) {
        let Some(state) = self.conn.client_state.as_mut() else {
            return;
        };

        let EntityState { origin, angles, model_id, frame_id, skin_id, .. } = static_state;

        let mut ent = self.commands.spawn((
            // Same conversion as dynamic entities: `angles` is a Quake pitch/yaw/roll vector in
            // degrees.
            Transform::from_translation(origin)
                .with_rotation(QAngles::from(angles.to_array()).into()),
            // TODO: Handle alpha, colormap, effects and scale.
            Visibility::Inherited,
            ChildOf(state.worldspawn),
        ));

        if let Some(model) = state.loaded_model(model_id as usize) {
            ent.insert((
                WorldAssetRoot(model.clone()),
                MdlSettings { frame: frame_id, skin: skin_id },
            ));
        }
    }

    /// `svc_particle`.
    pub fn particle(&mut self, origin: Vec3, direction: Vec3, count: u32, color: u32) {
        self.commands.write_message(ParticleEvent::from_particle_cmd(
            origin,
            direction,
            // `R_RunParticleEffect` treats 255 and up as an explosion.
            count.min(u8::MAX as u32) as u8,
            // A palette index.
            color as u8,
        ));
    }

    /// `svc_temp_entity`: particles, sounds and beams (but no dynamic lights).
    pub fn temp_entity(&mut self, temp_entity: &net::TempEntity) {
        let Some(state) = self.conn.client_state.as_ref() else {
            return;
        };
        // The player's own beams (the lightning gun) start at the player, like `CL_UpdateTEnts`.
        let (key, follow) = match *temp_entity {
            net::TempEntity::Beam { entity_id, .. } => {
                let follow = (state.view.map(i64::from) == Some(i64::from(entity_id)))
                    .then(|| state.server_entity_to_client_entity.get(&(entity_id as u32)))
                    .flatten()
                    .copied();
                (BeamKey::Server(entity_id), follow)
            }
            net::TempEntity::Point { .. } => (BeamKey::Server(0), None),
        };
        let worldspawn = state.worldspawn;
        temp_entity_effects(
            temp_entity,
            self.temp_entity_assets.as_deref(),
            key,
            follow,
            &mut rand::rng(),
        )
        .write_commands(worldspawn, &mut self.commands);
    }

    pub fn stuff_text(&mut self, text: QString) {
        let Some(text) = self.conn.stuff_text.push(&text.to_str()) else {
            return;
        };
        // TODO: This unnecessarily allocates for single commands.
        let commands = bevy_mod_commands::parse::commands(&text);
        match commands {
            Ok(("", parsed)) => {
                for command in parsed {
                    self.commands.trigger(RunCmd::new(*self.client, command.into_owned()));
                }
            }
            Ok((rest, _)) => {
                warn!("Failed to parse `stufftext` (remaining text: {rest:?})");
            }
            Err(err) => self.console_output.println(format!("{err}"), &self.wall_time),
        }
    }

    pub fn time(&mut self, time: f32) {
        let last_msg_time = self.conn.last_msg_time;
        if self.conn.is_connected()
            && let Some(state) = &mut self.conn.client_state
            && !last_msg_time.is_zero()
        {
            state.disable_dead_entities(|entity| {
                self.commands.entity(entity).insert_recursive::<Children>(Disabled);
            });
        }

        self.conn.prev_msg_time = last_msg_time;
        self.conn.last_msg_time = Duration::from_secs_f32(time);
    }

    /// Replaces a lightstyle, like `svc_lightstyle`.
    pub fn lightstyle(&mut self, id: u32, value: QString) -> Result<(), ClientError> {
        let Some(state) = self.conn.client_state.as_mut() else {
            return Ok(());
        };

        state.set_lightstyle(id as usize, value);
        Ok(())
    }

    pub fn update_stat(&mut self, stat: net::ClientStat, value: i32) {
        use net::ClientStat as Stat;

        if let Some(state) = self.conn.client_state.as_mut()
            && let Some(slot) = state.stats.get_mut(stat as usize)
        {
            *slot = value;
        }

        match stat {
            Stat::TotalSecrets => self.level_stats.total_secrets = value,
            Stat::TotalMonsters => self.level_stats.total_monsters = value,
            Stat::FoundSecrets => self.level_stats.secrets = value,
            Stat::KilledMonsters => self.level_stats.monsters = value,
            // The rest are only in the stats, as they're sent in `PlayerData` by Quake servers.
            _ => {}
        }
    }

    /// Updates a player slot on the scoreboard with `update`, like `svc_updatename` etc.
    pub fn update_player_info(
        &mut self,
        player_id: u32,
        update: impl FnOnce(&mut crate::client::state::PlayerInfo),
    ) {
        let Some(state) = self.conn.client_state.as_mut() else {
            return;
        };
        match state.players.get_mut(player_id as usize) {
            Some(player) => update(player),
            None => warn!(
                "Update for player {player_id}, but there are only {} slots",
                state.players.len()
            ),
        }
    }
}
