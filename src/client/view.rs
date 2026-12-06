//! View effects applied on top of the player's look angles and origin: eye height, view bob, view
//! roll, damage kick and weapon punch. Mirrors vanilla `view.c` (`V_CalcRefdef` and friends).

use std::{f32::consts::PI, time::Duration};

use bevy::{camera::visibility::RenderLayers, log::error, prelude::*};
use bevy_mod_commands::{CvarCache, Registry};
use seismon_utils::{QAngles, duration_to_f32, write_if_neq};
use serde::Deserialize;

use crate::{
    client::{
        ClientRoot, Connection,
        hud::HudIntermission,
        inventory::FaceAnim,
        post_process::{Bonus, ColorShift, Contents, Damage, Powerup},
        state::ViewModel,
        systems::frame::ViewFor,
    },
    common::net::DEFAULT_VIEWHEIGHT,
    server::math::make_vectors,
};

/// Per-view state used to compute the final camera and viewmodel transforms. Lives on the view
/// entity (the entity set by `SetView`).
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component)]
#[require(
    ColorShift<Contents>,
    ColorShift<Damage>,
    ColorShift<Bonus>,
    ColorShift<Powerup>,
    RefDef
)]
pub struct ViewEffects {
    /// Eye height above the view entity's origin (`view_ofs.z` on the server).
    pub view_height: f32,
    /// The player's velocity as sent by the server, used for bob and roll.
    pub velocity: Vec3,
    /// Weapon-fire kick from the server (`punchangle`).
    pub punch_angles: QAngles,
    pub health: i32,
    /// Damage kick roll in degrees at full strength.
    pub dmg_roll: f32,
    /// Damage kick pitch in degrees at full strength.
    pub dmg_pitch: f32,
    /// Remaining damage kick time in seconds; the kick decays linearly to zero over `v_kicktime`.
    pub dmg_time: f32,
    /// Whether the server says the player is on the ground, used for stair smoothing.
    pub on_ground: bool,
    /// The smoothed origin Z used to ease the eye up stairs (vanilla `oldz`). `None` until the
    /// first frame.
    pub step_z: Option<f32>,
}

impl Default for ViewEffects {
    fn default() -> Self {
        Self {
            view_height: DEFAULT_VIEWHEIGHT,
            velocity: Vec3::ZERO,
            punch_angles: QAngles::default(),
            health: 0,
            dmg_roll: 0.,
            dmg_pitch: 0.,
            dmg_time: 0.,
            on_ground: false,
            step_z: None,
        }
    }
}

/// The local transform of a view-attached entity (world camera, viewmodel) before any view effects
/// are applied. Captured from whatever template the entity was spawned from.
#[derive(Component, Reflect, Clone, Copy, Debug)]
#[reflect(Component)]
pub struct ViewBase(pub Transform);

/// Inserts `ViewBase` on an entity from its current `Transform`.
pub fn capture_view_base(mut entity: EntityWorldMut) {
    let transform = entity.get::<Transform>().copied().unwrap_or_default();
    entity.insert(ViewBase(transform));
}

/// How long the HUD shows the "pain" face after taking damage.
const FACE_ANIM_SECS: f32 = 0.2;

/// Port of `V_ParseDamage`: flash the screen and start a damage kick away from `source`.
pub fn handle_damage(
    In((armor, blood, source)): In<(u32, u32, Vec3)>,
    mut commands: Commands,
    conn: Res<Connection>,
    client: Single<(&Registry, &CvarCache<KickVars>), With<ClientRoot>>,
    time: Res<Time<Virtual>>,
    mut views: Query<(&Transform, &mut ViewEffects)>,
    mut shifts: Query<&mut ColorShift<Damage>>,
) {
    let Some(view) = conn.client_state.as_ref().and_then(|state| state.view_entity()) else {
        return;
    };

    // Show the "pain" face on the HUD for a moment (`cl.faceanimtime = cl.time + 0.2`).
    commands.entity(view).insert(FaceAnim { until_secs: time.elapsed_secs() + FACE_ANIM_SECS });

    if let Ok(mut shift) = shifts.get_mut(view) {
        *shift = damage_flash(armor, blood, *shift);
    }

    let (registry, kick_vars) = *client;
    let kick_vars = match kick_vars.read(registry) {
        Ok(vars) => vars,
        Err(e) => {
            error!("Could not read kick cvars: {e}");
            return;
        }
    };

    let Ok((transform, mut effects)) = views.get_mut(view) else {
        return;
    };

    let (roll, pitch) = damage_kick(
        armor as f32,
        blood as f32,
        source - transform.translation,
        transform.rotation,
        kick_vars,
    );

    effects.dmg_roll = roll;
    effects.dmg_pitch = pitch;
    effects.dmg_time = kick_vars.kick_time;
}

