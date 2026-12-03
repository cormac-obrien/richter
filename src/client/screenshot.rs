//! Screenshots of a view, rendered offscreen so that what is drawn in them can be chosen.
//!
//! Every view has a [`ScreenshotCamera`] next to its world camera and a [`ScreenshotOverlayOf`]
//! camera next to its overlay camera (see [`make_screenshot_camera`] and
//! [`make_screenshot_overlay_camera`]). They render into the same image, and are only active while
//! they are taking a screenshot. They are used by the `screenshot` command and for save
//! screenshots (see [`crate::client::saves`]).

use std::{io::Cursor, path::PathBuf};

use bevy::{
    asset::io::AssetSourceId,
    camera::{ImageRenderTarget, RenderTarget, visibility::RenderLayers},
    prelude::*,
    render::{
        render_resource::TextureFormat,
        view::window::screenshot::{Screenshot, ScreenshotCaptured},
    },
    tasks::IoTaskPool,
    window::PrimaryWindow,
};
use bevy_mod_commands::{ExecResult, RegisterCmdExt as _};
use bevy_seedling::spatial::SpatialListener3D;
use clap::{Arg, ArgAction, Parser};

use crate::client::{
    OVERLAY_RENDER_LAYER,
    console::{AlertOutput, ConsoleTextCenterPrintUi, ConsoleUi},
    hud::HudOf,
    menu::saves::{SaveScreenMode, open_save_screen},
    saves::{self, PendingSaveScreenshot},
    systems::frame::ViewFor,
};

pub(super) fn build(app: &mut App) {
    app.init_resource::<ScreenshotRequests>()
        .add_systems(PostUpdate, (capture_screenshots, start_screenshots).chain());
}

pub(super) fn register_commands(client: &mut EntityWorldMut) {
    client.command(cmd_screenshot);
}

/// How big a screenshot is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotSize {
    /// This size, whatever the size of the window.
    Fixed(UVec2),
    /// The size of the primary window, so that it looks like what is on screen.
    Window,
}

/// What is drawn over the world in a screenshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenshotLayers {
    /// The console, if it is open.
    pub console: bool,
    /// The HUD, centerprints and notify lines.
    pub hud: bool,
    /// The viewmodel.
    pub weapon: bool,
}

impl ScreenshotLayers {
    fn any(&self) -> bool {
        self.console || self.hud || self.weapon
    }
}

