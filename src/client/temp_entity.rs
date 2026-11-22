//! Temporary entities (`svc_temp_entity`, and CSQC's `te_*` builtins): impact particles and
//! sounds, explosions, and beams.
//!
//! [`temp_entity_effects`] works out what a temp entity does, like Quake's `CL_ParseTEnt`. Beams
//! are drawn like Quake's `CL_UpdateTEnts`: a copy of the beam's model every 30 units from its
//! start to its end, for 0.2 seconds unless the beam is sent again.

use bevy::{
    prelude::*,
    world_serialization::{WorldAsset, WorldAssetRoot},
};
use bevy_seedling::prelude::AudioSample;
use rand::Rng;
use seismon_utils::QAngles;

use crate::{
    client::{
        particles::ParticleEvent,
        sound::{MixerMessage, StartSound},
    },
    common::net::{BeamEntityKind, PointEntityKind, TempEntity},
};

/// How long a beam lasts after it was last sent.
const BEAM_SECS: f64 = 0.2;
/// The distance between the models that make up a beam.
const BEAM_SEGMENT_LEN: f32 = 30.;

/// The sounds and models that temp entities use, which Quake loads in `CL_InitTEnts`.
#[derive(Resource, Debug, Clone)]
pub struct TempEntityAssets {
    pub tink: Handle<AudioSample>,
    pub ricochets: [Handle<AudioSample>; 3],
    pub explosion: Handle<AudioSample>,
    pub wizard_hit: Handle<AudioSample>,
    pub knight_hit: Handle<AudioSample>,
    /// `progs/bolt.mdl`, `bolt2.mdl` and `bolt3.mdl`.
    pub bolts: [Handle<WorldAsset>; 3],
    /// `progs/beam.mdl`, for the grappling hook. Not every game has it; if it's missing, loading it
    /// just logs an error.
    pub beam: Handle<WorldAsset>,
}

impl FromWorld for TempEntityAssets {
    fn from_world(world: &mut World) -> Self {
        let assets = world.resource::<AssetServer>();
        let sound = |name: &str| assets.load(format!("sound/{name}"));
        Self {
            tink: sound("weapons/tink1.wav"),
            ricochets: ["ric1", "ric2", "ric3"].map(|name| sound(&format!("weapons/{name}.wav"))),
            explosion: sound("weapons/r_exp3.wav"),
            wizard_hit: sound("wizard/hit.wav"),
            knight_hit: sound("hknight/hit.wav"),
            bolts: ["bolt", "bolt2", "bolt3"].map(|name| assets.load(format!("progs/{name}.mdl"))),
            beam: assets.load("progs/beam.mdl"),
        }
    }
}

/// What a beam belongs to. A new beam replaces the one with the same key and model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BeamKey {
    /// A server entity, by its entity number.
    Server(i16),
    /// A CSQC entity.
    Csqc(Entity),
}

/// Starts (or extends) a beam.
#[derive(Message, Debug, Clone)]
pub struct StartBeam {
    pub key: BeamKey,
    pub model: Handle<WorldAsset>,
    pub start: Vec3,
    pub end: Vec3,
    /// An entity whose origin the beam starts at while it lasts (the player, for the player's
    /// lightning, as in Quake).
    pub follow: Option<Entity>,
}

/// The effects of a temp entity.
#[derive(Debug, Default)]
pub struct TempEntityEffects {
    pub particles: Option<ParticleEvent>,
    /// The sound and where it plays.
    pub sound: Option<(Handle<AudioSample>, Vec3)>,
    pub beam: Option<StartBeam>,
}

impl TempEntityEffects {
    /// Writes the effects' messages, with sounds on the client's worldspawn `worldspawn`.
    pub fn write(self, worldspawn: Entity, mut write: impl FnMut(TempEntityMessage)) {
        if let Some(particles) = self.particles {
            write(TempEntityMessage::Particles(particles));
        }
        if let Some((src, origin)) = self.sound {
            // Like `S_StartSound(-1, 0, ...)`: channel 0, so it doesn't stop other sounds.
            write(TempEntityMessage::Sound(MixerMessage::StartSound(StartSound {
                entity: worldspawn,
                src,
                ent_channel: 0,
                volume: 1.,
                attenuation: 1.,
                origin,
            })));
        }
        if let Some(beam) = self.beam {
            write(TempEntityMessage::Beam(beam));
        }
    }

    /// Writes the effects' messages with `commands`.
    pub fn write_commands(self, worldspawn: Entity, commands: &mut Commands) {
        self.write(worldspawn, |message| match message {
            TempEntityMessage::Particles(m) => {
                commands.write_message(m);
            }
            TempEntityMessage::Sound(m) => {
                commands.write_message(m);
            }
            TempEntityMessage::Beam(m) => {
                commands.write_message(m);
            }
        });
    }

    /// Writes the effects' messages to `world`.
    pub fn write_world(self, worldspawn: Entity, world: &mut World) {
        self.write(worldspawn, |message| match message {
            TempEntityMessage::Particles(m) => {
                world.write_message(m);
            }
            TempEntityMessage::Sound(m) => {
                world.write_message(m);
            }
            TempEntityMessage::Beam(m) => {
                world.write_message(m);
            }
        });
    }
}