/// How much damage was taken, for the strength of the flash and kick.
fn damage_count(armor: f32, blood: f32) -> f32 {
    (blood * 0.5 + armor * 0.5).max(10.)
}

/// Returns the damage flash after taking damage, given the `current` one.
pub fn damage_flash(armor: u32, blood: u32, current: ColorShift<Damage>) -> ColorShift<Damage> {
    let color = if armor > blood {
        [200, 100, 100]
    } else if armor > 0 {
        [220, 50, 50]
    } else {
        [255, 0, 0]
    };
    // Successive hits accumulate, up to a limit.
    let percent = current.amount * 255. + 3. * damage_count(armor as f32, blood as f32);

    ColorShift::new(color, percent.min(150.)).with_decay(150.)
}

/// Returns the `(roll, pitch)` of a damage kick, given the vector from the view entity to the
/// damage source and the view entity's rotation.
pub fn damage_kick(
    armor: f32,
    blood: f32,
    to_source: Vec3,
    view_rotation: Quat,
    vars: KickVars,
) -> (f32, f32) {
    let count = damage_count(armor, blood);
    let from = to_source.normalize_or_zero();
    // Quake is Z-up with X forward, so Y is left and right is -Y.
    let forward = view_rotation * Vec3::X;
    let right = view_rotation * Vec3::NEG_Y;

    (count * from.dot(right) * vars.kick_roll, count * from.dot(forward) * vars.kick_pitch)
}

/// Fraction (in `[0, 1]`) of the damage kick remaining with `dmg_time` seconds left.
pub fn kick_factor(dmg_time: f32, kick_time: f32) -> f32 {
    if dmg_time > 0. && kick_time > 0. { (dmg_time / kick_time).min(1.) } else { 0. }
}

/// Where the view is and which way it looks this frame, in Quake space (relative to the client's
/// worldspawn). This is the only thing that positions the world cameras (see [`apply_refdef`]).
/// Lives on the view entity. Port of `r_refdef`'s `vieworg` and `viewangles`.
///
/// The engine computes it each frame from the player's look angles and the view effects (see
/// [`apply_view_effects`]), and full CSQC can then replace it with its own view.
#[derive(Component, Reflect, Clone, Copy, Debug, Default, PartialEq)]
#[reflect(Component)]
pub struct RefDef {
    pub origin: Vec3,
    /// Quake view angles: positive pitch looks down, and positive roll tilts the view right.
    pub angles: QAngles,
}

/// The rotation of a view with Quake view angles `angles`, in Quake space: the rotated X, Y and Z
/// axes are the view's forward, left and up vectors (as with `makevectors`).
pub fn view_rotation(angles: QAngles) -> Quat {
    Quat::from_mat3(&make_vectors(angles.to_array()))
}

/// The Quake view angles of a view with the rotation `rotation`. The inverse of
/// [`view_rotation`].
pub fn view_angles(rotation: Quat) -> QAngles {
    let (yaw, pitch, roll) = rotation.to_euler(EulerRot::ZYX);
    QAngles {
        pitch_deg: pitch.to_degrees(),
        yaw_deg: yaw.to_degrees(),
        roll_deg: roll.to_degrees(),
    }
}

/// The transform, relative to the worldspawn, of a camera whose template has the transform `base`
/// at the view described by `refdef`.
///
/// Camera templates are relative to the view entity's origin, which is [`DEFAULT_VIEWHEIGHT`]
/// below the eye (the default template is at the default eye height, and turns Bevy's cameras,
/// which look down -Z with Y up, to look along Quake's +X with Z up).
pub fn camera_transform(refdef: &RefDef, base: &ViewBase) -> Transform {
    let eye =
        Transform::from_translation(refdef.origin).with_rotation(view_rotation(refdef.angles));
    let offset =
        Transform { translation: base.0.translation - Vec3::Z * DEFAULT_VIEWHEIGHT, ..base.0 };
    eye * offset
}

