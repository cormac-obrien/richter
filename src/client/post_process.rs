//! Screen colour shifts (`cl.cshifts` in vanilla `view.c`): damage and item flashes, powerups,
//! liquids and `v_cshift`.
//!
//! Each cause has its own [`ColorShift`] layer on the view entity. The layers are composited like
//! `V_CalcBlend` and drawn over the output of the view entity's cameras (see [`ViewEntities`]) with
//! a [`FullscreenMaterial`]. The UI is drawn afterwards, so it isn't tinted.

use std::{fmt, marker::PhantomData};

use bevy::{
    asset::{AssetPath, Assets, embedded_asset, embedded_path},
    color::Srgba,
    core_pipeline::{
        Core3dSystems,
        fullscreen_material::{FullscreenMaterial, FullscreenMaterialPlugin},
        tonemapping::tonemapping,
    },
    ecs::{schedule::ScheduleConfigs, system::BoxedSystem},
    prelude::*,
    render::{RenderApp, extract_component::ExtractComponent, render_resource::ShaderType},
    shader::ShaderRef,
};
use bevy_mod_commands::{CvarCache, Registry};
use seismon_bsp::bsp::Bsp;
use seismon_utils::write_if_neq;
use serde::Deserialize;

use crate::{
    client::{
        ClientRoot,
        hud::HudIntermission,
        screenshot::{ScreenshotCamera, ScreenshotOverlayOf},
        state::{PlayerState, Worldspawn},
        systems::frame::ViewEntities,
        view::{self, BobVars, ViewEffects},
    },
    common::{
        net::ItemFlags,
        world::hull::{BrushModel, BspLeafContents},
    },
};

#[derive(Default, Debug)]
#[non_exhaustive]
pub struct ColorShiftPlugin {}

impl Plugin for ColorShiftPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "color-shift.wesl");

        app.add_plugins(FullscreenMaterialPlugin::<ComputedColorShift>::default()).add_systems(
            PostUpdate,
            (
                update_powerup_shifts,
                decay_empty_contents_shift,
                build_contents_hulls,
                // The eye position depends on the view effects.
                update_contents_shifts.after(view::apply_view_effects),
                decay_shifts::<Damage>,
                decay_shifts::<Bonus>,
                apply_color_shifts,
            )
                .chain(),
        );
    }
}

/// The shift for the contents of the leaf that the eye is in.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Contents {}

/// The flash when taking damage.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Damage {}

/// The flash from `bf`, e.g. when picking up an item.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Bonus {}

/// The tint while a powerup is active.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Powerup {}

/// One layer of colour shift. `M` is the cause of the shift.
#[derive(Component)]
pub struct ColorShift<M> {
    /// The color to shift towards.
    pub color: Srgba,
    /// The ratio of existing color to shifted color, from 0 (no change) to 1.
    pub amount: f32,
    /// The amount that `amount` will decay per second.
    pub decay: f32,
    _phantom: PhantomData<fn() -> M>,
}

impl<M> ColorShift<M> {
    /// A shift in vanilla's units: color channels and `percent` are all out of 255.
    pub fn new([r, g, b]: [u8; 3], percent: f32) -> Self {
        Self {
            color: Srgba::rgb_u8(r, g, b),
            amount: percent / 255.,
            decay: 0.,
            _phantom: PhantomData,
        }
    }

    /// Sets the decay, in the same units as `percent` in [`ColorShift::new`], per second.
    pub fn with_decay(self, percent_per_sec: f32) -> Self {
        Self { decay: percent_per_sec / 255., ..self }
    }

    fn decayed_amount(&self, dt: f32) -> f32 {
        (self.amount - self.decay * dt).max(0.)
    }
}

// These are implemented by hand so that they don't require anything of `M`.
impl<M> Default for ColorShift<M> {
    fn default() -> Self {
        Self::new([0; 3], 0.)
    }
}

impl<M> Clone for ColorShift<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for ColorShift<M> {}

impl<M> PartialEq for ColorShift<M> {
    fn eq(&self, other: &Self) -> bool {
        self.color == other.color && self.amount == other.amount && self.decay == other.decay
    }
}

impl<M> fmt::Debug for ColorShift<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColorShift")
            .field("color", &self.color)
            .field("amount", &self.amount)
            .field("decay", &self.decay)
            .finish()
    }
}

