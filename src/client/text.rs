use bevy::{
    asset::Handle,
    ecs::component::Component,
    image::TextureAtlasLayout,
    ui::{JustifyContent, UiRect, Val, widget::ImageNode},
};
use seismon_utils::{QStr, QString};

use bevy::prelude::*;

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
            layout: assets.add(TextureAtlasLayout::from_grid(
                UVec2::new(GLYPH_WIDTH as _, GLYPH_HEIGHT as _),
                GLYPH_COLS as _,
                GLYPH_ROWS as _,
                None,
                None,
            )),
            glyph_size: [Val::Px(GLYPH_WIDTH as _) * SCALE, Val::Px(GLYPH_HEIGHT as _) * SCALE],
        }
    }
}

/// Text drawn with the alternate (gold) half of conchars, like `M_Print`.
pub fn gold_text(text: &str) -> QString {
    QStr::from(&text.bytes().map(|b| b | 0x80).collect::<Vec<_>>()[..]).into_owned()
}

#[derive(Component, Debug)]
#[require(Node)]
pub struct AtlasText {
    pub text: QString,
    pub image: ImageNode,
    pub line_padding: UiRect,
    pub layout: Handle<TextureAtlasLayout>,
    pub glyph_size: (Val, Val),
    pub justify: JustifyContent,
}

#[derive(Component, Reflect, Debug)]
#[reflect(Component)]
#[relationship(relationship_target = AtlasTextLines)]
pub struct AtlasTextLine {
    #[relationship]
    text: Entity,
}

#[derive(Component, Reflect, Debug)]
#[reflect(Component)]
#[relationship_target(relationship = AtlasTextLine, linked_spawn)]
pub struct AtlasTextLines(Vec<Entity>);

/// The parts of an [`AtlasText`] other than its text, which affect how its lines are spawned.
#[derive(PartialEq)]
struct LineStyle {
    image: Handle<Image>,
    color: Color,
    layout: Handle<TextureAtlasLayout>,
    glyph_size: (Val, Val),
    line_padding: UiRect,
    justify: JustifyContent,
}

impl From<&AtlasText> for LineStyle {
    fn from(text: &AtlasText) -> Self {
        Self {
            image: text.image.image.clone(),
            color: text.image.color,
            layout: text.layout.clone(),
            glyph_size: text.glyph_size,
            line_padding: text.line_padding,
            justify: text.justify,
        }
    }
}

/// The lines that have been spawned for an [`AtlasText`].
#[derive(Component)]
pub struct SpawnedLines {
    style: LineStyle,
    /// The text of each line, and its entity.
    lines: Vec<(Vec<u8>, Entity)>,
}

/// Spawns a line of glyphs as the last child of `parent`, which must have [`AtlasTextLines`] (or
/// be about to get them). The line's text isn't spawned: use [`fill_line`].
pub fn spawn_line(commands: &mut Commands, parent: Entity, style: &AtlasText) -> Entity {
    commands
        .spawn((
            Node {
                flex_direction: FlexDirection::Row,
                min_height: style.glyph_size.1,
                width: Val::Percent(100.),
                flex_wrap: FlexWrap::Wrap,
                padding: style.line_padding,
                justify_content: style.justify,
                ..Default::default()
            },
            AtlasTextLine { text: parent },
            ChildOf(parent),
        ))
        .id()
}

/// Replaces the glyphs of a line from [`spawn_line`] with `text`.
pub fn fill_line(commands: &mut Commands, line: Entity, style: &AtlasText, text: &[u8]) {
    commands.entity(line).despawn_related::<Children>().with_children(|commands| {
        for &chr in text {
            let node = Node {
                width: style.glyph_size.0,
                height: style.glyph_size.1,
                ..Default::default()
            };

            if chr.is_ascii_whitespace() {
                commands.spawn(node);
            } else {
                commands.spawn((
                    ImageNode {
                        texture_atlas: Some(TextureAtlas {
                            layout: style.layout.clone(),
                            index: chr as usize,
                        }),
                        ..style.image.clone()
                    },
                    node,
                ));
            }
        }
    });
}

pub mod systems {
    use bevy::prelude::*;

    use super::{AtlasText, LineStyle, SpawnedLines, fill_line, spawn_line};

    /// Spawns the glyphs of changed [`AtlasText`]s, only replacing the lines that differ.
    pub fn update_atlas_text(
        mut commands: Commands,
        mut texts: Query<(Entity, &AtlasText, Option<&mut SpawnedLines>), Changed<AtlasText>>,
    ) {
        for (entity, text, spawned) in &mut texts {
            match spawned {
                Some(mut spawned) => {
                    let style = LineStyle::from(text);
                    // A different style means that every line must be spawned again.
                    if spawned.style != style {
                        spawned.style = style;
                        for (_, line) in spawned.lines.drain(..) {
                            commands.entity(line).despawn();
                        }
                    }
                    sync_lines(&mut commands, entity, text, &mut spawned.lines);
                }
                None => {
                    let mut spawned = SpawnedLines { style: text.into(), lines: Vec::new() };
                    sync_lines(&mut commands, entity, text, &mut spawned.lines);
                    commands.entity(entity).insert(spawned);
                }
            }
        }
    }

    fn sync_lines(
        commands: &mut Commands,
        entity: Entity,
        text: &AtlasText,
        spawned: &mut Vec<(Vec<u8>, Entity)>,
    ) {
        let mut count = 0;
        for line in text.text.lines() {
            match spawned.get_mut(count) {
                Some((old, line_entity)) => {
                    if old[..] != line.raw[..] {
                        fill_line(commands, *line_entity, text, &line.raw);
                        old.clear();
                        old.extend_from_slice(&line.raw);
                    }
                }
                None => {
                    let line_entity = spawn_line(commands, entity, text);
                    fill_line(commands, line_entity, text, &line.raw);
                    spawned.push((line.raw.to_vec(), line_entity));
                }
            }
            count += 1;
        }

        for (_, line) in spawned.drain(count..) {
            commands.entity(line).despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gold_text_sets_high_bit() {
        assert_eq!(&*gold_text("Ab").raw, &[b'A' | 0x80, b'b' | 0x80]);
    }
}
