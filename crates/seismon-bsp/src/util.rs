use core::fmt;
use std::f32::consts::FRAC_PI_2;
use std::hash::Hash;

#[cfg(test)]
use std::mem;

use crate::*;
#[cfg(test)]
use bevy::asset::AssetPath;
use bevy::asset::RenderAssetUsages;
use bevy::ecs::world::DeferredWorld;
#[cfg_attr(test, expect(unused_imports))] // See TextureSizeCache::entry
use bevy::{
    asset::{AssetLoadError, LoadContext, LoadDirectError},
    platform::collections::hash_map::Entry,
};
use wgpu_types::{Extent3d, TextureDimension, TextureFormat};

pub struct UtilPlugin;
impl Plugin for UtilPlugin {
    fn build(&self, #[allow(unused)] app: &mut App) {
        #[cfg(not(feature = "client"))]
        app.init_asset::<Mesh>();
    }
}

/// Container for meshes used for headless environments. This can't be the regular `Mesh3d` as it is provided by `bevy_render`
#[cfg(not(feature = "client"))]
#[derive(Component, Clone, Debug, Default, Deref, DerefMut, Reflect, PartialEq, Eq)]
#[reflect(Component, Default)]
#[require(Transform)]
pub struct Mesh3d(pub Handle<Mesh>);

/// Bevy's `Aabb` type is provided by `bevy_render`, but we need it in a headless context, so this is a few copied parts of it.
#[cfg(not(feature = "client"))]
#[derive(Component, Clone, Copy, Debug, Default, Reflect, PartialEq)]
#[reflect(Component, Default, Debug, PartialEq)]
pub struct Aabb {
    pub center: Vec3A,
    pub half_extents: Vec3A,
}

#[cfg(not(feature = "client"))]
impl Aabb {
    #[inline]
    pub fn from_min_max(minimum: Vec3, maximum: Vec3) -> Self {
        let minimum = Vec3A::from(minimum);
        let maximum = Vec3A::from(maximum);
        let center = 0.5 * (maximum + minimum);
        let half_extents = 0.5 * (maximum - minimum);
        Self { center, half_extents }
    }

    #[inline]
    pub fn min(&self) -> Vec3A {
        self.center - self.half_extents
    }

    #[inline]
    pub fn max(&self) -> Vec3A {
        self.center + self.half_extents
    }
}

// This cursed thing removes boilerplate when dealing with testing related to asset loaders.

#[cfg(test)]
#[expect(dead_code)]
struct DummyLabeledAsset {
    asset: bevy::asset::ErasedLoadedAsset,
    handle: UntypedHandle,
}

/// Mirror of bevy_asset's private `ErasedAssetIndex`.
#[cfg(test)]
#[expect(dead_code)]
struct DummyErasedAssetIndex {
    index: bevy::asset::AssetIndex,
    type_id: core::any::TypeId,
}

#[cfg(test)]
#[expect(dead_code)]
struct DummyLoadContext<'a> {
    asset_server: &'a AssetServer,
    should_load_dependencies: bool,
    populate_hashes: bool,
    asset_path: AssetPath<'static>,
    dependencies: bevy::platform::collections::HashSet<DummyErasedAssetIndex>,
    /// Direct dependencies used by this loader.
    loader_dependencies:
        bevy::platform::collections::HashMap<AssetPath<'static>, bevy::asset::meta::AssetHash>,
    labeled_assets: Vec<DummyLabeledAsset>,
    label_to_asset_index:
        bevy::platform::collections::HashMap<atomicow::CowArc<'static, str>, usize>,
    asset_id_to_asset_index:
        bevy::platform::collections::HashMap<bevy::asset::UntypedAssetId, usize>,
}