/// The contents shift used while the eye isn't in a liquid (vanilla's `cshift_empty`), set by
/// `v_cshift`. Lives on the client entity, so it persists across levels.
#[derive(Component, Default, Debug, Clone, Copy, PartialEq)]
pub struct EmptyContentsShift(pub ColorShift<Contents>);

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct ColorShiftVars {
    /// Scales every colour shift, as a percentage.
    pub gl_cshiftpercent: f32,
}

/// The world model of a level, used to find the contents at the eye. Lives on the worldspawn
/// entity. `None` if the BSP's collision data couldn't be built.
#[derive(Component)]
struct ContentsHull(Option<BrushModel>);

/// The composite of all of the layers, on the camera that draws it.
#[derive(Component, ExtractComponent, Default, Clone, Copy, PartialEq, ShaderType, Debug)]
#[extract_app(RenderApp)]
struct ComputedColorShift {
    /// sRGB color, with the strength of the shift in the alpha channel.
    color: Vec4,
}

impl FullscreenMaterial for ComputedColorShift {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("color-shift.wesl")).with_source("embedded"),
        )
    }

    fn schedule_configs(system: ScheduleConfigs<BoxedSystem>) -> ScheduleConfigs<BoxedSystem> {
        // Run after tonemapping (the default is before), but still within post-processing so it
        // happens before upscaling and the UI.
        system.in_set(Core3dSystems::PostProcess).after(tonemapping)
    }
}

/// The powerup tint for the held items. Only one applies at a time.
fn powerup_shift(items: ItemFlags) -> ColorShift<Powerup> {
    if items.contains(ItemFlags::QUAD) {
        ColorShift::new([0, 0, 255], 30.)
    } else if items.contains(ItemFlags::SUIT) {
        ColorShift::new([0, 255, 0], 20.)
    } else if items.contains(ItemFlags::INVISIBILITY) {
        ColorShift::new([100, 100, 100], 100.)
    } else if items.contains(ItemFlags::INVULNERABILITY) {
        ColorShift::new([255, 255, 0], 30.)
    } else {
        ColorShift::default()
    }
}

/// Port of `V_SetContentsColor`.
fn contents_shift(contents: BspLeafContents, empty: ColorShift<Contents>) -> ColorShift<Contents> {
    use BspLeafContents as C;

    match contents {
        C::Empty | C::Solid | C::Sky => empty,
        C::Lava => ColorShift::new([255, 80, 0], 150.),
        C::Slime => ColorShift::new([0, 25, 5], 150.),
        C::Water
        | C::Current0
        | C::Current90
        | C::Current180
        | C::Current270
        | C::CurrentUp
        | C::CurrentDown => ColorShift::new([130, 80, 50], 128.),
    }
}

/// Port of `V_CalcBlend`: composites `layers` of `(color, amount)` in order, returning the color
/// with the total amount in the alpha channel. `percent` is `gl_cshiftpercent`.
fn blend_shifts(layers: impl IntoIterator<Item = (Srgba, f32)>, percent: f32) -> Vec4 {
    let mut rgb = Vec3::ZERO;
    let mut alpha = 0.;

    for (color, amount) in layers {
        let amount = (amount * percent / 100.).clamp(0., 1.);
        if amount <= 0. {
            continue;
        }

        alpha += amount * (1. - alpha);
        rgb = rgb.lerp(Vec3::new(color.red, color.green, color.blue), amount / alpha);
    }

    rgb.extend(alpha)
}

type PowerupChanged = Or<(Changed<PlayerState>, Added<ColorShift<Powerup>>)>;

fn update_powerup_shifts(
    mut players: Query<(&PlayerState, &mut ColorShift<Powerup>), PowerupChanged>,
) {
    for (player, mut shift) in &mut players {
        let new = powerup_shift(player.items);
        write_if_neq!(*shift, new);
    }
}

fn decay_empty_contents_shift(
    time: Res<Time<Virtual>>,
    mut shifts: Query<&mut EmptyContentsShift>,
) {
    for mut shift in &mut shifts {
        let amount = shift.0.decayed_amount(time.delta_secs());
        write_if_neq!(shift.0.amount, amount);
    }
}

