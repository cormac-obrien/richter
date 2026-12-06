//! Full CSQC's 3D scene: the view that CSQC sets up with `clearscene` and `setproperty`, which
//! [`apply_csqc_scene`] applies to the world camera once CSQC has called `renderscene`.
//!
//! The view's properties follow FTEQW's `r_refdef`, and its camera is a Bevy camera transform and
//! projection ([`CsqcView::camera_transform`] and [`CsqcView::projection`]), which
//! [`CsqcView::project`] and [`CsqcView::unproject`] use to convert between the world and the
//! screen.

use bevy::{
    camera::{ScalingMode, Viewport},
    prelude::*,
    window::PrimaryWindow,
};
use bevy_seedling::spatial::SpatialListener3D;
use seismon_utils::{QAngles, write_if_neq};

use super::{Csqc, CsqcMode};
use crate::{
    client::{
        Connection,
        state::ViewModel,
        systems::frame::ViewFor,
        ui::UI_SCALE,
        view::{RefDef, ViewBase},
    },
    server::math::{AngleVectors, angle_vectors},
};

/// The view properties of `setproperty` and `getproperty` (FTEQW's `VF_*`).
pub mod vf {
    pub const MIN: i32 = 1;
    pub const MIN_X: i32 = 2;
    pub const MIN_Y: i32 = 3;
    pub const SIZE: i32 = 4;
    pub const SIZE_X: i32 = 5;
    pub const SIZE_Y: i32 = 6;
    pub const VIEWPORT: i32 = 7;
    pub const FOV: i32 = 8;
    pub const FOV_X: i32 = 9;
    pub const FOV_Y: i32 = 10;
    pub const ORIGIN: i32 = 11;
    pub const ORIGIN_X: i32 = 12;
    pub const ORIGIN_Y: i32 = 13;
    pub const ORIGIN_Z: i32 = 14;
    pub const ANGLES: i32 = 15;
    pub const ANGLES_X: i32 = 16;
    pub const ANGLES_Y: i32 = 17;
    pub const ANGLES_Z: i32 = 18;
    pub const DRAWWORLD: i32 = 19;
    pub const ENGINESBAR: i32 = 20;
    pub const DRAWCROSSHAIR: i32 = 21;
    pub const MINDIST: i32 = 23;
    pub const MAXDIST: i32 = 24;
    pub const CL_VIEWANGLES_V: i32 = 33;
    pub const CL_VIEWANGLES_X: i32 = 34;
    pub const CL_VIEWANGLES_Y: i32 = 35;
    pub const CL_VIEWANGLES_Z: i32 = 36;
    pub const PERSPECTIVE: i32 = 200;
    pub const ACTIVESEAT: i32 = 202;
    pub const AFOV: i32 = 203;
    pub const SCREENVSIZE: i32 = 204;
    pub const SCREENPSIZE: i32 = 205;
    pub const VIEWENTITY: i32 = 206;
}

/// FTEQW's default near clip distance (`VF_MINDIST`).
const PROJECTION_NEAR: f32 = 4.;

/// The view that CSQC renders, like FTEQW's `r_refdef`. Positions and sizes on the screen are in
/// virtual (Quake) pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct CsqcView {
    pub origin: Vec3,
    /// Quake `[pitch, yaw, roll]` angles in degrees.
    pub angles: Vec3,
    /// The horizontal and vertical fields of view in degrees. If either is 0, both are worked out
    /// from [`Self::afov`] (see [`Self::fov`]).
    pub fov: Vec2,
    /// `VF_AFOV`: the horizontal field of view to use if [`Self::fov`] isn't set, or 0 for the
    /// `fov` cvar.
    pub afov: f32,
    /// The `fov` cvar, when the view was reset.
    pub default_fov: f32,
    /// The top left of the view on the screen.
    pub min: Vec2,
    /// The size of the view on the screen.
    pub size: Vec2,
    pub min_dist: f32,
    /// The far clip distance, or 0 for none.
    pub max_dist: f32,
    /// `VF_DRAWWORLD`.
    pub draw_world: bool,
    /// `VF_ENGINESBAR`: whether the engine should draw its status bar.
    pub draw_engine_sbar: bool,
    /// `VF_DRAWCROSSHAIR`.
    pub draw_crosshair: bool,
    /// The size of a virtual pixel in UI (logical) pixels: the status bar's scale (see
    /// [`ui_scale`]). CSQC can't change this.
    pub ui_scale: f32,
    /// `VF_PERSPECTIVE`: a perspective projection, or an orthographic one whose size is the field
    /// of view.
    pub perspective: bool,
}