/// Hacks a public version of `LoadContext::new()`.
#[cfg(test)]
pub(crate) fn create_load_context<'a>(
    asset_server: &'a AssetServer,
    asset_path: AssetPath<'static>,
    should_load_dependencies: bool,
    populate_hashes: bool,
) -> bevy::asset::LoadContext<'a> {
    let dummy = DummyLoadContext {
        asset_server,
        asset_path,
        populate_hashes,
        should_load_dependencies,
        dependencies: default(),
        loader_dependencies: default(),
        labeled_assets: default(),
        label_to_asset_index: default(),
        asset_id_to_asset_index: default(),
    };

    // SAFETY: DummyLoadContext (and its DummyLabeledAsset/DummyErasedAssetIndex fields) mirror the exact field types and order of
    // bevy_asset's private LoadContext (and LabeledAsset/ErasedAssetIndex), meaning they should match bits 1-1.
    // This must be re-checked against `bevy_asset/src/loader.rs` whenever Bevy is updated.
    unsafe { mem::transmute(dummy) }
}

/// Creates a simple [`AssetServer`] for tests.
#[cfg(test)]
pub(crate) fn create_test_asset_server() -> AssetServer {
    let mut builders = bevy::asset::io::AssetSourceBuilders::default();
    builders.init_default_source("assets", None);
    AssetServer::new(
        Arc::new(builders.build_sources(false, false)),
        bevy::asset::AssetServerMode::Unprocessed,
        false,
        default(),
    )
}

/// A little bit of code that retrieves and caches image size based on a texture name when loading level geometry.
#[derive(Debug, Default)]
pub(crate) struct TextureSizeCache<K> {
    #[cfg_attr(test, expect(unused))]
    map: HashMap<K, UVec2>,
}
impl<K: Eq + Hash + Clone + fmt::Debug + fmt::Display> TextureSizeCache<K> {
    /// If this cache already contains `texture`, return the cached size.
    /// Otherwise, try to load the texture by looking through all [`TrenchBroomConfig::texture_extensions`].
    #[cfg(not(test))]
    pub async fn entry(
        &mut self,
        texture: K,
        load_context: &mut LoadContext<'_>,
        config: &BspLoaderConfig,
    ) -> UVec2 {
        *match self.map.entry(texture.clone()) {
			Entry::Occupied(x) => x.into_mut(),
			Entry::Vacant(x) => x.insert('size_searcher: {
				for ext in &config.texture_extensions {
					match load_context
						.load_builder()
						.load_value::<Image>(config.material_root.join(format!("{texture}.{ext}")))
						.await
					{
						Ok(image) => break 'size_searcher image.take().size(),
						Err(LoadDirectError::LoadError { dependency: _, error }) if matches!(*error, AssetLoadError::AssetReaderError(_)) => {}
						Err(err) => {
							error!("Failed to get size for texture \"{texture}.{ext}\": {err}");
							break 'size_searcher UVec2::splat(1);
						}
					}
				}

				error!(
					"Failed to get size for texture {texture:?} looking for the following extensions: {:?}",
					config.texture_extensions,
				);
				UVec2::splat(1)
			}),
		}
    }

    /// For tests, loading an image from the immediate loader seems to hang indefinitely. Instead we can return a dummy value.
    #[expect(unused)]
    #[cfg(test)]
    pub async fn entry(
        &mut self,
        texture: K,
        load_context: &mut LoadContext<'_>,
        config: &BspLoaderConfig,
    ) -> UVec2 {
        UVec2::ONE
    }
}

pub const DEFAULT_MISSING_TEXTURE_SIZE: u32 = 32;

pub fn create_missing_texture() -> Image {
    create_missing_texture_sized(DEFAULT_MISSING_TEXTURE_SIZE, DEFAULT_MISSING_TEXTURE_SIZE)
}

pub fn create_missing_texture_sized(width: u32, height: u32) -> Image {
    let mut image = Image::new_fill(
        Extent3d { width, height, depth_or_array_layers: 1 },
        TextureDimension::D2,
        &[0, 0, 0, 255],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::all(),
    );

    // Top-left pink
    for x in 0..width / 2 {
        for y in 0..height / 2 {
            image.set_color_at(x, y, Color::linear_rgb(1., 0., 1.)).unwrap();
        }
    }

    // Bottom-right pink
    for x in width / 2..width {
        for y in height / 2..height {
            image.set_color_at(x, y, Color::linear_rgb(1., 0., 1.)).unwrap();
        }
    }

    image
}

