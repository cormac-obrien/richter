//! Layout helpers shared by the HUD and the menu.
//!
//! Both are laid out in "Quake pixels" (the 320x200 coordinate space used by `sbar.c` and
//! `menu.c`), scaled by [`UI_SCALE`].

use bevy::{
    app::{App, Plugin, PostUpdate},
    asset::{Assets, Handle},
    camera::visibility::Visibility,
    ecs::{
        component::Component,
        query::With,
        system::{Query, Res},
        world::Mut,
    },
    image::Image,
    math::Vec2,
    ui::{
        Display, JustifyContent, Node, PositionType, UiRect, UiTransform, Val, widget::ImageNode,
    },
};
use seismon_utils::write_if_neq;

use crate::client::text::{AtlasText, Conchars};

/// The scale applied to Quake-pixel coordinates when converting them to UI pixels.
pub const UI_SCALE: f32 = 1.8;

/// The scale of the status bar (the HUD, or what CSQC draws) for an `scr_sbarscale` of
/// `sbar_scale` and a window `window_width` wide, in UI pixels per Quake pixel (like
/// [`UI_SCALE`]). As in QuakeSpasm, it is at least 1, and at most what makes the screen 320 Quake
/// pixels wide.
pub fn sbar_scale(sbar_scale: f32, window_width: f32) -> f32 {
    sbar_scale.clamp(1., (window_width / 320.).max(1.))
}

/// Scales a full-screen node, whose descendants are laid out with [`px`] (at [`UI_SCALE`]), so
/// that they are drawn at `scale` UI pixels per Quake pixel instead: the node is shrunk by the
/// ratio, centred, and scaled back up about its centre, so that it still fills the screen.
pub fn scale_full_screen_node(node: &mut Mut<Node>, transform: &mut Mut<UiTransform>, scale: f32) {
    let ratio = scale / UI_SCALE;
    let size = 100. / ratio;
    let margin = (100. - size) / 2.;
    write_if_neq!(node.width, Val::Percent(size));
    write_if_neq!(node.height, Val::Percent(size));
    write_if_neq!(node.left, Val::Percent(margin));
    write_if_neq!(node.top, Val::Percent(margin));
    write_if_neq!(transform.scale, Vec2::splat(ratio));
}

/// The width and height of a conchars glyph.
pub const GLYPH_SIZE: f32 = 8.;

/// Scale a size in Quake pixels to UI pixels.
pub fn px(value: f32) -> Val {
    Val::Px(value * UI_SCALE)
}

/// An absolutely-positioned node at the given position, in Quake pixels.
pub fn abs_node(left: f32, top: f32) -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: px(left),
        top: px(top),
        ..Default::default()
    }
}

/// An absolutely-positioned node with the given position and size, in Quake pixels.
pub fn abs_rect(left: f32, top: f32, width: f32, height: f32) -> Node {
    Node { width: px(width), height: px(height), ..abs_node(left, top) }
}

/// A node filling its parent.
pub fn fill_node(display: Display) -> Node {
    Node {
        position_type: PositionType::Absolute,
        width: Val::Percent(100.),
        height: Val::Percent(100.),
        display,
        ..Default::default()
    }
}

/// Text drawn with conchars at [`UI_SCALE`].
pub fn ui_text(conchars: &Conchars) -> AtlasText {
    AtlasText {
        text: "".into(),
        image: conchars.image.clone().into(),
        layout: conchars.layout.clone(),
        glyph_size: (px(GLYPH_SIZE), px(GLYPH_SIZE)),
        line_padding: UiRect::DEFAULT,
        justify: JustifyContent::FlexStart,
    }
}

pub fn ui_image(image: Handle<Image>) -> ImageNode {
    ImageNode { image, ..Default::default() }
}

/// Size this node to the native size of its [`ImageNode`]'s image, scaled by [`UI_SCALE`], once
/// the image has loaded. Used for pics whose size isn't known up front (e.g. menu titles).
#[derive(Component, Debug, Default, Clone, Copy)]
#[require(Node, ImageNode)]
pub struct NativeSize;

#[derive(Default)]
pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PostUpdate, apply_native_size);
    }
}

/// Sizes every [`NativeSize`] node to its image. This runs every frame (rather than only on
/// `Changed<ImageNode>`) as the image may finish loading after the node is spawned, but it only
/// writes the node when the size actually changes.
#[expect(clippy::type_complexity, reason = "Lifetimes make it too difficult to extract an alias")]
fn apply_native_size(
    images: Res<Assets<Image>>,
    mut nodes: Query<(&ImageNode, Mut<Visibility>, Mut<Node>), With<NativeSize>>,
) {
    nodes.par_iter_mut().for_each(|(image_node, mut vis, mut node)| {
        let Some(image) = images.get(&image_node.image) else {
            return;
        };

        write_if_neq!(*vis, Visibility::Inherited);

        let size = image.size_f32();
        write_if_neq!(node.width, px(size.x));
        write_if_neq!(node.height, px(size.y));
    });
}
