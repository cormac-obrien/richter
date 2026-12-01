use crate::{
    class::builtin::{read_rotation_from_entity, read_translation_from_entity},
    fgd::{TargetDestination, TargetSource},
};
use bevy::asset::io::AssetSourceId;
#[cfg(feature = "bsp")]
use bsp::GENERIC_MATERIAL_PREFIX;
use std::path::Path;

use super::*;

impl BspLoaderConfig {
    /// Creates a new TrenchBroom config. It is recommended to use this over [`TrenchBroomConfig::default`]
    pub fn new(name: impl Into<String>) -> Self {
        Self::default().name(name)
    }

    /// Inserts a new texture to auto-remove.
    pub fn auto_remove_texture(mut self, texture: impl ToString) -> Self {
        self.auto_remove_textures.insert(texture.to_string());
        self
    }

    /// Excludes "\*_normal", "\*_mr" (Metallic and roughness), "\*_emissive", and "\*_depth".
    pub fn default_texture_exclusions() -> Vec<String> {
        vec!["*_normal".into(), "*_mr".into(), "*_emissive".into(), "*_depth".into()]
    }

    /// (See documentation on [`TrenchBroomConfig::face_tags`])
    pub fn empty_face_tag() -> TrenchBroomTag {
        TrenchBroomTag::new("empty", "__TB_empty")
            .attributes([TrenchBroomTagAttribute::Transparent])
    }

    #[cfg(feature = "bsp")]
    pub fn default_compute_lightmap_settings() -> ComputeLightmapSettings {
        ComputeLightmapSettings { special_lighting_color: [75; 3], ..default() }
    }

    pub fn pre_scene_spawn_hook(
        mut self,
        provider: impl FnOnce(Arc<SpawnFn>) -> Arc<SpawnFn>,
    ) -> Self {
        self.pre_scene_spawn_hook.set(provider);
        self
    }

    /// - Names the entity based on the classname, and `targetname` if the property exists.
    /// - Handles [`TrenchBroomConfig::global_transform_application`]
    pub fn default_pre_scene_spawn_hook(view: &mut QuakeClassSpawnView) -> anyhow::Result<()> {
        let classname = view.src_entity.classname()?.to_string();

        let mut ent = view.world.entity_mut(view.entity);

        ent.insert(Name::new(
            view.src_entity
                .get::<String>("targetname")
                .map(|name| format!("{classname} ({name})"))
                .unwrap_or(classname),
        ));

        // We make sure this class doesn't derive from transform to avoid doing this twice,
        // and we make sure this entity doesn't already have a Transform, in case someone wants to override
        // it with by prepending this hook.
        if view.tb_config.global_transform_application
            && !view.class.info.derives_from::<Transform>()
            && !ent.contains::<Transform>()
        {
            ent.insert(Transform {
                translation: read_translation_from_entity(view.src_entity)?,
                rotation: read_rotation_from_entity(view.src_entity)?,
                scale: Vec3::ONE,
            });
        }

        if view.tb_config.global_target_application
            && !view.class.info.contains_property_type(TargetDestination::PROPERTY_TYPE)
            && !view.class.info.contains_property_type(TargetSource::PROPERTY_TYPE)
        {
            if let Ok(targetname) = view.src_entity.get::<TargetSource>("targetname")
                && !ent.contains::<Targetable>()
            {
                ent.insert(Targetable { targetname });
            }

            if let Ok(target) = view.src_entity.get::<TargetDestination>("target")
                && !ent.contains::<Target>()
            {
                ent.insert(Target { target });
            }

            if let Ok(killtarget) = view.src_entity.get::<TargetDestination>("killtarget")
                && !ent.contains::<KillTarget>()
            {
                ent.insert(KillTarget { killtarget });
            }
        }

        Ok(())
    }

    pub fn post_scene_spawn_hook(
        mut self,
        provider: impl FnOnce(Arc<SpawnFn>) -> Arc<SpawnFn>,
    ) -> Self {
        self.post_scene_spawn_hook.set(provider);
        self
    }

    /// - If the entity is a brush entity, rotation is reset.
    /// - Adds [`Visibility`] and [`Transform`] components if they aren't in the entity, as it is needed to clear up warnings for child meshes.
    /// - Adds [`GenericMaterial3d`]s.
    pub fn default_post_scene_spawn_hook(view: &mut QuakeClassSpawnView) -> anyhow::Result<()> {
        let classname = view.src_entity.classname()?.to_string();

        let mut ent = view.world.entity_mut(view.entity);

        if !ent.contains::<Transform>() {
            ent.insert(Transform::IDENTITY);
        }

        #[cfg(feature = "client")]
        if !ent.contains::<Visibility>() {
            ent.insert(Visibility::default());
        }

        // For things like doors where the `angles` property means open direction.
        if let Some(transform) = view.world.entity(view.entity).get::<Transform>().copied()
            && view.class_map.get(classname.as_str()).map(|class| class.info.ty.is_solid())
                == Some(true)
        {
            for mesh_view in view.meshes.iter() {
                let mut mesh_entity = view.world.entity_mut(mesh_view.entity);
                let Some(mut mesh_transform) = mesh_entity.get_mut::<Transform>() else { continue };

                mesh_transform.rotation = transform.rotation.inverse();
            }
        }

        for mesh_view in view.meshes.iter() {
            view.world
                .entity_mut(mesh_view.entity)
                .insert(GenericMaterial3d(mesh_view.texture.material.clone()));
        }

        Ok(())
    }