pub trait BevyTrenchbroomCoordinateConversions {
    /// Converts from TrenchBroom:
    /// * Forward: X
    /// * Right: -Y
    /// * Up: Z
    ///
    /// To Bevy:
    /// * Forward: -Z
    /// * Right: X
    /// * Up: Y
    fn trenchbroom_to_bevy(self) -> Self;

    /// Converts from Bevy:
    /// * Forward: -Z
    /// * Right: X
    /// * Up: Y
    ///
    /// To TrenchBroom:
    /// * Forward: X
    /// * Right: -Y
    /// * Up: Z
    fn bevy_to_trenchbroom(self) -> Self;
}

impl BevyTrenchbroomCoordinateConversions for DVec3 {
    #[inline]
    fn trenchbroom_to_bevy(self) -> Self {
        Self { x: -self.y, y: self.z, z: -self.x }
    }

    #[inline]
    fn bevy_to_trenchbroom(self) -> Self {
        Self { x: -self.z, y: -self.x, z: self.y }
    }
}

impl BevyTrenchbroomCoordinateConversions for Vec3 {
    #[inline]
    fn trenchbroom_to_bevy(self) -> Self {
        Self { x: -self.y, y: self.z, z: -self.x }
    }

    #[inline]
    fn bevy_to_trenchbroom(self) -> Self {
        Self { x: -self.z, y: -self.x, z: self.y }
    }
}

impl BevyTrenchbroomCoordinateConversions for Quat {
    #[inline]
    fn trenchbroom_to_bevy(self) -> Self {
        let (x, y, z) =
            Vec3::from(Quat::to_euler(self, EulerRot::XYZ)).trenchbroom_to_bevy().into();
        Quat::from_euler(EulerRot::XYZ, x, y, z)
    }

    #[inline]
    fn bevy_to_trenchbroom(self) -> Self {
        let (x, y, z) =
            Vec3::from(Quat::to_euler(self, EulerRot::XYZ)).bevy_to_trenchbroom().into();
        Quat::from_euler(EulerRot::XYZ, x, y, z)
    }
}

pub(crate) trait AlmostEqual<T> {
    type Margin;
    fn almost_eq(self, other: T, margin: Self::Margin) -> bool;
}

impl AlmostEqual<f32> for f32 {
    type Margin = f32;
    fn almost_eq(self, other: f32, margin: Self::Margin) -> bool {
        (other - self).abs() < margin
    }
}
impl AlmostEqual<Vec3> for Vec3 {
    type Margin = f32;
    fn almost_eq(self, other: Vec3, margin: Self::Margin) -> bool {
        self.x.almost_eq(other.x, margin)
            && self.y.almost_eq(other.y, margin)
            && self.z.almost_eq(other.z, margin)
    }
}

impl AlmostEqual<f64> for f64 {
    type Margin = f64;
    fn almost_eq(self, other: f64, margin: Self::Margin) -> bool {
        (other - self).abs() < margin
    }
}
impl AlmostEqual<DVec3> for DVec3 {
    type Margin = f64;
    fn almost_eq(self, other: DVec3, margin: Self::Margin) -> bool {
        self.x.almost_eq(other.x, margin)
            && self.y.almost_eq(other.y, margin)
            && self.z.almost_eq(other.z, margin)
    }
}

impl AlmostEqual<Quat> for Quat {
    type Margin = f32;
    fn almost_eq(self, other: Quat, margin: Self::Margin) -> bool {
        self.x.almost_eq(other.x, margin)
            && self.y.almost_eq(other.y, margin)
            && self.z.almost_eq(other.z, margin)
            && self.w.almost_eq(other.w, margin)
    }
}

#[allow(unused)]
macro_rules! assert_almost_eq {
	($left:expr, $right:expr, $margin:expr) => {
		match ($left, $right, $margin) {
			(left, right, margin) => {
				if !left.almost_eq(right, margin) {
					panic!("assertion `left.almost_eq(right)` failed\n  left: {left}\n right: {right}");
				}
			}
		}
	};
	($left:expr, $right:expr, $margin:expr, $($arg:tt)+) => {
		match ($left, $right, $margin) {
			(left, right, margin) => {
				if !left.almost_eq(right, margin) {
					panic!($($arg)+);
				}
			}
		}
	};
}