/// A message that a temp entity sends.
#[derive(Debug)]
pub enum TempEntityMessage {
    Particles(ParticleEvent),
    Sound(MixerMessage),
    Beam(StartBeam),
}

/// The impact sound of a spike, like `CL_ParseTEnt`: usually a tink, sometimes a ricochet.
fn spike_sound(assets: &TempEntityAssets, rng: &mut impl Rng) -> Handle<AudioSample> {
    if rng.random_range(0..5) != 0 {
        return assets.tink.clone();
    }
    match rng.random_range(0..4) {
        1 => assets.ricochets[0].clone(),
        2 => assets.ricochets[1].clone(),
        _ => assets.ricochets[2].clone(),
    }
}

/// The effects of `temp_entity`, like `CL_ParseTEnt`. Without `assets` (they haven't been
/// loaded), there are only particles. Beams have the key `key`, and follow `follow`.
pub fn temp_entity_effects(
    temp_entity: &TempEntity,
    assets: Option<&TempEntityAssets>,
    key: BeamKey,
    follow: Option<Entity>,
    rng: &mut impl Rng,
) -> TempEntityEffects {
    let mut effects =
        TempEntityEffects { particles: ParticleEvent::from_temp_entity(temp_entity), ..default() };
    let Some(assets) = assets else {
        return effects;
    };

    match *temp_entity {
        TempEntity::Point { kind, origin } => {
            let sound = match kind {
                PointEntityKind::WizSpike => Some(assets.wizard_hit.clone()),
                PointEntityKind::KnightSpike => Some(assets.knight_hit.clone()),
                PointEntityKind::Spike | PointEntityKind::SuperSpike => {
                    Some(spike_sound(assets, rng))
                }
                PointEntityKind::Explosion
                | PointEntityKind::TarExplosion
                | PointEntityKind::ColorExplosion { .. } => Some(assets.explosion.clone()),
                PointEntityKind::Gunshot
                | PointEntityKind::LavaSplash
                | PointEntityKind::Teleport => None,
            };
            effects.sound = sound.map(|sound| (sound, origin));
        }
        TempEntity::Beam { kind, start, end, .. } => {
            let model = match kind {
                BeamEntityKind::Lightning { model_id } => {
                    assets.bolts[usize::from(model_id.clamp(1, 3)) - 1].clone()
                }
                BeamEntityKind::Grapple => assets.beam.clone(),
            };
            effects.beam = Some(StartBeam { key, model, start, end, follow });
        }
    }
    effects
}

/// A beam that is being drawn.
#[derive(Component, Debug)]
pub struct Beam {
    pub key: BeamKey,
    pub model: Handle<WorldAsset>,
    pub start: Vec3,
    pub end: Vec3,
    pub follow: Option<Entity>,
    /// When the beam stops, in `Time<Virtual>` seconds.
    pub die_at: f64,
    /// The models that the beam is drawn with, which are kept between frames.
    segments: Vec<Entity>,
}

/// The transforms of the models that make up a beam from `start` to `end`: one every 30 units,
/// facing along the beam, each rolled by its angle from `rolls`. Like `CL_UpdateTEnts`.
pub fn beam_segments(start: Vec3, end: Vec3, mut rolls: impl FnMut() -> f32) -> Vec<Transform> {
    let dist = end - start;
    let (pitch, yaw) = if dist.x == 0. && dist.y == 0. {
        (if dist.z > 0. { 90. } else { 270. }, 0.)
    } else {
        let yaw = dist.y.atan2(dist.x).to_degrees().rem_euclid(360.);
        let forward = dist.truncate().length();
        let pitch = dist.z.atan2(forward).to_degrees().rem_euclid(360.);
        (pitch, yaw)
    };

    let len = dist.length();
    let dir = dist.normalize_or_zero();
    let mut segments = Vec::new();
    let mut travelled = 0.;
    while travelled < len {
        let angles = QAngles { pitch_deg: pitch, yaw_deg: yaw, roll_deg: rolls() };
        segments.push(Transform {
            translation: start + dir * travelled,
            rotation: angles.into(),
            scale: Vec3::ONE,
        });
        travelled += BEAM_SEGMENT_LEN;
    }
    segments
}

