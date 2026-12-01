#![allow(unexpected_cfgs)]

extern crate seismon_bsp as bevy_trenchbroom;

#[cfg(feature = "example_client")]
use bevy::ecs::{lifecycle::HookContext, world::DeferredWorld};
use bevy::math::*;
use bevy::prelude::*;
use enumflags2::*;
use seismon_bsp::bsp::Bsp;
use seismon_bsp::class::builtin::BspSolidEntity;
use seismon_bsp::fgd::FgdFlags;
use seismon_bsp::prelude::*;

use bevy_trenchbroom_macros::*;

#[solid_class(base(BspSolidEntity))]
#[derive(Default)]
pub struct FuncDoor {
	pub awesome: FgdFlags<FlagsTest>,
}

#[bitflags(default = Beep | Bap)]
#[derive(Reflect, Debug, Clone, Copy)]
#[repr(u16)]
pub enum FlagsTest {
	/// Boop flag title
	Boop = 1,
	Beep = 1 << 1,
	Bap = 1 << 2,
}

#[solid_class(base(BspSolidEntity))]
pub struct FuncWall;

#[solid_class(base(BspSolidEntity))]
pub struct FuncIllusionary;

#[solid_class(base(BspSolidEntity))]
pub struct FuncPlat;

#[point_class]
#[cfg_attr(feature = "example_client", component(on_add = Self::on_add))]
pub struct Cube;
#[cfg(feature = "example_client")]
impl Cube {
	fn on_add(mut world: DeferredWorld, ctx: HookContext) {
		// This isn't necessary because we get AssetServer here, this is mainly for example.
		if world.is_scene_world() {
			return;
		}
		let Some(asset_server) = world.get_resource::<AssetServer>() else { return };
		let cube = asset_server.add(Mesh::from(Cuboid::new(0.42, 0.42, 0.42)));
		let material = asset_server.add(StandardMaterial::default());

		world.commands().entity(ctx.entity).insert((Mesh3d(cube), MeshMaterial3d(material)));
	}
}

#[point_class(
	model("models/mushroom.glb"),
	size(-4 -4 0, 4 4 16),
	hooks(SceneHooks::new().spawn_class_gltf::<Self>()),
)]
pub struct Mushroom;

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
		.add_plugins(BspLoaderPlugins(
			BspLoaderConfig::new("bevy_trenchbroom_example")
				.suppress_invalid_entity_definitions(true)
				.bicubic_lightmap_filtering(true)
				.compute_lightmap_settings(ComputeLightmapSettings { extrusion: 1, ..default() }),
		))
		.add_plugins(example_commons::ExampleCommonsPlugin)
		.add_systems(PostStartup, setup_scene)
		.add_systems(Update, apply_bsp_transform)
		.run();
}

/// BSP models are loaded in TrenchBroom space. Once the BSP is loaded, this sets the entity's transform to [`Bsp::transform`] to convert it into Bevy space.
///
/// This is required for irradiance volumes to look correct, as their directions are baked assuming this transform.
#[derive(Component)]
struct ApplyBspTransform(Handle<Bsp>);

fn apply_bsp_transform(mut commands: Commands, query: Query<(Entity, &ApplyBspTransform)>, bsps: Res<Assets<Bsp>>) {
	for (entity, apply) in &query {
		let Some(bsp) = bsps.get(&apply.0) else { continue };
		commands.entity(entity).insert(bsp.transform).remove::<ApplyBspTransform>();
	}
}

fn setup_scene(mut commands: Commands, asset_server: Res<AssetServer>) {
	#[cfg(feature = "example_client")]
	{
		commands.insert_resource(GlobalAmbientLight::NONE);

		#[rustfmt::skip]
		commands.insert_resource(LightingAnimators::new([
			(LightmapStyle(1), LightingAnimator::new(6., 0.7, [0.8, 0.75, 1., 0.7, 0.8, 0.7, 0.9, 0.7, 0.6, 0.7, 0.9, 1., 0.7].map(Vec3::splat))),
			(LightmapStyle(2), LightingAnimator::new(0.5, 1., [0., 1.].map(Vec3::splat))),
			(LightmapStyle(5), LightingAnimator::new(0.5, 1., [0.2, 1.].map(Vec3::splat))),
		]));
	}

	let map = std::env::args().nth(1).unwrap_or("example.bsp".to_string());
	commands.spawn((
		WorldAssetRoot(asset_server.load(format!("maps/{map}#Model0"))),
		ApplyBspTransform(asset_server.load(format!("maps/{map}"))),
	));

	#[cfg(feature = "example_client")]
	commands.spawn((
		example_commons::DebugCamera,
		Projection::Perspective(PerspectiveProjection {
			fov: 90_f32.to_radians(),
			..default()
		}),
		example_commons::default_debug_camera_transform(),
	));
}
