//! What CSQC draws in 2D each frame, and how the engine renders it.
//!
//! The drawing builtins (`drawpic`, `drawfill`, `drawstring` etc.) push [`DrawCmd`]s to
//! [`CsqcDrawList`], which [`render_csqc_2d`] turns into UI nodes. It's cleared before CSQC is
//! called each frame, but kept if that frame used an image that hadn't loaded yet (see
//! [`CsqcDrawList::uses_pending_asset`]). Positions and sizes are in virtual (Quake) pixels, as
//! for the rest of the UI (see [`px`]). The 3D scene is in [`super::scene`].

use std::collections::HashMap;

use bevy::{
    asset::{LoadState, UntypedAssetId},
    prelude::*,
};
use seismon_utils::QString;

use crate::client::{
    text::Conchars,
    ui::{abs_rect, px, scale_full_screen_node, ui_image, ui_text},
};

/// A 2D drawing operation, in the order that CSQC made it.
#[derive(Debug, Clone)]
pub enum DrawCmd {
    /// `drawpic`: draws `image` at `pos` with size `size`.
    Pic { pos: Vec2, size: Vec2, image: Handle<Image>, color: Color },
    /// `drawsubpic`: draws the part of `image` from `src_pos` with size `src_size` (both
    /// fractions of the image's size) at `pos` with size `size`.
    SubPic {
        pos: Vec2,
        size: Vec2,
        image: Handle<Image>,
        src_pos: Vec2,
        src_size: Vec2,
        color: Color,
    },
    /// `drawfill`: fills a rectangle.
    Fill { pos: Vec2, size: Vec2, color: Color },
    /// `drawstring`/`drawrawstring`/`drawcharacter`: draws text with conchars, where `size` is the
    /// size of each glyph.
    String { pos: Vec2, text: QString, size: Vec2, color: Color },
    /// `drawsetcliparea`: clips the following drawing to a rectangle.
    ClipArea { pos: Vec2, size: Vec2 },
    /// `drawresetcliparea`: stops clipping.
    ResetClip,
}

impl DrawCmd {
    /// Whether the command's position and size are finite. CSQC can compute NaN positions, e.g.
    /// by dividing by an image size of zero, and these commands are skipped.
    pub fn is_finite(&self) -> bool {
        match self {
            Self::SubPic { pos, size, src_pos, src_size, .. } => {
                pos.is_finite() && size.is_finite() && src_pos.is_finite() && src_size.is_finite()
            }
            Self::Pic { pos, size, .. }
            | Self::Fill { pos, size, .. }
            | Self::String { pos, size, .. }
            | Self::ClipArea { pos, size } => pos.is_finite() && size.is_finite(),
            Self::ResetClip => true,
        }
    }
}

/// The 2D drawing that CSQC has done this frame.
#[derive(Resource, Debug, Default)]
pub struct CsqcDrawList {
    pub cmds: Vec<DrawCmd>,
    /// Whether CSQC asked about an image that hadn't loaded yet while drawing this frame (e.g.
    /// its size, with `drawgetimagesize`), and so got a placeholder answer. The frame is likely
    /// laid out wrong, so the previous frame's drawing is kept instead (see
    /// [`run_csqc_frame`](super::run_csqc_frame)).
    pub uses_pending_asset: bool,
}

impl CsqcDrawList {
    pub fn push(&mut self, cmd: DrawCmd) {
        self.cmds.push(cmd);
    }

    pub fn clear(&mut self) {
        self.cmds.clear();
        self.uses_pending_asset = false;
    }
}

/// The images that CSQC has used, by the name it gave, on the CSQC worldspawn.
///
/// Images load asynchronously, so they can't be read as soon as CSQC precaches them. The images
/// that `CSQC_Init` precaches are loaded before the game starts (see
/// [`CsqcLoad::Initializing`](super::CsqcLoad::Initializing)); others may not have loaded yet the
/// first time they are used.
#[derive(Component, Debug, Default)]
pub struct CsqcPics(HashMap<String, Pic>);

/// An image that CSQC has used.
#[derive(Debug)]
struct Pic {
    handle: Handle<Image>,
    /// What to load instead if `handle` fails to load (see [`pic_paths`]).
    fallback: Option<String>,
}

impl CsqcPics {
    /// The handles of every image that CSQC has used.
    pub fn handles(&self) -> impl Iterator<Item = UntypedAssetId> + '_ {
        self.0.values().map(|pic| pic.handle.id().untyped())
    }

    /// Whether CSQC has precached or drawn the image called `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