pub trait ConvertZeroToOne {
    /// If this equals to zero, return it where it is one, created for use with division.
    fn convert_zero_to_one(self) -> Self;
}

impl ConvertZeroToOne for f32 {
    fn convert_zero_to_one(self) -> Self {
        if self == 0. { 1. } else { self }
    }
}

impl ConvertZeroToOne for Vec2 {
    fn convert_zero_to_one(self) -> Self {
        vec2(self.x.convert_zero_to_one(), self.y.convert_zero_to_one())
    }
}

pub trait IsSceneWorld {
    /// Shorthand for checking if there isn't an `AppTypeRegistry` resource (chosen somewhat arbitrarily).
    ///
    /// This is for component hooks, where if they are in a scene, they shouldn't fire.
    fn is_scene_world(&self) -> bool;
}
impl IsSceneWorld for DeferredWorld<'_> {
    fn is_scene_world(&self) -> bool {
        !self.contains_resource::<AppTypeRegistry>()
    }
}

/// Represents a type of Quake map file, whether a `.map` source file, or a compiled `.bsp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapFileType {
    Map,
    Bsp,
}

/// Holds a point, spot, or directional Bevy light.
#[cfg(feature = "client")]
#[derive(Debug, Clone)]
pub enum DynamicLight {
    Point(PointLight),
    Spot(SpotLight),
    Directional(DirectionalLight),
}
#[cfg(feature = "client")]
impl DynamicLight {
    /// Inserts whichever light component this is into an entity.
    pub fn insert(self, entity: &mut EntityWorldMut) {
        match self {
            Self::Point(light) => entity.insert(light),
            Self::Spot(light) => entity.insert(light),
            Self::Directional(light) => entity.insert(light),
        };
    }
}

/// `angles` is negative pitch, yaw, negative roll. Converts from degrees to radians. Assumes a Bevy coordinate space.
#[inline]
pub fn angles_to_quat_bevy(angles: Vec3) -> Quat {
    let pitch = -angles.x.to_radians();
    let yaw = angles.y.to_radians();
    let roll = -angles.z.to_radians();
    Quat::from_euler(EulerRot::YXZ, yaw, pitch, roll)
}

/// `mangle` is yaw, pitch, roll. Converts from degrees to radians.
///
/// NOTE: TrenchBroom docs dictate that this function should only be called when the entity classname begins with "light", otherwise "mangle" is a synonym for “angles”. Assumes a Bevy coordinate space.
#[inline]
pub fn mangle_to_quat_bevy(mangle: Vec3) -> Quat {
    let yaw = mangle.x.to_radians();
    let pitch = mangle.y.to_radians();
    let roll = mangle.z.to_radians();
    Quat::from_euler(EulerRot::YXZEx, yaw, pitch, roll)
}

/// `angle` is the rotation around the Y axis. Converts from degrees to radians. Assumes a Trenchbroom coordinate space.
/// # Special Values
/// - -1: Up (90° X axis)
/// - -2: Down (-90° X axis)
#[inline]
pub fn angle_to_quat_bevy(angle: f32) -> Quat {
    match angle {
        -1. => Quat::from_rotation_x(FRAC_PI_2),
        -2. => Quat::from_rotation_x(-FRAC_PI_2),
        angle => Quat::from_rotation_y(angle.to_radians()),
    }
}

/// The [`AssetServer`] for a loader to hand to hooks. The [`AssetServer`] owns its loaders, so a loader holding a clone of it is a cycle that never drops.
/// The world holds the only strong reference instead, and the loader a weak one.
#[derive(Clone)]
pub struct LoaderAssetServer(std::sync::Weak<AssetServer>);
impl LoaderAssetServer {
    /// The server, while its world is alive.
    pub fn get(&self) -> anyhow::Result<Arc<AssetServer>> {
        self.0.upgrade().ok_or_else(|| anyhow::anyhow!("the AssetServer's world is gone"))
    }
}
impl FromWorld for LoaderAssetServer {
    fn from_world(world: &mut World) -> Self {
        if !world.contains_resource::<HeldAssetServer>() {
            let server = world.resource::<AssetServer>().clone();
            world.insert_resource(HeldAssetServer(Arc::new(server)));
        }
        Self(Arc::downgrade(&world.resource::<HeldAssetServer>().0))
    }
}