impl Default for CsqcView {
    fn default() -> Self {
        Self {
            origin: Vec3::ZERO,
            angles: Vec3::ZERO,
            fov: Vec2::ZERO,
            afov: 0.,
            default_fov: 90.,
            min: Vec2::ZERO,
            size: Vec2::new(320., 200.),
            min_dist: PROJECTION_NEAR,
            max_dist: 0.,
            draw_world: true,
            // CSQC draws its own status bar, and the engine only draws the crosshair if CSQC asks
            // it to.
            draw_engine_sbar: false,
            draw_crosshair: false,
            ui_scale: UI_SCALE,
            perspective: true,
        }
    }
}

impl CsqcView {
    /// The horizontal and vertical fields of view in degrees. If they haven't both been set, the
    /// horizontal one is [`Self::afov`] (or the `fov` cvar), and the vertical one is worked out
    /// from the view's aspect ratio, like FTEQW's `V_ApplyAFov`.
    pub fn fov(&self) -> Vec2 {
        if self.fov.x != 0. && self.fov.y != 0. {
            return self.fov;
        }
        let fov_x = if self.afov != 0. { self.afov } else { self.default_fov }.clamp(0.001, 170.);
        let aspect = if self.size.y > 0. { self.size.x / self.size.y } else { 1. };
        let fov_y = crate::common::math::fov_x_to_fov_y(fov_x.to_radians(), aspect)
            .map_or(fov_x, f32::to_degrees);
        Vec2::new(fov_x, fov_y)
    }

    /// The camera's transform in the world: at [`Self::origin`], looking along [`Self::angles`]
    /// (Bevy cameras look down their -z axis, with y up).
    pub fn camera_transform(&self) -> Transform {
        let AngleVectors { forward, up, .. } = angle_vectors(self.angles);
        Transform::from_translation(self.origin).looking_to(forward, up)
    }

    /// The camera's projection, for a viewport of [`Self::size`]. An orthographic view (not
    /// `VF_PERSPECTIVE`) shows an area of the size of the field of view.
    pub fn projection(&self) -> Projection {
        let fov = self.fov();
        let mut projection = if self.perspective {
            Projection::Perspective(PerspectiveProjection { fov: fov.y.to_radians(), ..default() })
        } else {
            Projection::Orthographic(OrthographicProjection {
                scaling_mode: ScalingMode::Fixed { width: fov.x, height: fov.y },
                near: self.min_dist,
                far: if self.max_dist >= 1. { self.max_dist } else { 9999. },
                ..OrthographicProjection::default_3d()
            })
        };
        projection.update(self.size.x.max(1.), self.size.y.max(1.));
        projection
    }

    /// `project`: the screen position (in virtual pixels) of the world position `point`.
    ///
    /// z is the point's depth, as FTEQW's QuakeC expects: 0 at the near plane, rising towards 1
    /// at infinity (or the far plane, for orthographic views), and negative behind the view. It's
    /// worked out from the projection's depth (which Bevy reverses, so 1 is the near plane).
    pub fn project(&self, point: Vec3) -> Vec3 {
        let view_point = self.camera_transform().compute_affine().inverse().transform_point3(point);
        let ndc = self.projection().get_clip_from_view().project_point3(view_point);
        let mut depth = 1. - ndc.z;
        // The perspective divide flips points behind the view.
        if self.perspective && view_point.z >= 0. {
            depth = -depth.abs();
        }
        Vec3::new(
            (ndc.x + 1.) / 2. * self.size.x + self.min.x,
            (1. - ndc.y) / 2. * self.size.y + self.min.y,
            depth,
        )
    }

    /// `unproject`: the world position at the screen position `point` (in virtual pixels) and
    /// the depth `point.z`, as returned by [`Self::project`]: 0 is the near plane, and 1 is as
    /// far away as possible. This inverts [`Self::project`] for points in front of the view.
    pub fn unproject(&self, point: Vec3) -> Vec3 {
        /// The smallest device depth, so that depth 1 isn't infinitely far away.
        const MIN_NDC_DEPTH: f32 = 1e-7;

        let ndc = Vec3::new(
            (point.x - self.min.x) / self.size.x * 2. - 1.,
            1. - (point.y - self.min.y) / self.size.y * 2.,
            (1. - point.z).max(MIN_NDC_DEPTH),
        );
        let view_point = self.projection().get_clip_from_view().inverse().project_point3(ndc);
        self.camera_transform().transform_point(view_point)
    }
}

