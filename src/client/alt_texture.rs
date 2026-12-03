//! Quake's alternate animated textures (`+aname` to `+jname`).
//!
//! Like `R_TextureAnimation`, brush faces whose texture has an alternate sequence show the other
//! sequence while the owning entity's `frame` is non-zero, e.g. a pressed `func_button`.

use bevy::{platform::collections::HashMap, prelude::*};
use bevy_mod_mdl::MdlSettings;
use seismon_bsp::{bevy_materialize::prelude::GenericMaterial3d, geometry::AlternateTexture};

/// Swaps the material of [`AlternateTexture`] meshes to match the frame of the entity that owns them.
///
/// Handles both entities whose frame changed and meshes that were just spawned, since brush model
/// meshes are spawned from a scene after the entity's frame is set.
pub fn apply_alternate_textures(
    mut commands: Commands,
    changed_frames: Query<(Entity, &MdlSettings), Changed<MdlSettings>>,
    added_meshes: Query<Entity, Added<AlternateTexture>>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    frames: Query<&MdlSettings>,
    meshes: Query<(&AlternateTexture, &GenericMaterial3d)>,
) {
    // Mesh entity -> whether it should use the alternate sequence.
    let mut use_alternate = HashMap::<Entity, bool>::default();

    for (root, settings) in &changed_frames {
        for mesh in children.iter_descendants(root) {
            if meshes.contains(mesh) {
                use_alternate.insert(mesh, settings.frame != 0);
            }
        }
    }

    for mesh in &added_meshes {
        let frame = parents
            .iter_ancestors(mesh)
            .find_map(|ancestor| frames.get(ancestor).ok())
            .map_or(0, |settings| settings.frame);
        use_alternate.insert(mesh, frame != 0);
    }

    for (mesh, alternate) in use_alternate {
        let Ok((textures, current)) = meshes.get(mesh) else { continue };
        let wanted = if alternate { &textures.alternate } else { &textures.primary };

        // `GenericMaterial3d` must be replaced rather than mutated in place, as replacing it is
        // what makes `bevy_materialize` apply the new material.
        if current.0 != *wanted {
            commands.entity(mesh).insert(GenericMaterial3d(wanted.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use seismon_bsp::bevy_materialize::prelude::GenericMaterial;

    use super::*;

    struct Setup {
        app: App,
        root: Entity,
        mesh: Entity,
        primary: Handle<GenericMaterial>,
        alternate: Handle<GenericMaterial>,
    }

    fn setup(frame: u32) -> Setup {
        let mut materials = Assets::<GenericMaterial>::default();
        let primary = materials.add(GenericMaterial::new(Handle::<StandardMaterial>::default()));
        let alternate = materials.add(GenericMaterial::new(Handle::<StandardMaterial>::default()));

        let mut app = App::new();
        // `GenericMaterial3d`'s replace hook reads the material assets.
        app.insert_resource(materials).add_systems(Update, apply_alternate_textures);

        let root = app.world_mut().spawn(MdlSettings { frame, skin: 0 }).id();
        // Brush meshes are children of the model scene's root, which is a child of the entity.
        let model = app.world_mut().spawn(ChildOf(root)).id();
        let mesh = app
            .world_mut()
            .spawn((
                ChildOf(model),
                GenericMaterial3d(primary.clone()),
                AlternateTexture { primary: primary.clone(), alternate: alternate.clone() },
            ))
            .id();

        Setup { app, root, mesh, primary, alternate }
    }

    fn material(app: &App, mesh: Entity) -> Handle<GenericMaterial> {
        app.world().get::<GenericMaterial3d>(mesh).unwrap().0.clone()
    }

    #[test]
    fn spawned_mesh_follows_existing_frame() {
        let Setup { mut app, mesh, alternate, .. } = setup(1);
        app.update();
        assert_eq!(material(&app, mesh), alternate);
    }

    #[test]
    fn frame_changes_swap_material() {
        let Setup { mut app, root, mesh, primary, alternate } = setup(0);
        app.update();
        assert_eq!(material(&app, mesh), primary);

        app.world_mut().get_mut::<MdlSettings>(root).unwrap().frame = 1;
        app.update();
        assert_eq!(material(&app, mesh), alternate);

        app.world_mut().get_mut::<MdlSettings>(root).unwrap().frame = 0;
        app.update();
        assert_eq!(material(&app, mesh), primary);
    }
}