/// The player's look angles: the ones that the client controls when it is playing, or else
/// (playing a demo) the view entity's, which follow the demo's view angles.
fn look_angles(conn: Option<&Connection>, view_rotation: Quat) -> QAngles {
    match conn.filter(|conn| !conn.is_demo()).and_then(Connection::client_state) {
        Some(state) => state.look_angles,
        None => view_angles(view_rotation),
    }
}

/// Computes each view's [`RefDef`] from its look angles and its eye height, bob, roll, damage kick
/// and punch. Port of `V_CalcRefdef` (and `V_CalcIntermissionRefdef`).
#[expect(clippy::type_complexity)]
pub fn apply_view_effects(
    time: Res<Time<Virtual>>,
    conn: Option<Res<Connection>>,
    client: Single<
        (
            &Registry,
            &CvarCache<IdleVars>,
            &CvarCache<BobVars>,
            &CvarCache<RollVars>,
            &CvarCache<KickVars>,
        ),
        With<ClientRoot>,
    >,
    intermission: Res<HudIntermission>,
    mut views: Query<(&Transform, &mut ViewEffects, &mut RefDef)>,
) {
    if views.is_empty() {
        return;
    }

    let (registry, idle_vars, bob_vars, roll_vars, kick_vars) = *client;
    let conn = conn.as_deref();

    // Port of `V_CalcIntermissionRefdef`: the view is exactly at the view entity's origin and
    // angles, with only the idle sway (at `v_idlescale 1`) applied. The viewmodel is hidden by
    // `ClientState::update_player`.
    if intermission.0.is_some() {
        let idle_vars = match idle_vars.read(registry) {
            Ok(vars) => vars,
            Err(e) => {
                error!("Could not read idle cvars: {e}");
                return;
            }
        };
        let idle = idle_angles(time.elapsed(), idle_vars, 1.);

        for (view_transform, _, mut refdef) in &mut views {
            let angles = look_angles(conn, view_transform.rotation) + idle;
            write_if_neq!(*refdef, RefDef { origin: view_transform.translation, angles });
        }

        return;
    }

    let (bob_vars, roll_vars, kick_vars) =
        match (bob_vars.read(registry), roll_vars.read(registry), kick_vars.read(registry)) {
            (Ok(bob), Ok(roll), Ok(kick)) => (bob, roll, kick),
            (bob, roll, kick) => {
                for e in [bob.err(), roll.err(), kick.err()].into_iter().flatten() {
                    error!("Could not read view cvars: {e}");
                }
                return;
            }
        };

    let dt = time.delta_secs();

    for (view_transform, mut effects, mut refdef) in &mut views {
        let bob = bob(time.elapsed(), effects.velocity, bob_vars);
        let look = look_angles(conn, view_transform.rotation);

        // V_CalcViewRoll
        let mut offset = QAngles {
            roll_deg: roll(view_rotation(look), effects.velocity, roll_vars),
            ..default()
        };

        if effects.dmg_time > 0. {
            let factor = kick_factor(effects.dmg_time, kick_vars.kick_time);
            offset.roll_deg += factor * effects.dmg_roll;
            offset.pitch_deg += factor * effects.dmg_pitch;
            effects.dmg_time -= dt;
        }

        if effects.health <= 0 {
            offset.roll_deg = 80.;
        }

        // V_CalcRefdef: the offsets are added to the view angles.
        let angles = look + offset + effects.punch_angles;

        let origin = view_transform.translation;
        let step_z = smooth_step(effects.step_z, origin.z, dt, effects.on_ground);
        write_if_neq!(effects.step_z, Some(step_z));
        let origin = origin + eye_offset(effects.view_height, bob) + Vec3::Z * (step_z - origin.z);

        // TODO: Bob the viewmodel (forward * bob * 0.4). It is drawn by the overlay camera, so
        // isn't moved by the view.
        write_if_neq!(*refdef, RefDef { origin, angles });
    }
}

/// The cameras that show a view of the world (the world camera and the screenshot camera), as
/// opposed to the overlay cameras, which have render layers.
type ViewCameraFilter = (With<Camera3d>, Without<ViewModel>, Without<RenderLayers>);

