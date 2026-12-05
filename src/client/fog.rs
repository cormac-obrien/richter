//! Global fog, as in FitzQuake: set by worldspawn's `fog` key, `svc_fog` and the `fog` command.
//!
//! This is drawn with Bevy's [`DistanceFog`], so it doesn't look exactly like other engines.

use bevy::prelude::*;
use bevy_mod_commands::{ExecResult, RegisterCmdExt as _};
use clap::Parser;

use super::{Connection, ServerMessageSystems, WorldCameraFilter};

/// Quake units per Bevy unit (metre).
const QUAKE_UNITS_PER_METRE: f32 = 39.37008;

/// The fog colour when nothing has set one, as in FitzQuake.
const DEFAULT_COLOR: Vec3 = Vec3::splat(0.3);

/// A fog setting, in Quake's terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// As in FitzQuake, where it's the OpenGL `GL_EXP2` density per 64 Quake units.
    pub density: f32,
    /// sRGB colour, each channel from 0 to 1.
    pub color: Vec3,
}

impl Default for Fog {
    fn default() -> Self {
        Self { density: 0., color: DEFAULT_COLOR }
    }
}

impl Fog {
    /// Parses worldspawn's `fog` key: `"density"` or `"density r g b"`, like `Fog_ParseWorldspawn`.
    pub fn parse(value: &str) -> Option<Self> {
        let values = value.split_whitespace().map(str::parse).collect::<Result<Vec<f32>, _>>();
        match values.ok()?[..] {
            [density] => Some(Self { density, ..default() }),
            [density, r, g, b, ..] => Some(Self { density, color: Vec3::new(r, g, b) }),
            _ => None,
        }
    }

    fn sanitized(self) -> Self {
        Self { density: self.density.max(0.), color: self.color.clamp(Vec3::ZERO, Vec3::ONE) }
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            density: self.density.lerp(other.density, t),
            color: self.color.lerp(other.color, t),
        }
    }

    /// Bevy's equivalent of this fog, or `None` if there's no fog.
    pub fn distance_fog(self) -> Option<DistanceFog> {
        (self.density > 0.).then(|| DistanceFog {
            color: Color::srgb(self.color.x, self.color.y, self.color.z),
            directional_light_color: Color::NONE,
            falloff: FogFalloff::ExponentialSquared {
                // Quake's density is per 64 units, Bevy's per metre.
                density: self.density / 64. * QUAKE_UNITS_PER_METRE,
            },
            ..default()
        })
    }
}

/// The fog of the current level, on the client's worldspawn. Like `Fog_NewMap`, each level starts
/// with the fog from its worldspawn.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct MapFog {
    from: Fog,
    to: Fog,
    /// When the fade from `from` to `to` started, in seconds of client time.
    start: f64,
    /// How long the fade takes, in seconds.
    duration: f32,
}

impl MapFog {
    pub fn new(fog: Fog) -> Self {
        Self { from: fog, to: fog, start: 0., duration: 0. }
    }

    /// The fog at `time`.
    pub fn at(&self, time: f64) -> Fog {
        if self.duration <= 0. {
            return self.to;
        }
        let t = ((time - self.start) as f32 / self.duration).clamp(0., 1.);
        self.from.lerp(self.to, t)
    }

    /// Fades from the fog at `time` to `fog` over `duration` seconds.
    pub fn fade_to(&mut self, fog: Fog, time: f64, duration: f32) {
        self.from = self.at(time);
        self.to = fog.sanitized();
        self.start = time;
        self.duration = duration.max(0.);
    }

    /// The fog that is being faded to.
    pub fn target(&self) -> Fog {
        self.to
    }
}

/// Changes the current level's fog. Unset fields keep their current values.
#[derive(Message, Clone, Copy, Debug, Default, PartialEq)]
pub struct SetFog {
    pub density: Option<f32>,
    pub color: Option<Vec3>,
    /// Seconds to fade over.
    pub time: f32,
}

pub(crate) struct FogPlugin;

impl Plugin for FogPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<SetFog>()
            .add_systems(Update, (set_fog, apply_fog).chain().after(ServerMessageSystems));
    }
}

fn set_fog(
    mut messages: MessageReader<SetFog>,
    conn: Option<Res<Connection>>,
    mut fogs: Query<&mut MapFog>,
    time: Res<Time>,
) {
    let worldspawn =
        conn.as_ref().and_then(|conn| conn.client_state.as_ref()).map(|s| s.worldspawn);
    for &SetFog { density, color, time: fade } in messages.read() {
        let Some(mut fog) = worldspawn.and_then(|w| fogs.get_mut(w).ok()) else {
            continue;
        };
        let current = fog.target();
        let new = Fog {
            density: density.unwrap_or(current.density),
            color: color.unwrap_or(current.color),
        };
        fog.fade_to(new, time.elapsed_secs_f64(), fade);
    }
}

/// Puts the current level's fog on the cameras that draw the world.
fn apply_fog(
    mut commands: Commands,
    conn: Option<Res<Connection>>,
    fogs: Query<&MapFog>,
    cameras: Query<(Entity, Option<&DistanceFog>), WorldCameraFilter>,
    time: Res<Time>,
) {
    let fog = conn
        .as_ref()
        .and_then(|conn| conn.client_state.as_ref())
        .and_then(|state| fogs.get(state.worldspawn).ok())
        .and_then(|fog| fog.at(time.elapsed_secs_f64()).distance_fog());

    for (camera, current) in &cameras {
        match (&fog, current) {
            (Some(fog), Some(current)) if same_fog(fog, current) => {}
            (Some(fog), _) => {
                commands.entity(camera).insert(fog.clone());
            }
            (None, Some(_)) => {
                commands.entity(camera).remove::<DistanceFog>();
            }
            (None, None) => {}
        }
    }
}