/// What a screenshot is taken for.
#[derive(Debug, Clone)]
pub enum ScreenshotPurpose {
    /// Written next to the save at this path.
    Save(PathBuf),
    /// Kept as the [`PendingSaveScreenshot`], for the save that the save screen will write. The
    /// save screen is opened once it has been taken.
    SaveScreen,
    /// Written to this path, by the `screenshot` command.
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ScreenshotRequest {
    pub size: ScreenshotSize,
    pub layers: ScreenshotLayers,
    pub purpose: ScreenshotPurpose,
}

/// The screenshots waiting for a camera to take them.
#[derive(Resource, Debug, Default)]
pub struct ScreenshotRequests {
    requested: Vec<ScreenshotRequest>,
}

impl ScreenshotRequests {
    pub fn request(&mut self, request: ScreenshotRequest) {
        self.requested.push(request);
    }
}

/// A camera that renders a view of the world into an image for screenshots.
///
/// Every view has one next to its world camera (see [`make_screenshot_camera`]). It is only active
/// while it is taking a screenshot.
#[derive(Component, Debug)]
pub struct ScreenshotCamera {
    image: Handle<Image>,
    /// The screenshot being taken, if any.
    capture: Option<Capture>,
}

/// A camera that renders the viewmodel and UI over a [`ScreenshotCamera`]'s image, like the
/// overlay camera does over the window.
#[derive(Component, Debug)]
#[relationship(relationship_target = ScreenshotOverlay)]
pub struct ScreenshotOverlayOf(pub Entity);

/// The [`ScreenshotOverlayOf`] camera of a [`ScreenshotCamera`].
#[derive(Component, Debug)]
#[relationship_target(relationship = ScreenshotOverlayOf, linked_spawn)]
pub struct ScreenshotOverlay(Entity);

#[derive(Debug)]
struct Capture {
    purpose: ScreenshotPurpose,
    /// What the cameras render into. A screenshot must be of exactly this target, including its
    /// scale factor, or it is a different target that nothing renders into.
    target: RenderTarget,
    /// The UI entities drawn by the overlay camera for this screenshot, which are put back on the
    /// window once it has been taken.
    retargeted: Vec<Entity>,
    /// Whether the screenshot has been requested.
    armed: bool,
}

fn target_image(size: UVec2) -> Image {
    Image::new_target_texture(size.x, size.y, TextureFormat::Rgba8UnormSrgb, None)
}

/// Turns a copy of a view's world camera into its [`ScreenshotCamera`].
pub fn make_screenshot_camera(mut entity: EntityWorldMut) {
    let image = entity.world_scope(|world| {
        world.resource_mut::<Assets<Image>>().add(target_image(saves::SCREENSHOT_SIZE))
    });
    // There must only be one listener.
    entity.remove::<SpatialListener3D>();
    if let Some(mut camera) = entity.get_mut::<Camera>() {
        camera.is_active = false;
    }
    entity.insert((
        RenderTarget::Image(image.clone().into()),
        ScreenshotCamera { image, capture: None },
    ));
}

/// Turns a copy of a view's overlay camera, with a [`ScreenshotOverlayOf`], into a camera that draws
/// over its [`ScreenshotCamera`]'s image.
pub fn make_screenshot_overlay_camera(mut entity: EntityWorldMut) {
    entity.remove::<(IsDefaultUiCamera, SpatialListener3D)>();
    if let Some(mut camera) = entity.get_mut::<Camera>() {
        camera.is_active = false;
    }

    // Keep it off the window, even while inactive.
    let image = entity
        .get::<ScreenshotOverlayOf>()
        .map(|of| of.0)
        .and_then(|world| entity.world().get::<ScreenshotCamera>(world))
        .map(|camera| camera.image.clone());
    match image {
        Some(image) => {
            entity.insert(RenderTarget::Image(image.into()));
        }
        None => warn!("Screenshot overlay camera has no screenshot camera"),
    }
}

/// UI that isn't part of a view's HUD, but is drawn with it.
type HudExtra = Or<(With<ConsoleTextCenterPrintUi>, With<AlertOutput>)>;

/// Starts each requested screenshot on an idle [`ScreenshotCamera`], one at a time.
#[allow(clippy::too_many_arguments)]
fn start_screenshots(
    mut commands: Commands,
    mut requests: ResMut<ScreenshotRequests>,
    mut images: ResMut<Assets<Image>>,
    window: Option<Single<&Window, With<PrimaryWindow>>>,
    mut cameras: Query<(
        Entity,
        &mut Camera,
        &mut ScreenshotCamera,
        &ViewFor,
        Option<&ScreenshotOverlay>,
    )>,
    mut overlays: Query<&mut Camera, (With<ScreenshotOverlayOf>, Without<ScreenshotCamera>)>,
    huds: Query<(Entity, &HudOf)>,
    hud_extras: Query<Entity, HudExtra>,
    consoles: Query<Entity, With<ConsoleUi>>,
) {
    if requests.requested.is_empty() {
        return;
    }

    if cameras.is_empty() {
        warn!("There is no camera to take screenshots with");
        for request in requests.requested.drain(..) {
            fail(&mut commands, request.purpose);
        }
        return;
    }

    for (entity, mut camera, mut screenshot_camera, view, overlay) in &mut cameras {
        if screenshot_camera.capture.is_some() || requests.requested.is_empty() {
            continue;
        }
        let ScreenshotRequest { size, layers, purpose } = requests.requested.remove(0);

        let (size, scale_factor) = match size {
            ScreenshotSize::Fixed(size) => (size, 1.),
            ScreenshotSize::Window => match &window {
                Some(window) => (window.physical_size(), window.scale_factor()),
                None => {
                    warn!("There is no window to take the size of a screenshot from");
                    fail(&mut commands, purpose);
                    continue;
                }
            },
        };
        if images.get(&screenshot_camera.image).map(Image::size) != Some(size) {
            screenshot_camera.image = images.add(target_image(size));
        }
        let target = RenderTarget::Image(ImageRenderTarget {
            handle: screenshot_camera.image.clone(),
            scale_factor,
        });

        let target_for_capture = target.clone();

        camera.is_active = true;
        commands.entity(entity).insert(target.clone());

        let mut retargeted = Vec::new();
        if layers.any() {
            if let Some(overlay) = overlay.map(|overlay| overlay.0)
                && let Ok(mut overlay_camera) = overlays.get_mut(overlay)
            {
                overlay_camera.is_active = true;
                let render_layers = if layers.weapon {
                    RenderLayers::layer(OVERLAY_RENDER_LAYER)
                } else {
                    RenderLayers::none()
                };
                commands.entity(overlay).insert((target, render_layers));

                // UI is drawn by only one camera, so the UI in the screenshot is moved off the
                // window until it has been taken.
                // TODO: Consider duplicating the HUD to reduce flicker
                if layers.hud {
                    retargeted
                        .extend(huds.iter().filter(|(_, of)| of.0 == view.0).map(|(hud, _)| hud));
                    retargeted.extend(&hud_extras);
                }
                if layers.console {
                    retargeted.extend(&consoles);
                }
                for &ui in &retargeted {
                    commands.entity(ui).insert(UiTargetCamera(overlay));
                }
            } else {
                warn!("Screenshot camera has no overlay camera, only drawing the world");
            }
        }

        screenshot_camera.capture =
            Some(Capture { purpose, target: target_for_capture, retargeted, armed: false });
    }
}

/// Takes the screenshots of active [`ScreenshotCamera`]s, a frame after they were activated so that
/// they have rendered into their images.
fn capture_screenshots(
    mut commands: Commands,
    mut cameras: Query<(Entity, &mut ScreenshotCamera)>,
) {
    for (camera, mut screenshot_camera) in &mut cameras {
        let Some(capture) = &mut screenshot_camera.capture else {
            continue;
        };
        if capture.armed {
            continue;
        }
        capture.armed = true;

        commands.spawn(Screenshot(capture.target.clone())).observe(
            move |captured: On<ScreenshotCaptured>,
                  mut commands: Commands,
                  assets: Res<AssetServer>,
                  mut cameras: Query<(
                &mut Camera,
                &mut ScreenshotCamera,
                Option<&ScreenshotOverlay>,
            )>,
                  mut overlays: Query<
                &mut Camera,
                (With<ScreenshotOverlayOf>, Without<ScreenshotCamera>),
            >| {
                let Ok((mut camera, mut screenshot_camera, overlay)) = cameras.get_mut(camera)
                else {
                    return;
                };
                camera.is_active = false;
                if let Some(mut overlay) =
                    overlay.and_then(|overlay| overlays.get_mut(overlay.0).ok())
                {
                    overlay.is_active = false;
                }
                let Some(capture) = screenshot_camera.capture.take() else {
                    return;
                };
                for ui in capture.retargeted {
                    if let Ok(mut ui) = commands.get_entity(ui) {
                        ui.try_remove::<UiTargetCamera>();
                    }
                }

                let image = captured.image.clone();
                match capture.purpose {
                    ScreenshotPurpose::Save(path) => {
                        saves::write_screenshot(assets.clone(), image, path);
                    }
                    ScreenshotPurpose::SaveScreen => {
                        commands.insert_resource(PendingSaveScreenshot(image));
                        commands.queue(|world: &mut World| {
                            open_save_screen(world, SaveScreenMode::Save);
                        });
                    }
                    ScreenshotPurpose::File(path) => write_png(assets.clone(), image, path),
                }
            },
        );
    }
}

/// Handles a screenshot that couldn't be taken.
fn fail(commands: &mut Commands, purpose: ScreenshotPurpose) {
    match purpose {
        ScreenshotPurpose::SaveScreen => {
            commands.remove_resource::<PendingSaveScreenshot>();
            commands.queue(|world: &mut World| open_save_screen(world, SaveScreenMode::Save));
        }
        ScreenshotPurpose::Save(path) | ScreenshotPurpose::File(path) => {
            error!("Failed to take screenshot for {}", path.display());
        }
    }
}

/// Encodes a screenshot as a PNG.
fn encode_png(image: Image) -> Result<Vec<u8>, String> {
    let image = image.try_into_dynamic().map_err(|e| e.to_string())?;
    let image = image.into_rgb8();

    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Writes a screenshot as a PNG to `path` in the default asset source, in the background.
pub fn write_png(assets: AssetServer, image: Image, path: PathBuf) {
    IoTaskPool::get()
        .spawn(async move {
            let result = async {
                let png = encode_png(image)?;
                let source =
                    assets.get_source(AssetSourceId::Default).map_err(|e| e.to_string())?;
                let writer = source.writer().map_err(|e| e.to_string())?;
                writer.write_bytes(&path, &png).await.map_err(|e| e.to_string())
            }
            .await;

            match result {
                Ok(()) => info!("Saved screenshot to {}", path.display()),
                Err(e) => error!("Failed to save screenshot to {}: {e}", path.display()),
            }
        })
        .detach();
}

/// Each setting is one field, set by the flag that changes it from its default. The flag that
/// restates the default has no field: it overrides the field's flag, so that the last flag wins.
#[derive(Parser, Debug)]
#[command(name = "screenshot", about = "Take a screenshot and save it to a file")]
#[command(arg(
    Arg::new("no_console")
        .long("no-console")
        .action(ArgAction::SetTrue)
        .overrides_with("console")
        .help("Don't draw the console (the default)")
))]
#[command(arg(
    Arg::new("weapon_on")
        .long("weapon")
        .action(ArgAction::SetTrue)
        .overrides_with("weapon")
        .help("Draw the weapon (the default)")
))]
#[command(arg(
    Arg::new("hud_on")
        .long("hud")
        .action(ArgAction::SetTrue)
        .overrides_with("hud")
        .help("Draw the HUD (the default)")
))]
struct ScreenshotCmd {
    /// The path to save the screenshot to, relative to the game directory.
    path: PathBuf,
    /// Draw the console, if it is open.
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_console")]
    console: bool,
    /// Don't draw the weapon.
    #[arg(long = "no-weapon", action = ArgAction::SetFalse, overrides_with = "weapon_on")]
    weapon: bool,
    /// Don't draw the HUD.
    #[arg(long = "no-hud", action = ArgAction::SetFalse, overrides_with = "hud_on")]
    hud: bool,
}