/// Starts the beams in [`StartBeam`]s (replacing the beam with the same key and model), and draws
/// the beams that are still going.
pub fn update_beams(
    mut commands: Commands,
    time: Res<Time<Virtual>>,
    mut starts: MessageReader<StartBeam>,
    mut beams: Query<(Entity, &mut Beam)>,
    transforms: Query<&Transform, Without<BeamSegment>>,
    mut segments: Query<(&mut Transform, &mut Visibility), With<BeamSegment>>,
) {
    let now = time.elapsed_secs_f64();
    for start in starts.read() {
        let existing =
            beams.iter_mut().find(|(_, beam)| beam.key == start.key && beam.model == start.model);
        match existing {
            Some((_, mut beam)) => {
                beam.start = start.start;
                beam.end = start.end;
                beam.follow = start.follow;
                beam.die_at = now + BEAM_SECS;
            }
            None => {
                commands.spawn((
                    Name::new("Beam"),
                    Beam {
                        key: start.key,
                        model: start.model.clone(),
                        start: start.start,
                        end: start.end,
                        follow: start.follow,
                        die_at: now + BEAM_SECS,
                        segments: vec![],
                    },
                    Transform::default(),
                    Visibility::Visible,
                ));
            }
        }
    }

    let mut rng = rand::rng();
    for (entity, mut beam) in &mut beams {
        if beam.die_at < now {
            commands.entity(entity).despawn();
            continue;
        }
        let start = match beam.follow.and_then(|follow| transforms.get(follow).ok()) {
            Some(transform) => transform.translation,
            None => beam.start,
        };
        let layout = beam_segments(start, beam.end, || rng.random_range(0..360) as f32);

        let model = beam.model.clone();
        for (i, transform) in layout.iter().enumerate() {
            match beam.segments.get(i).copied().and_then(|e| segments.get_mut(e).ok()) {
                Some((mut old, mut visibility)) => {
                    *old = *transform;
                    if *visibility != Visibility::Inherited {
                        *visibility = Visibility::Inherited;
                    }
                }
                None => {
                    let segment = commands
                        .spawn((
                            BeamSegment,
                            WorldAssetRoot(model.clone()),
                            *transform,
                            Visibility::Inherited,
                            ChildOf(entity),
                        ))
                        .id();
                    if i < beam.segments.len() {
                        beam.segments[i] = segment;
                    } else {
                        beam.segments.push(segment);
                    }
                }
            }
        }
        for &unused in beam.segments.iter().skip(layout.len()) {
            if let Ok((_, mut visibility)) = segments.get_mut(unused) {
                *visibility = Visibility::Hidden;
            }
        }
    }
}

/// One of the models that make up a [`Beam`].
#[derive(Component, Debug)]
pub struct BeamSegment;

pub struct TempEntityPlugin;

impl Plugin for TempEntityPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartBeam>()
            .add_systems(Startup, |mut commands: Commands| {
                commands.init_resource::<TempEntityAssets>();
            })
            .add_systems(Update, update_beams);
    }
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;

    #[test]
    fn beams_have_a_segment_every_30_units() {
        let segments = beam_segments(Vec3::ZERO, Vec3::new(100., 0., 0.), || 0.);
        let xs = segments.iter().map(|t| t.translation.x).collect::<Vec<_>>();
        assert_eq!(xs, [0., 30., 60., 90.]);
        // Facing along the beam: the model's forward (+x) points from the start to the end.
        for segment in &segments {
            assert!((segment.rotation * Vec3::X - Vec3::X).length() < 1e-5);
        }

        let up = beam_segments(Vec3::ZERO, Vec3::new(0., 0., 45.), || 0.);
        assert_eq!(up.len(), 2);
        assert!(beam_segments(Vec3::ONE, Vec3::ONE, || 0.).is_empty());
    }

    #[test]
    fn beams_face_their_direction() {
        let segments = beam_segments(Vec3::ZERO, Vec3::new(0., 50., 0.), || 0.);
        assert!((segments[0].rotation * Vec3::X - Vec3::Y).length() < 1e-5);
    }

    #[test]
    fn spikes_tink_or_ricochet() {
        let assets = TempEntityAssets {
            tink: Handle::default(),
            ricochets: [0, 1, 2].map(|_| Handle::default()),
            explosion: Handle::default(),
            wizard_hit: Handle::default(),
            knight_hit: Handle::default(),
            bolts: [0, 1, 2].map(|_| Handle::default()),
            beam: Handle::default(),
        };
        let mut rng = StdRng::seed_from_u64(1);
        let spike = TempEntity::Point { kind: PointEntityKind::Spike, origin: Vec3::ONE };
        let effects =
            temp_entity_effects(&spike, Some(&assets), BeamKey::Server(0), None, &mut rng);
        assert!(effects.particles.is_some());
        assert_eq!(effects.sound.map(|(_, origin)| origin), Some(Vec3::ONE));

        let gunshot = TempEntity::Point { kind: PointEntityKind::Gunshot, origin: Vec3::ONE };
        let effects =
            temp_entity_effects(&gunshot, Some(&assets), BeamKey::Server(0), None, &mut rng);
        assert!(effects.sound.is_none());

        let lightning = TempEntity::Beam {
            kind: BeamEntityKind::Lightning { model_id: 2 },
            entity_id: 1,
            start: Vec3::ZERO,
            end: Vec3::X,
        };
        let effects =
            temp_entity_effects(&lightning, Some(&assets), BeamKey::Server(1), None, &mut rng);
        assert!(effects.particles.is_none() && effects.sound.is_none());
        assert_eq!(effects.beam.map(|beam| beam.key), Some(BeamKey::Server(1)));
    }
}
