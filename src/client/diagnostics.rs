//! On-screen performance and diagnostic displays, in the top-right corner.

use bevy::{
    diagnostic::{Diagnostic, DiagnosticsStore, FrameTimeDiagnosticsPlugin},
    prelude::*,
};
use bevy_mod_commands::{CvarCache, CvarCacheExt as _, Registry};
use seismon_utils::{QString, write_if_neq};
use serde::Deserialize;

use crate::client::{
    ClientRoot,
    text::{self, AtlasText, Conchars, gold_text},
};

/// Below this frame rate the FPS is drawn in gold.
const TARGET_FPS: f64 = 60.;

/// Above the console and menu.
const Z_INDEX: i32 = 4;

pub struct DiagnosticsDisplayPlugin;

impl Plugin for DiagnosticsDisplayPlugin {
    fn build(&self, app: &mut App) {
        // Something else may have added it already, and adding a plugin twice panics.
        if !app.is_plugin_added::<FrameTimeDiagnosticsPlugin>() {
            app.add_plugins(FrameTimeDiagnosticsPlugin::default());
        }

        app.cache_cvars::<ClientRoot, DiagnosticsVars>()
            .add_systems(Startup, init_diagnostics_ui)
            .add_systems(PostUpdate, update_fps.before(text::systems::update_atlas_text));
    }
}

/// The cvars that control the diagnostic displays.
#[derive(Deserialize, Clone, Copy)]
struct DiagnosticsVars {
    con_showfps: f32,
}

#[derive(Component)]
struct FpsDisplay;

/// Spawns the container that the diagnostic displays are stacked in.
fn init_diagnostics_ui(conchars: Res<Conchars>, mut commands: Commands) {
    let [half_w, half_h] = conchars.glyph_size.map(|s| s / 2.);

    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            right: half_w,
            top: half_h,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FlexEnd,
            ..default()
        },
        GlobalZIndex(Z_INDEX),
        children![(
            AtlasText {
                text: "".into(),
                image: conchars.image.clone().into(),
                layout: conchars.layout.clone(),
                line_padding: UiRect::DEFAULT,
                glyph_size: conchars.glyph_size.into(),
                justify: JustifyContent::FlexStart,
            },
            Visibility::Hidden,
            FpsDisplay,
        )],
    ));
}

/// The text of the FPS display. The number is padded to 5 digits, so that the display keeps the
/// same width, and the whole line is gold when the (rounded) FPS is below [`TARGET_FPS`].
fn fps_text(fps: Option<f64>) -> QString {
    let fps = fps.map(f64::round);
    let number = fps.map(|fps| fps.to_string()).unwrap_or_default();
    let text = format!("FPS: {number:<5}");

    if fps.is_some_and(|fps| fps < TARGET_FPS) { gold_text(&text) } else { text.into() }
}

fn update_fps(
    client: Single<(&Registry, &CvarCache<DiagnosticsVars>), With<ClientRoot>>,
    diagnostics: Res<DiagnosticsStore>,
    display: Single<(&mut AtlasText, &mut Visibility), With<FpsDisplay>>,
) {
    let (registry, vars) = *client;
    let (mut text, mut visibility) = display.into_inner();

    if !vars.read(registry).is_ok_and(|vars| vars.con_showfps != 0.) {
        write_if_neq!(*visibility, Visibility::Hidden);
        return;
    }

    // Not `smoothed`, which barely smooths at all once frames take 1/60s or longer.
    let fps = diagnostics.get(&FrameTimeDiagnosticsPlugin::FPS).and_then(Diagnostic::average);

    write_if_neq!(text.text, fps_text(fps));
    write_if_neq!(*visibility, Visibility::Inherited);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_text(fps: Option<f64>, expected: &'static str) {
        assert_eq!(fps_text(fps), QString::from(expected));
    }

    #[test]
    fn fps_is_padded_to_five_digits() {
        assert_text(Some(144.), "FPS: 144  ");
        assert_text(Some(12345.), "FPS: 12345");
        assert_text(Some(123456.), "FPS: 123456");
        assert_text(None, "FPS:      ");
    }

    #[test]
    fn fps_below_target_is_gold() {
        assert_eq!(fps_text(Some(7.)), gold_text("FPS: 7    "));
        assert_eq!(fps_text(Some(59.4)), gold_text("FPS: 59   "));
        assert_text(Some(59.5), "FPS: 60   ");
        assert_text(Some(60.), "FPS: 60   ");
    }
}
