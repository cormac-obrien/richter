use std::collections::HashSet;

use bevy_asset::{AssetId, Assets, Handle};
use bevy_billboard::BillboardTexture;
use bevy_ecs::{
    change_detection::Mut,
    component::Component,
    hierarchy::{ChildOf, Children},
    query::{Added, Changed},
    reflect::ReflectComponent,
    system::{Local, ParamSet, Query, Res},
};
use bevy_log::debug;
use bevy_mod_mdl::MdlSettings;
use bevy_reflect::Reflect;

use crate::{Sprite, SpriteFrame};

#[derive(Component, Reflect)]
#[reflect(Component)]
pub(crate) struct CalculatedSprSettings {
    animation: u32,
    sprite: Handle<Sprite>,
    cur_animation: u32,
}

impl From<Handle<Sprite>> for CalculatedSprSettings {
    fn from(sprite: Handle<Sprite>) -> Self {
        Self { animation: 0, sprite, cur_animation: 0 }
    }
}

/// Sprites which were spawned after their parent's settings last changed.
type NewlySpawned<'w, 's> = Query<
    'w,
    's,
    (&'static mut CalculatedSprSettings, &'static ChildOf),
    Added<CalculatedSprSettings>,
>;

pub(crate) fn propagate_spr_settings(
    // TODO: This will propagate the wrong mdl settings in case multiple exist
    changed: Query<(&MdlSettings, &Children), Changed<MdlSettings>>,
    mdl_settings: Query<&MdlSettings>,
    mut calculated: ParamSet<(NewlySpawned, Query<&mut CalculatedSprSettings>)>,
) {
    // TODO: We should share `MdlSettings` between mdls and sprs without this hack. Probably
    // separate skin and frame components.
    fn apply(new: &MdlSettings, mut calculated: Mut<CalculatedSprSettings>) {
        if calculated.animation != new.frame {
            calculated.animation = new.frame;
        }
    }

    for (calculated, ChildOf(parent)) in &mut calculated.p0() {
        if let Ok(new_settings) = mdl_settings.get(*parent) {
            apply(new_settings, calculated);
        }
    }

    let mut calculated = calculated.p1();
    for (new_settings, children) in &changed {
        for &child in children {
            if let Ok(calculated) = calculated.get_mut(child) {
                apply(new_settings, calculated);
            }
        }
    }
}

pub(crate) fn update_sprs(
    entities: Query<
        (&mut CalculatedSprSettings, &mut BillboardTexture),
        Changed<CalculatedSprSettings>,
    >,
    sprites: Res<Assets<Sprite>>,
    // Out-of-range frames that have already been logged.
    mut logged: Local<HashSet<(AssetId<Sprite>, u32)>>,
) {
    for (mut settings, mut texture) in entities {
        if settings.animation == settings.cur_animation {
            continue;
        }

        let sprite = sprites.get(&settings.sprite).expect("Missing spr");

        // Like Quake, an out-of-range frame falls back to 0. The requested frame is still recorded
        // so that it isn't retried (and logged) every time the settings change.
        let frame = sprite.frames.get(settings.animation as usize).or_else(|| {
            if logged.insert((settings.sprite.id(), settings.animation)) {
                let path = settings.sprite.path().map(|p| p.to_string()).unwrap_or_default();
                debug!("No such frame {} in {path}, using frame 0", settings.animation);
            }
            sprite.frames.first()
        });

        settings.cur_animation = settings.animation;

        match frame {
            Some(SpriteFrame::Static { frame }) => texture.0 = frame.image.clone(),
            Some(SpriteFrame::Animated { .. }) => todo!("Animated sprite frames"),
            None => {}
        }
    }
}