/// The asset path of the image that CSQC calls `name`, and what to load instead if that fails.
///
/// - A bare name (e.g. `num_0`) is a lump in `gfx.wad`.
/// - Otherwise it is a file, which is a `.lmp` if `name` has no extension (e.g. `gfx/sbar`).
/// - Like QuakeSpasm and FTEQW, a `.lmp` directly in `gfx/` that doesn't exist is the `gfx.wad`
///   lump with the same name (e.g. `gfx/num_colon.lmp` is `num_colon`).
///
/// Quake looks lumps up case-insensitively, and their names are upper case in `gfx.wad`.
fn pic_paths(name: &str) -> (String, Option<String>) {
    let wad = |lump: &str| format!("gfx.wad#{}", lump.to_ascii_uppercase());

    let file = name.rsplit('/').next().unwrap_or(name);
    let (stem, extension) = file.rsplit_once('.').map_or((file, None), |(s, e)| (s, Some(e)));
    if !name.contains('/') && extension.is_none() {
        return (wad(name), None);
    }

    let path = if extension.is_some() { name.to_owned() } else { format!("{name}.lmp") };
    let in_gfx = name.strip_prefix("gfx/").is_some_and(|rest| !rest.contains('/'));
    let is_lmp = extension.is_none_or(|e| e.eq_ignore_ascii_case("lmp"));
    (path, (in_gfx && is_lmp).then(|| wad(stem)))
}

/// The image called `name`, starting to load it if CSQC hasn't used it before (or loading its
/// fallback if it failed to load), or `None` for no name.
pub fn pic_handle(world: &mut World, root: Entity, name: &str) -> Option<Handle<Image>> {
    if name.is_empty() {
        return None;
    }

    if let Some(pic) = world.get::<CsqcPics>(root).and_then(|pics| pics.0.get(name)) {
        let failed = pic.fallback.is_some()
            && matches!(
                world.resource::<AssetServer>().load_state(&pic.handle),
                LoadState::Failed(_)
            );
        if !failed {
            return Some(pic.handle.clone());
        }
    }

    let fallback = world
        .get_mut::<CsqcPics>(root)
        .and_then(|mut pics| pics.0.get_mut(name).and_then(|pic| pic.fallback.take()));
    let (path, fallback) = match fallback {
        Some(fallback) => (fallback, None),
        None => pic_paths(name),
    };
    let handle = world.resource::<AssetServer>().load::<Image>(path);
    world
        .entity_mut(root)
        .entry::<CsqcPics>()
        .or_default()
        .get_mut()
        .0
        .insert(name.to_owned(), Pic { handle: handle.clone(), fallback });
    Some(handle)
}

/// Loads the fallback of every image that CSQC has used that failed to load, if it has one (see
/// [`pic_paths`]), so that [`CsqcPics::handles`] are the images that CSQC will end up using.
pub fn load_pic_fallbacks(world: &mut World, root: Entity) {
    let Some(pics) = world.get::<CsqcPics>(root) else {
        return;
    };
    let asset_server = world.resource::<AssetServer>();
    let failed = pics
        .0
        .iter()
        .filter(|(_, pic)| {
            pic.fallback.is_some()
                && matches!(asset_server.load_state(&pic.handle), LoadState::Failed(_))
        })
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    for name in failed {
        pic_handle(world, root, &name);
    }
}

/// The state of an image that CSQC has asked about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PicState {
    /// The image has loaded, and is this size (in texels, which are virtual pixels for Quake's
    /// own images).
    Loaded(Vec2),
    /// The image is still loading.
    Pending,
    /// The image doesn't exist or failed to load (or there is no name).
    Missing,
}

/// The state of the image called `name`, starting to load it if needed.
pub fn pic_state(world: &mut World, root: Entity, name: &str) -> PicState {
    let Some(handle) = pic_handle(world, root, name) else {
        return PicState::Missing;
    };
    if let Some(image) = world.resource::<Assets<Image>>().get(&handle) {
        return PicState::Loaded(image.size_f32());
    }
    match world.resource::<AssetServer>().load_state(&handle) {
        LoadState::Failed(_) => PicState::Missing,
        _ => PicState::Pending,
    }
}

/// The root of the UI nodes that CSQC's 2D drawing is rendered to.
#[derive(Component, Debug)]
pub struct CsqcHudRoot;