/// Whether two fogs made by [`Fog::distance_fog`] are the same, to avoid needless updates.
fn same_fog(a: &DistanceFog, b: &DistanceFog) -> bool {
    use FogFalloff::ExponentialSquared as Exp2;
    match (&a.falloff, &b.falloff) {
        (Exp2 { density: a_density }, Exp2 { density: b_density }) => {
            a.color == b.color && a_density == b_density
        }
        _ => false,
    }
}

#[derive(Parser, Debug, PartialEq)]
#[command(
    name = "fog",
    about = "Set the fog: `fog <density>`, `fog <density> <fade time>`, `fog <r> <g> <b>`, \
             `fog <density> <r> <g> <b>` or `fog <density> <r> <g> <b> <fade time>`"
)]
struct FogCmd {
    #[arg(allow_negative_numbers = true)]
    values: Vec<f32>,
}

impl FogCmd {
    /// The change this makes, or `None` to print the current fog. Like `Fog_FogCommand_f`.
    fn set_fog(&self) -> Result<Option<SetFog>, &'static str> {
        let fog = match self.values[..] {
            [] => return Ok(None),
            [density] => SetFog { density: Some(density), ..default() },
            [density, time] => SetFog { density: Some(density), time, ..default() },
            [r, g, b] => SetFog { color: Some(Vec3::new(r, g, b)), ..default() },
            [density, r, g, b] => {
                SetFog { density: Some(density), color: Some(Vec3::new(r, g, b)), time: 0. }
            }
            [density, r, g, b, time] => {
                SetFog { density: Some(density), color: Some(Vec3::new(r, g, b)), time }
            }
            _ => return Err("usage: fog [density] [r g b] [time]"),
        };
        Ok(Some(fog))
    }
}

pub fn register_commands(client: &mut EntityWorldMut) {
    client.command(
        |In((_, cmd)): In<(Entity, FogCmd)>,
         mut set_fog: MessageWriter<SetFog>,
         conn: Option<Res<Connection>>,
         fogs: Query<&MapFog>| {
            match cmd.set_fog() {
                Ok(Some(fog)) => {
                    set_fog.write(fog);
                    ExecResult::default()
                }
                Ok(None) => {
                    let fog = conn
                        .as_ref()
                        .and_then(|conn| conn.client_state.as_ref())
                        .and_then(|state| fogs.get(state.worldspawn).ok())
                        .map(MapFog::target)
                        .unwrap_or_default();
                    let Vec3 { x: r, y: g, z: b } = fog.color;
                    format!("density: {}\ncolor: {r} {g} {b}", fog.density).into()
                }
                Err(usage) => usage.into(),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<SetFog>, &'static str> {
        FogCmd::try_parse_from(std::iter::once("fog").chain(args.iter().copied()))
            .unwrap()
            .set_fog()
    }

    #[test]
    fn fog_command_forms() {
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["0.1"]), Ok(Some(SetFog { density: Some(0.1), ..default() })));
        assert_eq!(
            parse(&["0.1", "2"]),
            Ok(Some(SetFog { density: Some(0.1), time: 2., ..default() }))
        );
        assert_eq!(
            parse(&["1", "0", "0.5"]),
            Ok(Some(SetFog { color: Some(Vec3::new(1., 0., 0.5)), ..default() }))
        );
        assert_eq!(
            parse(&["0.1", "1", "0", "0.5"]),
            Ok(Some(SetFog { density: Some(0.1), color: Some(Vec3::new(1., 0., 0.5)), time: 0. }))
        );
        assert_eq!(
            parse(&["0.1", "1", "0", "0.5", "3"]),
            Ok(Some(SetFog { density: Some(0.1), color: Some(Vec3::new(1., 0., 0.5)), time: 3. }))
        );
        assert!(parse(&["1", "2", "3", "4", "5", "6"]).is_err());
    }

    #[test]
    fn parse_worldspawn_fog() {
        assert_eq!(
            Fog::parse("0.04 0.3 0.2 0.3"),
            Some(Fog { density: 0.04, color: Vec3::new(0.3, 0.2, 0.3) })
        );
        assert_eq!(Fog::parse("0.1"), Some(Fog { density: 0.1, color: DEFAULT_COLOR }));
        assert_eq!(Fog::parse("nonsense"), None);
    }

    #[test]
    fn fades_between_fogs() {
        let mut fog = MapFog::new(Fog { density: 0., color: Vec3::ZERO });
        fog.fade_to(Fog { density: 1., color: Vec3::ONE }, 10., 2.);
        assert_eq!(fog.at(10.), Fog { density: 0., color: Vec3::ZERO });
        assert_eq!(fog.at(11.), Fog { density: 0.5, color: Vec3::splat(0.5) });
        assert_eq!(fog.at(20.), Fog { density: 1., color: Vec3::ONE });

        // Fading again mid-fade starts from where it got to.
        fog.fade_to(Fog { density: 0., color: Vec3::ZERO }, 11., 0.);
        assert_eq!(fog.at(11.), Fog { density: 0., color: Vec3::ZERO });
    }

    #[test]
    fn no_fog_without_density() {
        assert!(Fog::default().distance_fog().is_none());
        let fog = Fog { density: 0.64, color: Vec3::ONE }.distance_fog().unwrap();
        let FogFalloff::ExponentialSquared { density } = fog.falloff else { panic!() };
        assert!((density - 0.01 * QUAKE_UNITS_PER_METRE).abs() < 1e-6);
    }
}
