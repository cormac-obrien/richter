//! What CSQC draws in 2D each frame, and how the engine renders it.
//!
//! The drawing builtins (`drawpic`, `drawfill`, `drawstring` etc.) push [`DrawCmd`]s to
//! [`CsqcDrawList`], which [`render_csqc_2d`] turns into UI nodes. It's cleared before CSQC is
//! called each frame. Positions and sizes are in virtual (Quake) pixels, as for the rest of the UI
//! (see [`px`]). The 3D scene is in [`super::scene`].

use bevy::prelude::*;
use seismon_utils::QString;

use crate::client::{
    text::Conchars,
    ui::{abs_rect, px, ui_image, ui_text},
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

/// The 2D drawing that CSQC has done this frame.
#[derive(Resource, Debug, Default)]
pub struct CsqcDrawList(pub Vec<DrawCmd>);

impl CsqcDrawList {
    pub fn push(&mut self, cmd: DrawCmd) {
        self.0.push(cmd);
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
    root: Single<Entity, With<CsqcHudRoot>>,
    conchars: Res<Conchars>,
    images: Res<Assets<Image>>,
) {
    let root = *root;
    commands.entity(root).despawn_children();

    // The parent that drawing currently goes to: the root, or a clipping node.
    let mut parent = root;
    for cmd in &draw_list.0 {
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