/// The 3D scene that CSQC has set up this frame, for full CSQC.
#[derive(Resource, Debug, Default)]
pub struct CsqcScene {
    pub view: CsqcView,
    /// Whether `renderscene` was called this frame. If it isn't, the world isn't drawn, so CSQC
    /// that doesn't do anything renders nothing.
    pub rendered_this_frame: bool,
    /// The entities that `addentity` and `addentities` added.
    pub entities: Vec<super::render::SceneEntity>,
    /// Whether `addentities` added the engine's entities (`MASK_ENGINE`).
    pub engine_entities: bool,
    /// Whether `addentities` added the engine's view model (`MASK_VIEWMODEL`).
    pub view_model: bool,
    /// Where `SetListener` put the listener this frame, instead of the camera.
    pub listener: Option<super::builtins::sound::CsqcListener>,
}

impl CsqcScene {
    /// Resets the scene to `view` and no entities, as `clearscene` does (and as it is before CSQC
    /// is called each frame).
    pub fn clear(&mut self, view: CsqcView) {
        // The listener isn't part of the scene.
        *self = Self {
            view,
            rendered_this_frame: self.rendered_this_frame,
            listener: self.listener,
            ..default()
        };
    }

    /// Resets the scene before CSQC is called each frame.
    pub fn reset(&mut self, view: CsqcView) {
        *self = Self { view, ..default() };
    }
}

/// The size of a virtual (Quake) pixel, as CSQC draws in, in UI (logical) pixels. Like
/// QuakeSpasm-Spiked, this is the status bar's scale (`scr_logical_sbarscale`, which is
/// `scr_sbarscale` in logical pixels), so CSQC's status bar is scaled like the engine's.
pub fn ui_scale(world: &mut World) -> f32 {
    let logical_scale = super::client_registry(world)
        .and_then(|r| r.read_cvar::<f32>("scr_logical_sbarscale").ok())
        .unwrap_or(UI_SCALE);
    match primary_window(world) {
        Some(window) => crate::client::ui::sbar_scale(logical_scale, &window),
        None => logical_scale,
    }
}

/// The size of the screen in virtual (Quake) pixels, as passed to CSQC.
pub fn virtual_screen_size(world: &mut World) -> Vec2 {
    let scale = ui_scale(world);
    primary_window(world).map(|window| window.size() / scale).unwrap_or(Vec2::new(320., 200.))
}

/// The size of the screen in physical pixels.
pub fn physical_screen_size(world: &mut World) -> Vec2 {
    primary_window(world).map(|window| window.physical_size().as_vec2()).unwrap_or(Vec2::ZERO)
}

fn primary_window(world: &mut World) -> Option<Window> {
    world.query_filtered::<&Window, With<PrimaryWindow>>().iter(world).next().cloned()
}

/// The entity that the client views the world from (set by the server with `SetView`).
fn view_entity(world: &World) -> Option<Entity> {
    let state = world.get_resource::<Connection>()?.client_state()?;
    state.view.and_then(|id| state.server_entity_to_client_entity.get(&id)).copied()
}

/// The engine's view this frame (its [`RefDef`], including view bob, roll and kick), with the
/// whole screen and the `fov` cvar. This is what `clearscene` resets the view to, as in FTEQW.
pub fn default_view(world: &mut World) -> CsqcView {
    let size = virtual_screen_size(world);
    let default_fov =
        super::client_registry(world).and_then(|r| r.read_cvar::<f32>("fov").ok()).unwrap_or(90.);

    let refdef = view_entity(world).and_then(|view| world.get::<RefDef>(view)).copied();
    let RefDef { origin, angles } = refdef.unwrap_or_else(|| {
        // Before the engine has worked out the view, look where the player is looking.
        let angles = world
            .get_resource::<Connection>()
            .and_then(Connection::client_state)
            .map(|state| state.look_angles)
            .unwrap_or_default();
        RefDef { origin: Vec3::ZERO, angles }
    });

    let ui_scale = ui_scale(world);
    CsqcView {
        origin,
        angles: Vec3::from(angles.to_array()),
        default_fov,
        size,
        ui_scale,
        ..default()
    }
}

/// A world camera that has been turned off because full CSQC didn't render the scene.
#[derive(Component, Debug)]
pub struct CsqcDisabledCamera;

/// A world camera that is showing CSQC's view, with the projection it had before, to put back
/// when CSQC stops.
#[derive(Component, Debug)]
pub struct CsqcViewCamera(pub Projection);

/// The engine's world cameras, which show CSQC's view.
type WorldCameras<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static mut Camera, &'static mut Projection, &'static ViewFor),
    (With<Camera3d>, With<ViewBase>),
>;

