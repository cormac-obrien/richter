extern crate seismon_bsp as bevy_trenchbroom;

use avian3d::prelude::*;
use bevy::prelude::*;
use seismon_bsp::bsp::Bsp;
use seismon_bsp::config::WriteTrenchBroomConfigOnStartPlugin;
use seismon_bsp::geometry::LocalSpaceBrushes;
use seismon_bsp::physics::ConvexCollision;
use seismon_bsp::prelude::*;

use bevy_trenchbroom_macros::*;

#[solid_class]
pub struct FuncDoor;

fn main() {
	App::new()
		.add_plugins(
			DefaultPlugins
				.set(AssetPlugin {
					file_path: "../../assets".to_string(),
					..default()
				})
				.set(ImagePlugin::default_nearest()),
		)
		.add_plugins(example_commons::ExampleCommonsPlugin)
		.add_systems(Update, make_unlit)
		.add_plugins(
			// The `avian_f32` feature automatically adds the Avian physics integration to `TrenchBroomPlugins`.
			BspLoaderPlugins(
				BspLoaderConfig::new("bevy_trenchbroom_example")
					.default_solid_scene_hooks(|| SceneHooks::new().convex_collider())
					.no_bsp_lighting(true),
			)
			.build()
			// I use bsp_loading to write the config.
			.disable::<WriteTrenchBroomConfigOnStartPlugin>(),
		)
		.add_plugins((PhysicsPlugins::default(), PhysicsDebugPlugin))
		.add_systems(PostStartup, setup_scene)
		.add_systems(Update, (apply_bsp_transform, add_bsp_colliders))
		.add_systems(FixedUpdate, spawn_cubes)
		.run();
}

/// Maps are loaded in TrenchBroom space. Once the BSP is loaded, this sets the entity's transform to [`Bsp::transform`] to convert it into Bevy space.
#[derive(Component)]
struct ApplyBspTransform(Handle<Bsp>);

fn apply_bsp_transform(mut commands: Commands, query: Query<(Entity, &ApplyBspTransform)>, bsps: Res<Assets<Bsp>>) {
	for (entity, apply) in &query {
		let Some(bsp) = bsps.get(&apply.0) else { continue };
		commands.entity(entity).insert(bsp.transform).remove::<ApplyBspTransform>();
	}
}

/// BSP models don't run scene hooks, instead the root entity of each model holds its brushes, so we add colliders to them here.
fn add_bsp_colliders(mut commands: Commands, query: Query<Entity, (Added<LocalSpaceBrushes>, Without<ConvexCollision>)>) {
	for entity in &query {
		commands.entity(entity).insert(ConvexCollision);
	}
}

fn spawn_cubes(mut commands: Commands, time: Res<Time>, mut local: Local<Option<Timer>>) {
	if local.is_none() {
		*local = Some(Timer::from_seconds(1.0, TimerMode::Repeating));
	}

	let Some(timer) = (*local).as_mut() else {
		return;
	};

	timer.tick(time.delta());

	if timer.just_finished() {
		commands.spawn((Transform::from_xyz(5., 10., 0.), RigidBody::Dynamic, Collider::cuboid(0.5, 0.5, 0.5)));

		commands.spawn((Transform::from_xyz(-5., 10., 0.), RigidBody::Dynamic, Collider::cuboid(0.5, 0.5, 0.5)));
	}
}

fn setup_scene(mut commands: Commands, asset_server: Res<AssetServer>) {
	let bsp: Handle<Bsp> = asset_server.load("maps/example.bsp");

	commands.spawn((Transform::from_xyz(-5., 0., 0.), Visibility::default())).with_child((
		WorldAssetRoot(asset_server.load("maps/example.map#Scene")),
		ApplyBspTransform(bsp.clone()),
	));
	commands
		.spawn((Transform::from_xyz(5., 0., 0.), Visibility::default()))
		.with_child((WorldAssetRoot(asset_server.load("maps/example.bsp#Model0")), ApplyBspTransform(bsp)));

	commands.spawn((
		example_commons::DebugCamera,
		Projection::Perspective(PerspectiveProjection {
			fov: 90_f32.to_radians(),
			..default()
		}),
		example_commons::default_debug_camera_transform(),
	));
}

// We don't care about lighting, just physics.
fn make_unlit(mut materials: ResMut<Assets<StandardMaterial>>) {
	if !materials.is_changed() {
		return;
	}

	for (_, material) in materials.iter_mut() {
		material.unlit = true;
	}
}
