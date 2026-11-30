use bevy::{asset::Handle, image::TextureAtlasLayout, prelude::*, ui::Val};

const GLYPH_WIDTH: usize = 8;
const GLYPH_HEIGHT: usize = 8;
const GLYPH_COLS: usize = 16;
const GLYPH_ROWS: usize = 16;
const SCALE: f32 = 2.;

#[derive(Resource, Reflect, Clone)]
pub struct Conchars {
    pub image: Handle<Image>,
    pub layout: Handle<TextureAtlasLayout>,
    pub glyph_size: [Val; 2],
}

impl FromWorld for Conchars {
    fn from_world(world: &mut World) -> Self {
        let assets = world.resource::<AssetServer>();
        Self {
            image: assets.load("gfx.wad#CONCHARS"),
            layout: assets.add(grid_layout(
                UVec2::new(GLYPH_WIDTH as _, GLYPH_HEIGHT as _),
                GLYPH_COLS as _,
                GLYPH_ROWS as _,
            )),
            glyph_size: [Val::Px(GLYPH_WIDTH as _) * SCALE, Val::Px(GLYPH_HEIGHT as _) * SCALE],
        }
    }
}

pub use bevy_mod_atlas_text::*;