fn decay_shifts<M: Send + Sync + 'static>(
    time: Res<Time<Virtual>>,
    mut shifts: Query<&mut ColorShift<M>>,
) {
    for mut shift in &mut shifts {
        let amount = shift.decayed_amount(time.delta_secs());
        write_if_neq!(shift.amount, amount);
    }
}

fn build_contents_hulls(
    mut commands: Commands,
    worldspawns: Query<(Entity, &Worldspawn), Without<ContentsHull>>,
    bsps: Res<Assets<Bsp>>,
) {
    for (entity, worldspawn) in &worldspawns {
        let Some(bsp) = bsps.get(&worldspawn.bsp) else {
            continue;
        };

        let world_model = match BrushModel::from_bsp_data(&bsp.data) {
            Ok(models) => models.into_iter().next(),
            Err(e) => {
                warn!("Liquids won't tint the screen, couldn't build the world's hull: {e}");
                None
            }
        };

        commands.entity(entity).try_insert(ContentsHull(world_model));
    }
}

fn update_contents_shifts(
    time: Res<Time<Virtual>>,
    client: Single<(&Registry, &CvarCache<BobVars>, &EmptyContentsShift), With<ClientRoot>>,
    intermission: Res<HudIntermission>,
    hulls: Query<&ContentsHull>,
    mut views: Query<(&Transform, &ViewEffects, &ChildOf, &mut ColorShift<Contents>)>,
) {
    let (registry, bob_vars, empty) = *client;
    let bob_vars = match bob_vars.read(registry) {
        Ok(vars) => vars,
        Err(e) => {
            error!("Could not read bob cvars: {e}");
            return;
        }
    };

    for (transform, effects, child_of, mut shift) in &mut views {
        // In intermission the view is exactly at the view entity's origin.
        let eye_offset = if intermission.0.is_some() {
            Vec3::ZERO
        } else {
            view::eye_offset(
                effects.view_height,
                view::bob(time.elapsed(), effects.velocity, bob_vars),
            )
        };

        // Without a hull the eye is treated as being in air, so that `v_cshift` still works.
        let contents = hulls
            .get(child_of.parent())
            .ok()
            .and_then(|hull| hull.0.as_ref())
            .and_then(|model| {
                model.hull(0).ok()?.contents_at_point(transform.translation + eye_offset).ok()
            })
            .unwrap_or(BspLeafContents::Empty);

        let new = contents_shift(contents, empty.0);
        write_if_neq!(*shift, new);
    }
}

/// All of the layers on a view entity, in the order that they're composited.
type Layers = (
    &'static ColorShift<Contents>,
    &'static ColorShift<Damage>,
    &'static ColorShift<Bonus>,
    &'static ColorShift<Powerup>,
);

/// A camera that colour shifts can be drawn over, and whether it is a screenshot camera.
type ShiftedCamera = (
    &'static Camera,
    Option<&'static ComputedColorShift>,
    Has<ScreenshotCamera>,
    Has<ScreenshotOverlayOf>,
);

