use bevy_asset::{Assets, Handle};
use bevy_ecs::{
    change_detection::Mut,
    component::Component,
    hierarchy::{ChildOf, Children},
    query::{Added, Changed},
    reflect::ReflectComponent,
    system::{ParamSet, Query, Res},
};
use bevy_log::error;
use bevy_mod_billboard::BillboardTexture;
use bevy_mod_mdl::MdlSettings;
use bevy_reflect::Reflect;

use crate::{Sprite, SpriteFrame};

#[derive(Component, Reflect)]
#[reflect(Component)]
pub(crate) struct CalculatedSprSettings {
    animation: u8,
    sprite: Handle<Sprite>,
    cur_animation: u8,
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
) {
    for (mut settings, mut texture) in entities {
        if settings.animation == settings.cur_animation {
            continue;
        }

        let sprite = sprites.get(&settings.sprite).expect("Missing spr");

        'set_anim: {
            if settings.animation != settings.cur_animation {
                let Some(frame) = sprite.frames.get(settings.animation as usize) else {
                    error!("Missing animation {}", settings.animation);
                    break 'set_anim;
                };

                settings.cur_animation = settings.animation;

                match frame {
                    SpriteFrame::Static { frame } => texture.0 = frame.image.clone(),
                    SpriteFrame::Animated { .. } => todo!("Animated sprite frames"),
                }
            }
        }
    }
}