/// Applies [`CsqcScene`] to the world cameras for full CSQC: the world is only drawn if CSQC
/// called `renderscene`, from the view that it set up. The view replaces the engine's [`RefDef`],
/// which positions the cameras (see [`apply_refdef`](crate::client::view::apply_refdef)).
#[expect(clippy::too_many_arguments)]
pub fn apply_csqc_scene(
    mut commands: Commands,
    csqc: Option<Res<Csqc>>,
    scene: Res<CsqcScene>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut cameras: WorldCameras,
    mut refdefs: Query<&mut RefDef>,
    disabled: Query<Entity, With<CsqcDisabledCamera>>,
    controlled: Query<(Entity, &CsqcViewCamera)>,
) {
    let full = csqc.is_some_and(|csqc| csqc.mode == CsqcMode::Full);
    if !full {
        // Turn the cameras back on once CSQC stops drawing the scene. Their transforms are reset
        // by the engine's view each frame.
        for entity in &disabled {
            if let Ok((_, mut camera, ..)) = cameras.get_mut(entity) {
                camera.is_active = true;
            }
            commands.entity(entity).remove::<CsqcDisabledCamera>();
        }
        for (entity, CsqcViewCamera(old_projection)) in &controlled {
            if let Ok((_, mut camera, mut projection, _)) = cameras.get_mut(entity) {
                camera.viewport = None;
                *projection = old_projection.clone();
            }
            commands.entity(entity).remove::<CsqcViewCamera>();
        }
        return;
    }

    let view = &scene.view;
    let active = scene.rendered_this_frame && view.draw_world;
    let viewport = windows.single().ok().and_then(|window| viewport(view, window));
    let refdef = RefDef { origin: view.origin, angles: QAngles::from(view.angles.to_array()) };
    for (entity, mut camera, mut projection, ViewFor(view_entity)) in &mut cameras {
        if camera.is_active != active {
            camera.is_active = active;
        }
        if !active {
            commands.entity(entity).insert(CsqcDisabledCamera);
            continue;
        }
        if !controlled.contains(entity) {
            commands.entity(entity).insert(CsqcViewCamera(projection.clone()));
        }

        if let Ok(mut view_refdef) = refdefs.get_mut(*view_entity) {
            write_if_neq!(*view_refdef, refdef);
        }

        let rect = |viewport: &Option<Viewport>| {
            viewport.as_ref().map(|v| (v.physical_position, v.physical_size))
        };
        if rect(&camera.viewport) != rect(&viewport) {
            camera.viewport = viewport.clone();
        }
        *projection = view.projection();
    }
}

/// The camera viewport for `view`'s rectangle on the screen, or `None` if it's the whole screen.
fn viewport(view: &CsqcView, window: &Window) -> Option<Viewport> {
    let screen = window.physical_size();
    let scale = view.ui_scale * window.scale_factor();
    let min = (view.min * scale).round().as_uvec2().min(screen);
    let size = (view.size * scale).round().as_uvec2().min(screen - min).max(UVec2::ONE);
    (min != UVec2::ZERO || size != screen).then(|| Viewport {
        physical_position: min,
        physical_size: size,
        ..default()
    })
}

/// The listener entity for `SetListener`.
#[derive(Component, Debug)]
pub struct CsqcListenerEntity;

/// A world camera whose [`SpatialListener3D`] was moved to the [`CsqcListenerEntity`].
#[derive(Component, Debug)]
pub struct CsqcMovedListener;

/// Moves the listener to where CSQC put it with `SetListener` this frame, or back to the world
/// camera if it didn't.
pub fn apply_csqc_listener(
    mut commands: Commands,
    scene: Res<CsqcScene>,
    mut listeners: Query<&mut Transform, With<CsqcListenerEntity>>,
    listener_entities: Query<Entity, With<CsqcListenerEntity>>,
    cameras: Query<Entity, (With<SpatialListener3D>, Without<CsqcListenerEntity>)>,
    moved: Query<Entity, With<CsqcMovedListener>>,
) {
    let Some(listener) = scene.listener else {
        for entity in &listener_entities {
            commands.entity(entity).despawn();
        }
        for camera in &moved {
            commands.entity(camera).remove::<CsqcMovedListener>().insert(SpatialListener3D);
        }
        return;
    };

    let transform =
        Transform::from_translation(listener.origin).looking_to(listener.forward, listener.up);
    for camera in &cameras {
        commands.entity(camera).remove::<SpatialListener3D>().insert(CsqcMovedListener);
    }
    match listeners.single_mut() {
        Ok(mut old) => {
            if *old != transform {
                *old = transform;
            }
        }
        Err(_) => {
            commands.spawn((
                Name::new("CSQC listener"),
                CsqcListenerEntity,
                SpatialListener3D,
                transform,
            ));
        }
    }
}

