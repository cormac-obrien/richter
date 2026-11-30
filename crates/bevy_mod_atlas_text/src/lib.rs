//! # `bevy_mod_atlas_text`
//!
//! Text drawn glyph-by-glyph from a texture atlas, such as Quake's `conchars`. Each byte of the
//! text is used directly as the index into the atlas, so bytes with the high bit set select the
//! alternate (gold) half of a Quake-style 16x16 character sheet.
//!
//! Add [`AtlasTextPlugin`] and spawn entities with an [`AtlasText`] component.

use bevy::{
    asset::Handle,
    camera::visibility::VisibilitySystems,
    ecs::component::Component,
    image::TextureAtlasLayout,
    prelude::*,
    ui::{JustifyContent, UiRect, UiSystems, Val, widget::ImageNode},
};
use seismon_utils::{QStr, QString};

/// Spawns and updates the glyph entities of every [`AtlasText`].
pub struct AtlasTextPlugin;

impl Plugin for AtlasTextPlugin {
    fn build(&self, app: &mut App) {
        app.register_type::<AtlasTextLine>().register_type::<AtlasTextLines>().add_systems(
            PostUpdate,
            // Changed lines get new glyph entities, which must exist before UI layout and
            // visibility propagation or the line is blank for a frame. Every set is listed
            // as Bevy only orders most of them weakly with respect to each other.
            systems::update_atlas_text
                .before(UiSystems::Prepare)
                .before(UiSystems::Propagate)
                .before(UiSystems::Content)
                .before(UiSystems::Layout)
                .before(UiSystems::PostLayout)
                .before(UiSystems::Stack)
                .before(VisibilitySystems::VisibilityPropagate),
        );
    }
}

/// The layout of a Quake-style character sheet: a grid of `cols` x `rows` glyphs, each `glyph`
/// pixels in size.
pub fn grid_layout(glyph: UVec2, cols: u32, rows: u32) -> TextureAtlasLayout {
    TextureAtlasLayout::from_grid(glyph, cols, rows, None, None)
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
