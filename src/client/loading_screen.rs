use bevy::{
    asset::AssetServer,
    camera::{Camera, Camera2d, ClearColorConfig, visibility::RenderLayers},
    color::Color,
    ecs::{
        component::Component,
        entity::Entity,
        query::With,
        system::{Commands, Query, Res},
    },
    state::state::State,
    ui::{
        IsDefaultUiCamera, Node, UiTargetCamera, Val,
        widget::{ImageNode, NodeImageMode},
    },
};

use crate::client::ClientGameState;

#[derive(Component)]
pub struct LoadingScreen;

#[derive(Component)]
pub struct LoadingScreenCamera;

/// Renders the console and menu while disconnected, as the view's cameras (which normally render
/// them) only exist while connected (see `ClientState::set_view`).
#[derive(Component)]
pub struct DisconnectedCamera;

/// Renders after the world and overlay cameras, so the loading screen covers everything.
const LOADING_SCREEN_CAMERA_ORDER: isize = 100;

pub fn init_loading_screen(mut commands: Commands, asset_server: Res<AssetServer>) {
    commands.spawn((
        Camera2d,
        Camera {
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            is_active: false,
            ..Default::default()
        },
        DisconnectedCamera,
    ));

    let camera = commands
        .spawn((
            Camera2d,
            Camera {
                order: LOADING_SCREEN_CAMERA_ORDER,
                clear_color: ClearColorConfig::None,
                is_active: false,
                ..Default::default()
            },
            RenderLayers::none(),
            LoadingScreenCamera,
        ))
        .id();

    commands.spawn((
        Node { width: Val::Vw(100.), height: Val::Vh(100.), ..Default::default() },
        UiTargetCamera(camera),
        LoadingScreen,
        ImageNode {
            image: asset_server.load("gfx/conback.lmp"),
            image_mode: NodeImageMode::Stretch,
            ..Default::default()
        },
    ));
}

pub fn update_loading_screen_visible(
    state: Res<State<ClientGameState>>,
    mut loading_screen_cameras: Query<&mut Camera, With<LoadingScreenCamera>>,
) {
    let visible = match state.get() {
        ClientGameState::WaitForServer | ClientGameState::Loading => true,
        ClientGameState::Disconnected | ClientGameState::InGame => false,
    };

    for mut camera in &mut loading_screen_cameras {
        // Can't use `Disabled` here, since Bevy ignores it for cameras
        camera.is_active = visible;
    }
}

/// Activates the [`DisconnectedCamera`] while disconnected, making it the default UI camera so the
/// console and menu are drawn. While connected, the view's overlay camera is the default UI camera.
pub fn update_disconnected_camera(
    mut commands: Commands,
    state: Res<State<ClientGameState>>,
    mut cameras: Query<(Entity, &mut Camera), With<DisconnectedCamera>>,
) {
    let active = *state.get() == ClientGameState::Disconnected;

    for (entity, mut camera) in &mut cameras {
        camera.is_active = active;
        if active {
            commands.entity(entity).insert(IsDefaultUiCamera);
        } else {
            commands.entity(entity).remove::<IsDefaultUiCamera>();
        }
    }
}