/// Spawns [`CsqcHudRoot`].
pub fn init_csqc_hud(mut commands: Commands) {
    commands.spawn((
        Name::new("CSQC HUD"),
        CsqcHudRoot,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.),
            height: Val::Percent(100.),
            ..default()
        },
        // Above the engine's HUD (which CSQC replaces anyway), below the console and menus.
        GlobalZIndex(1),
        Pickable::IGNORE,
    ));
}

/// Rebuilds [`CsqcHudRoot`]'s children from [`CsqcDrawList`].
pub fn render_csqc_2d(
    mut commands: Commands,
    draw_list: Res<CsqcDrawList>,
    scene: Res<super::scene::CsqcScene>,
    root: Single<(Entity, &mut Node, &mut UiTransform), With<CsqcHudRoot>>,
    conchars: Res<Conchars>,
    images: Res<Assets<Image>>,
) {
    let (root, mut node, mut transform) = root.into_inner();
    // CSQC draws in virtual pixels of `scr_sbarscale` UI pixels, and the nodes below are laid out
    // at `UI_SCALE`.
    scale_full_screen_node(&mut node, &mut transform, scene.view.ui_scale);
    commands.entity(root).despawn_children();

    // The parent that drawing currently goes to: the root, or a clipping node.
    let mut parent = root;
    for cmd in draw_list.cmds.iter().filter(|cmd| cmd.is_finite()) {
        match cmd {
            DrawCmd::Pic { pos, size, image, color } => {
                commands.spawn((
                    ChildOf(parent),
                    abs_rect(pos.x, pos.y, size.x, size.y),
                    ImageNode { color: *color, ..ui_image(image.clone()) },
                ));
            }
            DrawCmd::SubPic { pos, size, image, src_pos, src_size, color } => {
                // `ImageNode::rect` is in texels, but CSQC gives fractions of the image.
                let rect = images.get(image).map(|img| {
                    let img_size = img.size_f32();
                    Rect::from_corners(*src_pos * img_size, (*src_pos + *src_size) * img_size)
                });
                commands.spawn((
                    ChildOf(parent),
                    abs_rect(pos.x, pos.y, size.x, size.y),
                    ImageNode { color: *color, rect, ..ui_image(image.clone()) },
                ));
            }
            DrawCmd::Fill { pos, size, color } => {
                commands.spawn((
                    ChildOf(parent),
                    abs_rect(pos.x, pos.y, size.x, size.y),
                    BackgroundColor(*color),
                ));
            }
            DrawCmd::String { pos, text, size, color } => {
                let mut atlas_text = ui_text(&conchars);
                atlas_text.text = text.clone();
                atlas_text.glyph_size = (px(size.x), px(size.y));
                atlas_text.image.color = *color;
                commands.spawn((
                    ChildOf(parent),
                    Node {
                        position_type: PositionType::Absolute,
                        left: px(pos.x),
                        top: px(pos.y),
                        ..default()
                    },
                    atlas_text,
                ));
            }
            DrawCmd::ClipArea { pos, size } => {
                parent = commands
                    .spawn((
                        ChildOf(root),
                        Node {
                            overflow: Overflow::clip(),
                            ..abs_rect(pos.x, pos.y, size.x, size.y)
                        },
                    ))
                    .id();
                // Children of the clipping node are positioned relative to it, but CSQC
                // positions are relative to the screen, so offset them back.
                parent = commands
                    .spawn((
                        ChildOf(parent),
                        Node {
                            position_type: PositionType::Absolute,
                            left: px(-pos.x),
                            top: px(-pos.y),
                            width: Val::Vw(100.),
                            height: Val::Vh(100.),
                            ..default()
                        },
                    ))
                    .id();
            }
            DrawCmd::ResetClip => parent = root,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pic_names_are_wad_lumps_or_files() {
        let paths = |name| {
            let (path, fallback) = pic_paths(name);
            (path, fallback.unwrap_or_default())
        };
        let owned = |path: &str, fallback: &str| (path.to_owned(), fallback.to_owned());

        assert_eq!(paths("num_0"), owned("gfx.wad#NUM_0", ""));
        assert_eq!(paths("gfx/sbar"), owned("gfx/sbar.lmp", "gfx.wad#SBAR"));
        assert_eq!(paths("gfx/num_colon.lmp"), owned("gfx/num_colon.lmp", "gfx.wad#NUM_COLON"));
        assert_eq!(paths("gfx/env/sky.tga"), owned("gfx/env/sky.tga", ""));
        assert_eq!(paths("gfx/foo.tga"), owned("gfx/foo.tga", ""));
        assert_eq!(paths("progs/foo"), owned("progs/foo.lmp", ""));
    }
}