fn cmd_screenshot(
    In((_, ScreenshotCmd { path, console, weapon, hud })): In<(Entity, ScreenshotCmd)>,
    cameras: Query<(), With<ScreenshotCamera>>,
    mut requests: ResMut<ScreenshotRequests>,
) -> ExecResult {
    if cameras.is_empty() {
        return "Not in a game".into();
    }

    requests.request(ScreenshotRequest {
        size: ScreenshotSize::Window,
        layers: ScreenshotLayers { console, hud, weapon },
        purpose: ScreenshotPurpose::File(path),
    });
    ExecResult::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layers(args: &[&str]) -> ScreenshotLayers {
        let ScreenshotCmd { console, weapon, hud, .. } =
            ScreenshotCmd::try_parse_from(["screenshot", "a.png"].iter().chain(args)).unwrap();
        ScreenshotLayers { console, hud, weapon }
    }

    #[test]
    fn command_arguments() {
        let all = ScreenshotLayers { console: true, hud: true, weapon: true };
        let default = ScreenshotLayers { console: false, ..all };
        assert_eq!(layers(&[]), default);
        assert_eq!(layers(&["--console"]), all);
        assert_eq!(
            layers(&["--no-hud", "--no-weapon"]),
            ScreenshotLayers { console: false, hud: false, weapon: false }
        );
        assert_eq!(layers(&["--no-console", "--weapon", "--hud"]), default);

        // The last flag wins.
        assert_eq!(layers(&["--hud", "--no-hud"]), ScreenshotLayers { hud: false, ..default });
        assert_eq!(layers(&["--no-hud", "--hud"]), default);
        assert_eq!(
            layers(&["--weapon", "--no-weapon"]),
            ScreenshotLayers { weapon: false, ..default }
        );
        assert_eq!(layers(&["--no-weapon", "--weapon"]), default);
        assert_eq!(layers(&["--console", "--no-console"]), default);
        assert_eq!(layers(&["--no-console", "--console"]), all);

        assert!(ScreenshotCmd::try_parse_from(["screenshot"]).is_err());
    }
}