/// Moves each world camera (including the screenshot camera) to its view's [`RefDef`].
pub fn apply_refdef(
    views: Query<&RefDef>,
    mut cameras: Query<(&mut Transform, &ViewBase, &ViewFor), ViewCameraFilter>,
) {
    for (mut transform, base, ViewFor(view)) in &mut cameras {
        if let Ok(refdef) = views.get(*view) {
            write_if_neq!(*transform, camera_transform(refdef, base));
        }
    }
}

/// The offset of the eye from the view entity's origin, in world space.
pub fn eye_offset(view_height: f32, bob: f32) -> Vec3 {
    Vec3::new(1. / 32., 1. / 32., view_height + bob + 1. / 32.)
}

/// How far the eye may trail the origin after stepping up.
const STEP_MAX_LAG: f32 = 12.;
/// How fast the eye catches up with the origin after stepping up, in units per second.
const STEP_SPEED: f32 = 80.;

/// Port of the stair smoothing in `V_CalcRefdef`: returns the new smoothed origin Z, given the
/// previous one and the real origin Z. The eye eases up while walking up steps, but follows the
/// origin exactly when moving down or in the air.
pub fn smooth_step(old_z: Option<f32>, z: f32, dt: f32, on_ground: bool) -> f32 {
    match old_z {
        Some(old) if on_ground && z > old => {
            (old + dt.max(0.) * STEP_SPEED).min(z).max(z - STEP_MAX_LAG)
        }
        _ => z,
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct MouseVars {
    #[serde(rename(deserialize = "m_pitch"))]
    pub pitch_factor: f32,
    #[serde(rename(deserialize = "m_yaw"))]
    pub yaw_factor: f32,
    #[serde(rename(deserialize = "sensitivity"))]
    pub sensitivity: f32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct KickVars {
    #[serde(rename(deserialize = "v_kickpitch"))]
    pub kick_pitch: f32,
    #[serde(rename(deserialize = "v_kickroll"))]
    pub kick_roll: f32,
    #[serde(rename(deserialize = "v_kicktime"))]
    pub kick_time: f32,
}

#[derive(Deserialize, Clone, Copy, Debug, Default)]
pub struct BobVars {
    pub cl_bob: f32,
    pub cl_bobcycle: f32,
    pub cl_bobup: f32,
}

/// Port of `V_CalcBob`.
pub fn bob(time: Duration, velocity: Vec3, vars: BobVars) -> f32 {
    let time = duration_to_f32(time);
    let ratio = (time % vars.cl_bobcycle) / vars.cl_bobcycle;
    let cycle = if ratio < vars.cl_bobup {
        PI * ratio / vars.cl_bobup
    } else {
        PI + PI * (ratio - vars.cl_bobup) / (1.0 - vars.cl_bobup)
    };

    // drop z coordinate
    let vel_mag = velocity.truncate().length();
    let bob = vars.cl_bob * (vel_mag * 0.3 + vel_mag * 0.7 * cycle.sin());

    bob.clamp(-7., 4.)
}

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct RollVars {
    pub cl_rollangle: f32,
    pub cl_rollspeed: f32,
}

/// Port of `V_CalcRoll`: roll the view towards the direction of strafing.
pub fn roll(view_rotation: Quat, velocity: Vec3, vars: RollVars) -> f32 {
    // Quake is Z-up with X forward, so Y is left and right is -Y.
    let right = view_rotation * Vec3::NEG_Y;
    let side = velocity.dot(right);
    let sign = if side < 0. { -1. } else { 1. };
    let side_abs = side.abs();

    let roll_abs = if side_abs < vars.cl_rollspeed {
        side_abs * vars.cl_rollangle / vars.cl_rollspeed
    } else {
        vars.cl_rollangle
    };

    roll_abs * sign
}

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct IdleVars {
    pub v_iyaw_cycle: f32,
    pub v_iroll_cycle: f32,
    pub v_ipitch_cycle: f32,
    pub v_iyaw_level: f32,
    pub v_iroll_level: f32,
    pub v_ipitch_level: f32,
}

/// Port of `V_AddIdle`: the slow view sway, scaled by `v_idlescale`.
pub fn idle_angles(time: Duration, vars: IdleVars, scale: f32) -> QAngles {
    let time = duration_to_f32(time);
    QAngles {
        roll_deg: scale * (time * vars.v_iroll_cycle).sin() * vars.v_iroll_level,
        pitch_deg: scale * (time * vars.v_ipitch_cycle).sin() * vars.v_ipitch_level,
        yaw_deg: scale * (time * vars.v_iyaw_cycle).sin() * vars.v_iyaw_level,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOB: BobVars = BobVars { cl_bob: 0.02, cl_bobcycle: 0.6, cl_bobup: 0.5 };
    const ROLL: RollVars = RollVars { cl_rollangle: 2.0, cl_rollspeed: 200.0 };
    const KICK: KickVars = KickVars { kick_pitch: 0.6, kick_roll: 0.6, kick_time: 0.5 };
    const IDLE: IdleVars = IdleVars {
        v_iyaw_cycle: 2.,
        v_iroll_cycle: 0.5,
        v_ipitch_cycle: 1.,
        v_iyaw_level: 0.3,
        v_iroll_level: 0.1,
        v_ipitch_level: 0.3,
    };

    #[test]
    fn idle_is_bounded_and_scaled() {
        for i in 0..1000 {
            let time = Duration::from_millis(i * 13);
            let zero = idle_angles(time, IDLE, 0.);
            assert_eq!([zero.pitch_deg, zero.yaw_deg, zero.roll_deg], [0.; 3]);

            let a = idle_angles(time, IDLE, 1.);
            assert!(a.pitch_deg.abs() <= IDLE.v_ipitch_level + 1e-6);
            assert!(a.yaw_deg.abs() <= IDLE.v_iyaw_level + 1e-6);
            assert!(a.roll_deg.abs() <= IDLE.v_iroll_level + 1e-6);
        }

        // `sin(t * cycle) * level`: a quarter period in, pitch is at its peak.
        let peak = idle_angles(Duration::from_secs_f32(PI / 2.), IDLE, 1.);
        assert!((peak.pitch_deg - IDLE.v_ipitch_level).abs() < 1e-5);
    }

    #[test]
    fn bob_is_bounded_and_zero_when_still() {
        for i in 0..1000 {
            let time = Duration::from_millis(i * 7);
            assert_eq!(bob(time, Vec3::ZERO, BOB), 0.);
            for speed in [50., 320., 1000., 10000.] {
                let b = bob(time, Vec3::new(speed, speed * 0.5, 100.), BOB);
                assert!((-7. ..=4.).contains(&b), "bob {b} out of range");
            }
        }
    }

    #[test]
    fn roll_follows_strafe_direction() {
        let yaw = Quat::from(QAngles { yaw_deg: 37., ..default() });
        let right = yaw * Vec3::NEG_Y;

        assert!(roll(yaw, right * 100., ROLL) > 0.);
        assert!(roll(yaw, -right * 100., ROLL) < 0.);
        assert_eq!(roll(yaw, Vec3::ZERO, ROLL), 0.);
        // Forward movement doesn't roll.
        assert!(roll(yaw, yaw * Vec3::X * 300., ROLL).abs() < 1e-4);
        // Linear below `cl_rollspeed`, saturates above.
        assert!((roll(yaw, right * 100., ROLL) - 1.).abs() < 1e-4);
        assert!((roll(yaw, right * 1000., ROLL) - ROLL.cl_rollangle).abs() < 1e-4);
        assert!((roll(yaw, -right * 1000., ROLL) + ROLL.cl_rollangle).abs() < 1e-4);
    }

    #[test]
    fn damage_flash_matches_quake() {
        let none = ColorShift::<Damage>::default();
        let flash = |color, percent| ColorShift::<Damage>::new(color, percent).with_decay(150.);

        // The minimum count is 10.
        assert_eq!(damage_flash(0, 4, none), flash([255, 0, 0], 30.));
        assert_eq!(damage_flash(10, 30, none), flash([220, 50, 50], 60.));
        assert_eq!(damage_flash(40, 20, none), flash([200, 100, 100], 90.));
        // Accumulates, and is capped.
        let hit = damage_flash(0, 40, none);
        assert!((damage_flash(0, 40, hit).amount - 120. / 255.).abs() < 1e-6);
        assert_eq!(damage_flash(0, 200, hit), flash([255, 0, 0], 150.));
    }

    #[test]
    fn damage_kick_direction() {
        let rot = Quat::IDENTITY;
        // Hit from the right: roll kick, no pitch.
        let (r, p) = damage_kick(0., 40., Vec3::NEG_Y * 100., rot, KICK);
        assert!((r - 20. * 0.6).abs() < 1e-4 && p.abs() < 1e-4);
        // Hit from the front: pitch kick, no roll. Minimum count is 10.
        let (r, p) = damage_kick(0., 2., Vec3::X * 100., rot, KICK);
        assert!(r.abs() < 1e-4 && (p - 10. * 0.6).abs() < 1e-4);
    }

    #[test]
    fn step_smoothing() {
        let dt = 0.01;
        // Stepping up 18 units: the eye starts at most 12 below, then rises at 80u/s.
        let mut z = smooth_step(Some(0.), 18., dt, true);
        assert_eq!(z, 6.);
        z = smooth_step(Some(z), 18., dt, true);
        assert!((z - 6.8).abs() < 1e-5);
        for _ in 0..100 {
            z = smooth_step(Some(z), 18., dt, true);
        }
        assert_eq!(z, 18.);

        // In the air, moving down, or on the first frame: follow the origin exactly.
        assert_eq!(smooth_step(Some(0.), 18., dt, false), 18.);
        assert_eq!(smooth_step(Some(18.), 0., dt, true), 0.);
        assert_eq!(smooth_step(None, 18., dt, true), 18.);
    }

    /// The default world camera template's transform.
    fn default_base() -> ViewBase {
        let mut world = World::new();
        let camera = world.spawn(crate::client::default_world_camera()).id();
        ViewBase(*world.get::<Transform>(camera).unwrap())
    }

    const ANGLES: [[f32; 3]; 5] =
        [[0., 0., 0.], [30., 0., 0.], [-45., 90., 0.], [10., 200., 15.], [-80., -30., -20.]];

    #[test]
    fn view_rotation_matches_angle_vectors() {
        for angles in ANGLES {
            let rotation = view_rotation(angles.into());
            let vectors = crate::server::math::angle_vectors(angles);
            assert!((rotation * Vec3::X).abs_diff_eq(vectors.forward, 1e-5), "{angles:?}");
            assert!((rotation * Vec3::NEG_Y).abs_diff_eq(vectors.right, 1e-5), "{angles:?}");
            assert!((rotation * Vec3::Z).abs_diff_eq(vectors.up, 1e-5), "{angles:?}");

            // The angles may wrap (e.g. a yaw of 200 is -160), but describe the same view.
            let back = view_angles(rotation);
            assert!(view_rotation(back).abs_diff_eq(rotation, 1e-5), "{angles:?}: {back:?}");
            assert!((back.pitch_deg - angles[0]).abs() < 1e-3, "{angles:?}: {back:?}");
        }
        // Positive pitch looks down.
        assert!((view_rotation([30., 0., 0.].into()) * Vec3::X).z < 0.);
    }

    #[test]
    fn camera_looks_along_the_view() {
        let base = default_base();
        for angles in ANGLES {
            let origin = Vec3::new(1., 2., 3.);
            let camera = camera_transform(&RefDef { origin, angles: angles.into() }, &base);
            let vectors = crate::server::math::angle_vectors(angles);
            // Bevy cameras look down -Z with Y up.
            assert!(camera.forward().abs_diff_eq(vectors.forward, 1e-5), "{angles:?}");
            assert!(camera.up().abs_diff_eq(vectors.up, 1e-5), "{angles:?}");
            // The default template is at the eye.
            assert!(camera.translation.abs_diff_eq(origin, 1e-5), "{angles:?}");
        }
    }

    #[test]
    fn kick_decays_linearly() {
        assert_eq!(kick_factor(KICK.kick_time, KICK.kick_time), 1.);
        assert!((kick_factor(KICK.kick_time / 2., KICK.kick_time) - 0.5).abs() < 1e-6);
        assert_eq!(kick_factor(0., KICK.kick_time), 0.);
        assert_eq!(kick_factor(-0.1, KICK.kick_time), 0.);
    }
}
