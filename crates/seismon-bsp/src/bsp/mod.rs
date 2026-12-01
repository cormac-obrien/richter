#[cfg(feature = "client")]
pub mod lighting;
pub mod loader;

use brush::{BrushPlane, ConvexHull};
use config::{EmbeddedTextureLoadView, TextureLoadView};
use geometry::MapGeometryTexture;
#[cfg(feature = "client")]
use lighting::AnimatedLighting;
use loader::BspLoader;
use qmap::QuakeMapEntities;

use crate::{geometry::BrushesAsset, *};

pub struct BspPlugin;
impl Plugin for BspPlugin {
    fn build(&self, app: &mut App) {
        #[rustfmt::skip]
		app
			.init_asset::<BrushHullsAsset>()
			.init_asset::<Bsp>()
			.init_asset_loader::<BspLoader>()
		;

        #[cfg(feature = "client")]
        if !app.world().resource::<BspLoaderAssetServer>().config.no_bsp_lighting {
            app.add_plugins(lighting::BspLightingPlugin);
        }
    }
}

pub static GENERIC_MATERIAL_PREFIX: &str = "GenericMaterial_";
pub static TEXTURE_PREFIX: &str = "Texture_";

/// Quake level loaded from a `.bsp` file.
#[derive(Asset, Reflect, Debug)]
pub struct Bsp {
    pub embedded_textures: HashMap<String, BspEmbeddedTexture>,
    #[cfg(feature = "client")]
    pub lightmap: Option<Handle<AnimatedLighting>>,
    /// Irradiance volumes loaded from the BSP's light grids. Their light probes are spawned in model 0 (worldspawn).
    #[cfg(feature = "client")]
    pub irradiance_volumes: Vec<Handle<AnimatedLighting>>,
    /// Models for brush entities (world geometry).
    pub raw_models: Vec<BspModel>,
    pub models: Vec<Handle<WorldAsset>>,
    /// The source data this BSP's assets was created from.
    pub data: Arc<BspData>,
    /// The entities parsed from the map that was used to construct the scene.
    pub entities: QuakeMapEntities,
    /// The transform to apply to the models to convert them to Bevy's coordinate system.
    ///
    /// Models (including brushes and irradiance volume light probes) are in TrenchBroom/Quake space, so should be spawned under an entity with this transform.
    /// Irradiance volume directions are baked assuming this rotation, as Bevy samples them using world-space normals.
    pub transform: Transform,
}

/// One individual mesh of a [`BspModel`].
#[derive(Reflect, Debug)]
pub struct BspMesh {
    pub name: String,
    pub mesh: Handle<Mesh>,
    pub material: Handle<GenericMaterial>,
    /// The material of the other sequence if this is a Quake animated texture with an alternate. See [`AlternateTexture`](crate::geometry::AlternateTexture).
    pub alternate_material: Option<Handle<GenericMaterial>>,
    #[cfg(feature = "client")]
    pub lightmap: Option<Handle<AnimatedLighting>>,
}

/// Geometry and brushes of a `SolidClass` entity.
#[derive(Reflect, Debug)]
pub struct BspModel {
    /// Maps texture names to mesh handles.
    pub meshes: Vec<BspMesh>,

    /// If the BSP contains the `BRUSHLIST` BSPX lump, or supports built-in brushes, this will be [`Some`] containing a handle to the brushes for this model.
    pub brushes: Option<GenericBrushListHandle>,
}

/// Wrapper for a `Vec<`[`BrushHull`]`>` in an asset so that it can be easily referenced from other places without referencing the [`Bsp`] (such as in the [`Bsp`]'s scene).
#[derive(Asset, Reflect, Debug, Clone, Default)]
pub struct BrushHullsAsset(pub Vec<BrushHull>);

#[derive(Reflect, Debug)]
pub enum GenericBrushListHandle {
    Hulls(Handle<BrushHullsAsset>),
    Brushes(Handle<BrushesAsset>),
}

/// Like a [`Brush`](crate::brush::Brush), but only contains the hull geometry, no texture information.
#[derive(Reflect, Debug, Clone, Default)]
pub struct BrushHull {
    pub planes: Vec<BrushPlane>,
}

impl ConvexHull for BrushHull {
    #[inline]
    fn plane_count(&self) -> usize {
        self.planes.len()
    }

    #[inline]
    fn planes(&self) -> impl Iterator<Item = &BrushPlane> + Clone {
        self.planes.iter()
    }
}

/// A reference to a texture loaded from a BSP file. Stores the handle to the [`Image`], and to the [`GenericMaterial`] that will be applied to mesh entities.
#[derive(Reflect, Debug)]
pub struct BspEmbeddedTexture {
    pub image: Handle<Image>,
    pub material: Handle<GenericMaterial>,
}