    #[cfg(feature = "bsp")]
    pub fn load_embedded_texture_fn(
        mut self,
        provider: impl FnOnce(Arc<LoadEmbeddedTextureFn>) -> Arc<LoadEmbeddedTextureFn>,
    ) -> Self {
        self.load_embedded_texture.set(provider);
        self
    }
    #[cfg(feature = "bsp")]
    pub fn default_load_embedded_texture<'a>(
        #[allow(unused_mut)] mut view: EmbeddedTextureLoadView<'a, '_>,
    ) -> BoxedFuture<'a, Handle<GenericMaterial>> {
        Box::pin(async move {
            #[cfg(feature = "client")]
            let mut material = StandardMaterial {
                base_color_texture: Some(view.image_handle.clone()),
                perceptual_roughness: 1.,
                ..default()
            };

            #[cfg(feature = "client")]
            if let Some(alpha_mode) = view.alpha_mode {
                material.alpha_mode = alpha_mode;
            }

            // Set here rather than relying on `CorePlugin::set_lightmap_exposure` patching it after the material is added:
            // the render world can extract the material with the default exposure first, and the later modification
            // doesn't reliably reach it, leaving lightmapped meshes looking unlit.
            #[cfg(feature = "client")]
            if let Some(exposure) = view.tb_config().lightmap_exposure {
                material.lightmap_exposure = exposure;
            }

            #[cfg(feature = "client")]
            let generic_material =
                match special_textures::load_special_texture(&mut view, &material) {
                    Some(v) => v,
                    None => GenericMaterial {
                        handle: view.add_material(material).into(),
                        properties: default(),
                    },
                };

            #[cfg(not(feature = "client"))]
            let generic_material = GenericMaterial::default();

            view.parent_view.load_context.add_labeled_asset(
                format!("{GENERIC_MATERIAL_PREFIX}{}", view.name),
                generic_material,
            )
        })
    }

    pub fn load_loose_texture_fn(
        mut self,
        provider: impl FnOnce(Arc<LoadLooseTextureFn>) -> Arc<LoadLooseTextureFn>,
    ) -> Self {
        self.load_loose_texture.set(provider);
        self
    }
    /// Tries to load a [`GenericMaterial`] with the [`generic_material_extensions`](Self::generic_material_extensions), as a fallback tries [`texture_extensions`](Self::texture_extensions).
    pub fn default_load_loose_texture<'a>(
        view: TextureLoadView<'a, '_>,
    ) -> BoxedFuture<'a, Handle<GenericMaterial>> {
        Box::pin(async move {
            let source = view.load_context.path().source().clone_owned();

            // Search for material files
            for ext in &view.tb_config().generic_material_extensions {
                let path = view.tb_config().material_root.join(format!("{}.{}", view.name, ext));

                if view.tb_config().asset_exists(view.asset_server, &source, &path).await {
                    // We found one, let's load it!
                    return view.load_context.load(AssetPath::from_path(&path).with_source(source));
                }
            }

            // None found, look for image files

            for ext in &view.tb_config().texture_extensions {
                let path = view.tb_config().material_root.join(format!("{}.{}", view.name, ext));

                if view.tb_config().asset_exists(view.asset_server, &source, &path).await {
                    #[cfg(feature = "client")]
                    let image = view
                        .load_context
                        .load::<Image>(AssetPath::from_path(&path).with_source(source));
                    #[cfg(feature = "client")]
                    let material = (view.tb_config().image_material_loader.material)(image);
                    #[cfg(feature = "client")]
                    let material_handle = material
                        .add_labeled_asset(view.load_context, format!("Material_{}", view.name));

                    return view.load_context.add_labeled_asset(
                        format!("GenericMaterial_{}", view.name),
                        GenericMaterial {
                            #[cfg(feature = "client")]
                            handle: material_handle,
                            properties: (view.tb_config().image_material_loader.properties)(),
                        },
                    );
                }
            }

            error!(
                "Failed to find a texture \"{}\" with the GenericMaterial extension(s) {:?} or the image extension(s) {:?}",
                view.name,
                view.tb_config().generic_material_extensions,
                view.tb_config().texture_extensions
            );
            view.tb_server.missing_material.read().clone()
        })
    }

    /// Returns a copy of [`Self::entity_scale_expression`], replacing all instances of "%%scale%%" with this config's scale.
    pub fn get_entity_scale_expression(&self) -> Option<String> {
        self.entity_scale_expression
            .as_ref()
            .map(|s| s.replace("%%scale%%", &self.scale.to_string()))
    }

    /// Converts from a z-up coordinate space to a y-up coordinate space, and scales everything down by this config's scale.
    pub fn to_bevy_space(&self, vec: Vec3) -> Vec3 {
        vec.trenchbroom_to_bevy() / self.scale
    }

    /// Converts from a z-up coordinate space to a y-up coordinate space, and scales everything down by this config's scale.
    pub fn to_bevy_space_f64(&self, vec: DVec3) -> DVec3 {
        vec.trenchbroom_to_bevy() / self.scale as f64
    }

    /// The opposite of [`Self::to_bevy_space`], converts from a y-up coordinate space to z-up, and scales everything up by this config's scale.
    pub fn from_bevy_space(&self, vec: Vec3) -> Vec3 {
        vec.bevy_to_trenchbroom() * self.scale
    }

    /// The opposite of [`Self::to_bevy_space_f64`], converts from a y-up coordinate space to z-up, and scales everything up by this config's scale.
    pub fn from_bevy_space_f64(&self, vec: DVec3) -> DVec3 {
        vec.bevy_to_trenchbroom() * self.scale as f64
    }

    pub async fn asset_exists(
        &self,
        asset_server: &AssetServer,
        source: &AssetSourceId<'_>,
        path: &Path,
    ) -> bool {
        if let Some(manifest) = &self.asset_manifest {
            return manifest.file_set().contains(path);
        }

        asset_server
            .get_source(source)
            .expect("Could not find asset source")
            .reader()
            .read(path)
            .await
            .is_ok()
    }
    pub fn default_quake2_surface_flags() -> Vec<BitFlag> {
        vec![
            BitFlag::new(
                "light",
                Some("Emit light from the surface, brightness is specified in the 'value' field"),
            ),
            BitFlag::new("slick", Some("The surface is slippery")),
            BitFlag::new(
                "sky",
                Some(
                    "The surface is sky, the texture will not be drawn, but the background sky box is used instead",
                ),
            ),
            BitFlag::new("warp", Some("The surface warps (like water textures do)")),
            BitFlag::new("trans33", Some("The surface is 33% transparent")),
            BitFlag::new("trans66", Some("The surface is 66% transparent")),
            BitFlag::new(
                "flowing",
                Some("The texture wraps in a downward 'flowing' pattern (warp must also be set)"),
            ),
            BitFlag::new("nodraw", Some("Used for non-fixed-size brush triggers and clip brushes")),
            BitFlag::new("hint", Some("Make a primary bsp splitter")),
            BitFlag::new("skip", Some("Completely ignore, allowing non-closed brushes")),
        ]
    }

    pub fn default_quake2_content_flags() -> Vec<BitFlag> {
        vec![
            BitFlag::new("solid", Some("Default for all brushes")),
            BitFlag::new("window", Some("Brush is a window (not really used)")),
            BitFlag::new("aux", Some("Unused by the engine")),
            BitFlag::new("lava", Some("The brush is lava")),
            BitFlag::new("slime", Some("The brush is slime")),
            BitFlag::new("water", Some("The brush is water")),
            BitFlag::new("mist", Some("The brush is non-solid")),
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::Unused,
            BitFlag::new(
                "playerclip",
                Some("Player cannot pass through the brush (other things can)"),
            ),
            BitFlag::new(
                "monsterclip",
                Some("Monster cannot pass through the brush (player and other things can)"),
            ),
            BitFlag::new("current_0", Some("Brush has a current in direction of 0 degrees")),
            BitFlag::new("current_90", Some("Brush has a current in direction of 90 degrees")),
            BitFlag::new("current_180", Some("Brush has a current in direction of 180 degrees")),
            BitFlag::new("current_270", Some("Brush has a current in direction of 270 degrees")),
            BitFlag::new("current_up", Some("Brush has a current in the up direction")),
            BitFlag::new("current_dn", Some("Brush has a current in the down direction")),
            BitFlag::new(
                "origin",
                Some("Special brush used for specifying origin of rotation for rotating brushes"),
            ),
            BitFlag::new("monster", Some("Purpose unknown")),
            BitFlag::new("corpse", Some("Purpose unknown")),
            BitFlag::new("detail", Some("Detail brush")),
            BitFlag::new("translucent", Some("Use for opaque water that does not block vis")),
            BitFlag::new(
                "ladder",
                Some(
                    "Brushes with this flag allow a player to move up and down a vertical surface",
                ),
            ),
        ]
    }
}
