//! Layout helpers shared by the HUD and the menu.
//!
//! Both are laid out in "Quake pixels" (the 320x200 coordinate space used by `sbar.c` and
//! `menu.c`), scaled by [`UI_SCALE`].

use bevy::{
    app::{App, Plugin, PostUpdate, PreUpdate},
    asset::{Assets, Handle},
    camera::visibility::Visibility,
    ecs::{
        component::Component,
        query::{Changed, With},
        schedule::IntoScheduleConfigs as _,
        system::{Query, Res},
        world::Mut,
    },
    image::Image,
    log::warn,
    math::Vec2,
    ui::{
        Display, JustifyContent, Node, PositionType, UiRect, UiTransform, Val, widget::ImageNode,
    },
    window::{PrimaryWindow, Window},
};
use bevy_mod_commands::{CommandsSystems, ConsoleError, CvarAccessors, CvarValue, Registry};
use seismon_utils::write_if_neq;

use crate::client::{
    ClientRoot,
    text::{AtlasText, Conchars},
};

/// The scale applied to Quake-pixel coordinates when converting them to UI pixels.
pub const UI_SCALE: f32 = 1.8;

/// The scale of the status bar (the HUD, or what CSQC draws) for an `scr_logical_sbarscale` of
/// `logical_scale` in `window`, in UI (logical) pixels per Quake pixel (like [`UI_SCALE`]). As in
/// QuakeSpasm, it is at least 1 physical pixel, and at most what makes the screen 320 Quake pixels
/// wide.
pub fn sbar_scale(logical_scale: f32, window: &Window) -> f32 {
    let min = window.scale_factor().recip();
    logical_scale.clamp(min, (window.width() / 320.).max(min))
}

/// `scr_sbarscale`, which is `scr_logical_sbarscale` in physical pixels (like QuakeSpasm's
/// `scr_sbarscale`, so that mods' configs work), using the scale factor of the monitor that the
/// window is on (`vid_scalefactor`) when it's read or set.
pub const SBAR_SCALE_ACCESSORS: CvarAccessors = CvarAccessors {
    get: |registry| {
        let logical: f32 = registry.read_cvar("scr_logical_sbarscale")?;
        let scale_factor: f32 = registry.read_cvar("vid_scalefactor")?;
        Ok(CvarValue::from(logical * scale_factor))
    },
    set: |registry, value| {
        let physical: f32 = value.read().map_err(|_| ConsoleError::CvarParseFailed {
            name: "scr_sbarscale".into(),
            value: value.clone(),
        })?;
        let scale_factor: f32 = registry.read_cvar("vid_scalefactor")?;
        let scale_factor = if scale_factor > 0. { scale_factor } else { 1. };
        registry.set_cvar_raw("scr_logical_sbarscale", CvarValue::from(physical / scale_factor))?;
        Ok(())
    },
};

/// Keeps `vid_scalefactor` up to date with the primary window's scale factor.
pub fn update_scale_factor_cvar(
    windows: Query<&Window, (With<PrimaryWindow>, Changed<Window>)>,
    mut registries: Query<&mut Registry, With<ClientRoot>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let scale_factor = window.scale_factor();
    for mut registry in &mut registries {
        if registry.read_cvar::<f32>("vid_scalefactor").ok() != Some(scale_factor)
            && let Err(e) = registry.set_cvar_raw("vid_scalefactor", CvarValue::from(scale_factor))
        {
            warn!("Couldn't set vid_scalefactor: {e}");
        }
    }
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
        app.add_systems(PostUpdate, apply_native_size).add_systems(
            PreUpdate,
            // So that cvars set this frame (e.g. `scr_sbarscale`) use the current scale factor.
            update_scale_factor_cvar.before(CommandsSystems),
        );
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

#[cfg(test)]
mod tests {
    use bevy_mod_commands::{Cvar, RegisterCmdExt as _};

    use super::*;

    #[test]
    fn sbar_scale_is_logical_sbar_scale_in_physical_pixels() {
        let mut world = bevy::ecs::world::World::new();
        let entity = world
            .spawn(Registry::new())
            .cvar("vid_scalefactor", "2", "")
            .cvar("scr_logical_sbarscale", "1.8", "")
            .cvar("scr_sbarscale", Cvar::computed(SBAR_SCALE_ACCESSORS), "")
            .id();
        let mut registry = world.get_mut::<Registry>(entity).unwrap();

        assert_eq!(registry.read_cvar::<f32>("scr_sbarscale").unwrap(), 3.6);

        // As LibreQuake's default config does, on a monitor with twice as many physical pixels.
        registry.set_cvar("scr_sbarscale", "3").unwrap();
        assert_eq!(registry.read_cvar::<f32>("scr_logical_sbarscale").unwrap(), 1.5);

        // Moving to another monitor keeps the logical scale.
        registry.set_cvar("vid_scalefactor", "1").unwrap();
        assert_eq!(registry.read_cvar::<f32>("scr_logical_sbarscale").unwrap(), 1.5);
        assert_eq!(registry.read_cvar::<f32>("scr_sbarscale").unwrap(), 1.5);

        assert!(registry.set_cvar("scr_sbarscale", "big").is_err());
    }
}