/// Hides the view model while full CSQC is drawing the view, unless it added it
/// (`addentities(MASK_VIEWMODEL)`).
pub fn hide_view_model(
    scene: Res<CsqcScene>,
    mut view_models: Query<&mut Visibility, With<ViewModel>>,
) {
    if scene.view_model {
        return;
    }
    for mut visibility in &mut view_models {
        if *visibility != Visibility::Hidden {
            *visibility = Visibility::Hidden;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> CsqcView {
        CsqcView {
            origin: Vec3::new(10., 20., 30.),
            angles: Vec3::new(0., 90., 0.),
            fov: Vec2::new(90., 90.),
            size: Vec2::new(640., 480.),
            ..default()
        }
    }

    #[test]
    fn project_centres_points_in_front() {
        // Square, so that both fields of view are 90 degrees.
        let view = CsqcView { size: Vec2::new(480., 480.), ..view() };
        // Yaw 90 looks along +y.
        let centre = view.project(Vec3::new(10., 120., 30.));
        assert!((centre.truncate() - Vec2::new(240., 240.)).length() < 1e-3, "{centre}");
        assert!(centre.z > 0.);

        // +x is to the right, and +z is up (which is towards the top of the screen).
        let right = view.project(Vec3::new(110., 120., 30.));
        assert!((right.x - 480.).abs() < 1e-3, "{right}");
        let up = view.project(Vec3::new(10., 120., 130.));
        assert!(up.y.abs() < 1e-3, "{up}");

        // In front of the view, the depth is between 0 and 1, and further points are deeper.
        assert!(centre.z > 0. && centre.z < 1., "{centre}");
        assert!(view.project(Vec3::new(10., 1020., 30.)).z > centre.z);
        // Behind the view, it's negative.
        assert!(view.project(Vec3::new(10., -80., 30.)).z < 0.);
    }

    /// The near plane distance of a perspective [`CsqcView::projection`].
    fn near(view: &CsqcView) -> f32 {
        match view.projection() {
            Projection::Perspective(perspective) => perspective.near,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unproject_depth_goes_from_near_plane_to_far_away() {
        let view = CsqcView { min: Vec2::new(16., 8.), ..view() };
        let point = Vec3::new(40., 300., 0.);
        let near_point = view.unproject(point);
        let far_point = view.unproject(point.with_z(1.));
        // Depth 0 is the near plane, and depth 1 is far enough for a trace across any map. The
        // view looks along +y.
        assert!(((near_point - view.origin).y - near(&view)).abs() < 1e-4, "{near_point}");
        assert!((far_point - view.origin).y > 100_000., "{far_point}");
        // Both are on the ray through the screen position.
        for world in [near_point, far_point, view.unproject(point.with_z(0.5))] {
            let projected = view.project(world);
            assert!((projected.truncate() - point.truncate()).length() < 0.1, "{projected}");
        }
    }

    #[test]
    fn unproject_inverts_project() {
        let view = CsqcView { min: Vec2::new(16., 8.), ..view() };
        let world = Vec3::new(-30., 250., 60.);
        let projected = view.project(world);
        assert!(projected.z > 0. && projected.z < 1., "{projected}");
        // Depth is close to 1 for most of the world, so it loses some precision.
        let unprojected = view.unproject(projected);
        assert!((unprojected - world).length() < 0.05, "{unprojected}");

        // The same for orthographic views, where depth is linear.
        let ortho = CsqcView { perspective: false, fov: Vec2::new(200., 100.), ..view };
        let unprojected = ortho.unproject(ortho.project(world));
        assert!((unprojected - world).length() < 1e-2, "{unprojected}");
    }

    #[test]
    fn fov_y_comes_from_aspect() {
        let view = CsqcView { fov: Vec2::ZERO, default_fov: 90., ..view() };
        let fov = view.fov();
        assert_eq!(fov.x, 90.);
        let expected = 2. * ((45f32.to_radians()).tan() * 480. / 640.).atan();
        assert!((fov.y - expected.to_degrees()).abs() < 1e-3, "{fov}");
        assert_eq!(CsqcView { afov: 100., ..view }.fov().x, 100.);
    }

    #[test]
    fn orthographic_projection_uses_fov_as_size() {
        let view = CsqcView { perspective: false, fov: Vec2::new(200., 100.), ..view() };
        let edge = view.project(Vec3::new(110., 120., 30.));
        assert!((edge.x - 640.).abs() < 1e-3, "{edge}");
    }
}