/// The strong side of [`LoaderAssetServer`], dropped with the world.
#[derive(Resource)]
struct HeldAssetServer(Arc<AssetServer>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinate_conversions() {
        assert_eq!(Vec3::X.trenchbroom_to_bevy(), Vec3::NEG_Z);
        assert_eq!(Vec3::Y.trenchbroom_to_bevy(), Vec3::NEG_X);
        assert_eq!(Vec3::Z.trenchbroom_to_bevy(), Vec3::Y);

        assert_eq!(Vec3::X.bevy_to_trenchbroom(), Vec3::NEG_Y);
        assert_eq!(Vec3::Y.bevy_to_trenchbroom(), Vec3::Z);
        assert_eq!(Vec3::Z.bevy_to_trenchbroom(), Vec3::NEG_X);

        assert_eq!(Vec3::X.trenchbroom_to_bevy().bevy_to_trenchbroom(), Vec3::X);
        assert_eq!(Vec3::Y.trenchbroom_to_bevy().bevy_to_trenchbroom(), Vec3::Y);
        assert_eq!(Vec3::Z.trenchbroom_to_bevy().bevy_to_trenchbroom(), Vec3::Z);
    }

    #[test]
    fn rotation_property_to_quat() {
        const MARGIN: f32 = 0.0001;

        // angle
        assert_almost_eq!(angle_to_quat_bevy(0.) * Vec3::NEG_Z, Vec3::NEG_Z, MARGIN);
        assert_almost_eq!(angle_to_quat_bevy(90.) * Vec3::NEG_Z, Vec3::NEG_X, MARGIN);
        assert_almost_eq!(angle_to_quat_bevy(0.) * Vec3::Y, Vec3::Y, MARGIN);
        assert_almost_eq!(angle_to_quat_bevy(-1.) * Vec3::NEG_Z, Vec3::Y, MARGIN);
        assert_almost_eq!(angle_to_quat_bevy(-2.) * Vec3::NEG_Z, Vec3::NEG_Y, MARGIN);
        assert_almost_eq!(angle_to_quat_bevy(-2.) * Vec3::Y, Vec3::NEG_Z, MARGIN);

        // mangle
        assert_almost_eq!(mangle_to_quat_bevy(vec3(0., 0., 0.)) * Vec3::NEG_Z, Vec3::NEG_Z, MARGIN);
        assert_almost_eq!(mangle_to_quat_bevy(vec3(0., 0., 0.)) * Vec3::Y, Vec3::Y, MARGIN);

        assert_almost_eq!(
            mangle_to_quat_bevy(vec3(90., 0., 0.)) * Vec3::NEG_Z,
            Vec3::NEG_X,
            MARGIN
        );
        assert_almost_eq!(
            mangle_to_quat_bevy(vec3(0., -90., 0.)) * Vec3::NEG_Z,
            Vec3::NEG_Y,
            MARGIN
        );
        assert_almost_eq!(mangle_to_quat_bevy(vec3(0., 90., 0.)) * Vec3::NEG_Z, Vec3::Y, MARGIN);
        assert_almost_eq!(mangle_to_quat_bevy(vec3(0., 0., 90.)) * Vec3::Y, Vec3::NEG_X, MARGIN);

        // angles
        assert_almost_eq!(angles_to_quat_bevy(vec3(0., 0., 0.)) * Vec3::NEG_Z, Vec3::NEG_Z, MARGIN);
        assert_almost_eq!(angles_to_quat_bevy(vec3(0., 0., 0.)) * Vec3::Y, Vec3::Y, MARGIN);

        assert_almost_eq!(
            angles_to_quat_bevy(vec3(90., 0., 0.)) * Vec3::NEG_Z,
            Vec3::NEG_Y,
            MARGIN
        );
        assert_almost_eq!(
            angles_to_quat_bevy(vec3(0., 90., 0.)) * Vec3::NEG_Z,
            Vec3::NEG_X,
            MARGIN
        );
        assert_almost_eq!(angles_to_quat_bevy(vec3(0., 0., 90.)) * Vec3::Y, Vec3::X, MARGIN);
    }
}