/// Composites the layers of each view entity onto its cameras.
fn apply_color_shifts(
    mut commands: Commands,
    client: Single<(&Registry, &CvarCache<ColorShiftVars>), With<ClientRoot>>,
    views: Query<(Layers, &ViewEntities)>,
    cameras: Query<ShiftedCamera>,
) {
    let (registry, vars) = *client;
    let percent = match vars.read(registry) {
        Ok(vars) => vars.gl_cshiftpercent,
        Err(e) => {
            error!("Could not read colour shift cvars: {e}");
            return;
        }
    };

    for ((contents, damage, bonus, powerup), view_entities) in &views {
        let color = blend_shifts(
            [
                (contents.color, contents.amount),
                (damage.color, damage.amount),
                (bonus.color, bonus.amount),
                (powerup.color, powerup.amount),
            ],
            percent,
        );
        // Without the component the pass doesn't run at all.
        let new = (color.w > 0.).then_some(ComputedColorShift { color });

        // Cameras with the same target share their intermediate texture, so the last camera already
        // has what the earlier ones drew. Tinting more than one of them would tint that twice. The
        // screenshot cameras have their own target, so they get their own tint.
        let last_camera = |screenshot: bool| {
            view_entities
                .iter()
                .filter_map(|entity| {
                    let (camera, _, world, overlay) = cameras.get(entity).ok()?;
                    ((world || overlay) == screenshot).then_some((camera.order, entity))
                })
                .max_by_key(|(order, _)| *order)
                .map(|(_, entity)| entity)
        };
        let last_cameras = [last_camera(false), last_camera(true)];

        for view_entity in view_entities.iter() {
            let Ok((_, current, ..)) = cameras.get(view_entity) else {
                continue;
            };
            let new = new.filter(|_| last_cameras.contains(&Some(view_entity)));

            if current.copied() == new {
                continue;
            }

            match new {
                Some(new) => commands.entity(view_entity).try_insert(new),
                None => commands.entity(view_entity).try_remove::<ComputedColorShift>(),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Srgba = Srgba::rgb(1., 0., 0.);
    const BLUE: Srgba = Srgba::rgb(0., 0., 1.);

    fn assert_close(a: Vec4, b: Vec4) {
        assert!(a.abs_diff_eq(b, 1e-5), "{a} != {b}");
    }

    #[test]
    fn blending_no_layers_is_transparent() {
        assert_eq!(blend_shifts([], 100.), Vec4::ZERO);
        assert_eq!(blend_shifts([(RED, 0.)], 100.), Vec4::ZERO);
    }

    #[test]
    fn blending_matches_v_calc_blend() {
        assert_close(blend_shifts([(RED, 0.25)], 100.), Vec4::new(1., 0., 0., 0.25));

        // a = 0.5 + 0.5 * 0.5 = 0.75, and blue is 0.5 / 0.75 of the color.
        assert_close(
            blend_shifts([(RED, 0.5), (BLUE, 0.5)], 100.),
            Vec4::new(1. / 3., 0., 2. / 3., 0.75),
        );
    }

    #[test]
    fn blending_is_scaled_by_cshiftpercent() {
        assert_eq!(blend_shifts([(RED, 0.5)], 0.), Vec4::ZERO);
        assert_close(blend_shifts([(RED, 0.5)], 50.), Vec4::new(1., 0., 0., 0.25));
        // Clamped to a full shift.
        assert_close(blend_shifts([(RED, 0.5)], 1000.), Vec4::new(1., 0., 0., 1.));
    }

    #[test]
    fn decay_stops_at_zero() {
        let shift = ColorShift::<Bonus>::new([215, 186, 69], 50.).with_decay(100.);
        assert!((shift.decayed_amount(0.25) - 25. / 255.).abs() < 1e-6);
        assert_eq!(shift.decayed_amount(1.), 0.);
    }

    #[test]
    fn powerups_have_a_priority() {
        let all = ItemFlags::QUAD
            | ItemFlags::SUIT
            | ItemFlags::INVISIBILITY
            | ItemFlags::INVULNERABILITY;

        assert_eq!(powerup_shift(all), ColorShift::new([0, 0, 255], 30.));
        assert_eq!(powerup_shift(all - ItemFlags::QUAD), ColorShift::new([0, 255, 0], 20.));
        assert_eq!(
            powerup_shift(ItemFlags::INVISIBILITY | ItemFlags::INVULNERABILITY),
            ColorShift::new([100, 100, 100], 100.)
        );
        assert_eq!(powerup_shift(ItemFlags::empty()).amount, 0.);
    }

    #[test]
    fn liquids_override_the_empty_shift() {
        let empty = ColorShift::new([1, 2, 3], 4.);

        assert_eq!(contents_shift(BspLeafContents::Empty, empty), empty);
        assert_eq!(contents_shift(BspLeafContents::Solid, empty), empty);
        assert_eq!(
            contents_shift(BspLeafContents::Water, empty),
            ColorShift::new([130, 80, 50], 128.)
        );
        assert_eq!(
            contents_shift(BspLeafContents::CurrentUp, empty),
            contents_shift(BspLeafContents::Water, empty)
        );
        assert_eq!(
            contents_shift(BspLeafContents::Slime, empty),
            ColorShift::new([0, 25, 5], 150.)
        );
        assert_eq!(
            contents_shift(BspLeafContents::Lava, empty),
            ColorShift::new([255, 80, 0], 150.)
        );
    }
}
