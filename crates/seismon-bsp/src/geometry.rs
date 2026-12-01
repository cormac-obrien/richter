use brush::Brush;
#[cfg(feature = "bsp")]
use bsp::BrushHullsAsset;
#[cfg(all(feature = "client", feature = "bsp"))]
use bsp::lighting::AnimatedLighting;

use crate::*;

pub struct GeometryPlugin;
impl Plugin for GeometryPlugin {
    fn build(&self, app: &mut App) {
        #[rustfmt::skip]
		app
			.init_asset::<BrushesAsset>()
		;
    }
}

/// Contains the brushes that a solid entity is made of.
#[derive(Component, Reflect, Debug, Clone)]
#[reflect(Component)]
#[require(Transform)]
pub enum Brushes {
    /// Brushes are stored directly in the component itself, useful if you need to dynamically edit brushes.
    ///
    /// NOTE: Dynamic brush mesh generation is not officially supported. ([see issue](https://github.com/Noxmore/bevy_trenchbroom/issues/25))
    Owned(BrushesAsset),
    /// Reads an asset instead for completely static geometry.
    Shared(Handle<BrushesAsset>),
    /// Used with the `BRUSHLIST` BSPX lump. Collision only.
    #[cfg(feature = "bsp")]
    Bsp(Handle<BrushHullsAsset>),
}

/// Component marking that a solid entity comes from a BSP and thus has local-space brush geometry. Not feature locked because the `add_convex_colliders` function would basically have to be duplicated.
/// This is kind of a hack because I don't feel like figuring out how to translate a brush.
#[derive(Component, Reflect, Clone)]
#[component(storage = "SparseSet")]
#[reflect(Component)]
pub struct LocalSpaceBrushes;

#[derive(Asset, Reflect, Debug, Clone)]
pub struct BrushesAsset(pub Vec<Brush>);
impl std::ops::Deref for BrushesAsset {
    type Target = [Brush];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Reflect, Debug, Clone, PartialEq, Eq)]
pub struct MapGeometryTexture {
    pub name: Option<String>,
    pub material: Handle<GenericMaterial>,
    #[cfg(all(feature = "client", feature = "bsp"))]
    pub lightmap: Option<Handle<AnimatedLighting>>,
    /// If the texture should be full-bright
    #[cfg(feature = "bsp")]
    pub flags: BspTexFlags,
}

/// Marker component that marks meshes as level geometry produced by brushes.
#[derive(Component, Reflect, Clone)]
#[reflect(Component)]
pub struct BrushGeometry;

/// Put on brush mesh entities whose texture is part of a Quake animated texture pair (`+0name` and `+aname`).
///
/// In Quake, faces show the other sequence while the owning entity's `frame` is non-zero, e.g. a pressed `func_button`.
/// Whatever owns the entity's frame should swap [`GenericMaterial3d`] between [`primary`](Self::primary) and
/// [`alternate`](Self::alternate) to emulate this.
#[derive(Component, Reflect, Debug, Clone)]
#[reflect(Component)]
pub struct AlternateTexture {
    /// The material the mesh was loaded with.
    pub primary: Handle<GenericMaterial>,
    /// The material of the other sequence.
    pub alternate: Handle<GenericMaterial>,
}
