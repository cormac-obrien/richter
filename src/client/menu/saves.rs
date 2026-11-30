//! The save and load screens, opened by `save` and `load` without a name (see
//! [`crate::client::saves`]).
//!
//! Both list the saves, newest first, with the screenshot of the selected save. The save screen
//! also has a row at the top for typing the name of a new save.

use std::path::PathBuf;

use bevy::{
    asset::{AssetServer, Assets, Handle, LoadState, RenderAssetUsages},
    camera::visibility::Visibility,
    ecs::{
        component::Component,
        hierarchy::ChildOf,
        message::{MessageWriter, Messages},
        name::Name,
        query::{With, Without},
        resource::Resource,
        system::{Commands, Query, Res, ResMut, Single, SystemParam},
        world::World,
    },
    image::Image,
    input::{
        ButtonInput, ButtonState,
        keyboard::{KeyCode, KeyboardInput},
    },
    platform::collections::HashMap,
    state::state::{NextState, State},
    time::{Real, Time},
    ui::{Display, JustifyContent, Node, PositionType, UiRect, Val, widget::ImageNode},
};
use seismon_utils::{QStr, QString, write_if_neq};

use crate::{
    client::{
        ClientCommands, ClientRoot, Connection,
        console::ForwardCmds,
        input::{
            InputFocus,
            game::{AnyInput, Binding, BindingValidState, GameInput},
            systems::{InputMessageReader, binding_commands},
        },
        menu::{
            MenuPage,
            render::{MenuRoot, MenuSounds, caret_glyph},
        },
        saves::{
            LastSave, PendingSaveScreenshot, SaveList, commit_load, commit_save, save_list_path,
            screenshot_path, write_screenshot,
        },
        sound::MixerMessage,
        text::{AtlasText, Conchars, gold_text},
        ui::{GLYPH_SIZE, NativeSize, abs_rect, px, ui_image, ui_text},
    },
    common::console::{ConsoleInput, ConsolePrint, to_terminal_key},
};

/// The size of the canvas, as for the menu.
const CANVAS_WIDTH: f32 = 320.;
const CANVAS_HEIGHT: f32 = 200.;
/// The y position of the title.
const TITLE_TOP: f32 = 4.;
/// The position of the first row.
const ROW_LEFT: f32 = 16.;
const ROW_TOP: f32 = 32.;
/// The number of rows shown at once. The list scrolls to keep the selected row shown.
const VISIBLE_ROWS: usize = 9;
/// The longest name shown, in characters.
const MAX_ROW_LEN: usize = ((CANVAS_WIDTH - 2. * ROW_LEFT) / GLYPH_SIZE) as usize;
/// The width of the rows, in Quake pixels. Glyphs are laid out in whole UI pixels, so a row exactly
/// as wide as its text can be a pixel too narrow and wrap its last glyph. Rows have room for more
/// than [`MAX_ROW_LEN`] glyphs instead.
const ROW_WIDTH: f32 = CANVAS_WIDTH - ROW_LEFT;
/// The position and size of the screenshot of the selected save, below the rows.
const PREVIEW_RECT: (f32, f32, f32, f32) = (96., 112., 128., 72.);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveScreenMode {
    Load,
    Save,
}

impl SaveScreenMode {
    fn title_path(self) -> &'static str {
        match self {
            Self::Load => "gfx/p_load.lmp",
            Self::Save => "gfx/p_save.lmp",
        }
    }
}

/// The state of the save or load screen, while it's open.
#[derive(Resource)]
pub struct SaveScreen {
    mode: SaveScreenMode,
    list: Handle<SaveList>,
    /// The selected row. In the save screen, row 0 is the new save.
    selected: usize,
    /// The name of the new save, in the save screen.
    name: ConsoleInput,
    /// The screenshots of the saves, loaded as they are selected.
    screenshots: HashMap<PathBuf, Handle<Image>>,
    /// The screenshot for the new save, in the save screen.
    pending_screenshot: Option<Handle<Image>>,
}

/// A row of the save or load screen, from the top of the visible rows.
#[derive(Component, Debug, Clone, Copy)]
pub(crate) struct SaveScreenRow(usize);

#[derive(Component, Debug)]
pub(crate) struct SaveScreenCanvas;

#[derive(Component, Debug)]
pub(crate) struct SaveScreenTitle;

#[derive(Component, Debug)]
pub(crate) struct SaveScreenPreview;

/// A row that is shown in the screen.
enum Row<'a> {
    /// The new save, in the save screen.
    New,
    /// A save, by file name.
    Save { name: &'a str, file_name: &'a str, path: PathBuf },
    /// There are no saves to load.
    Empty,
}

impl SaveScreen {
    /// The rows of the screen.
    fn rows<'a>(&self, list: Option<&'a SaveList>) -> Vec<Row<'a>> {
        let new = (self.mode == SaveScreenMode::Save).then_some(Row::New);
        let saves = list.into_iter().flat_map(|list| &list.saves).map(|save| Row::Save {
            name: save.name(),
            file_name: &save.file_name,
            path: save.path(),
        });

        let rows = new.into_iter().chain(saves).collect::<Vec<_>>();
        if rows.is_empty() { vec![Row::Empty] } else { rows }
    }

    /// The screenshot of `save`, loading it if it hasn't been loaded since the screen was opened.
    fn screenshot(&mut self, assets: &AssetServer, save: PathBuf) -> Handle<Image> {
        self.screenshots
            .entry(save)
            .or_insert_with_key(|save| {
                let path = screenshot_path(save);
                let handle = assets.load(path.clone());
                // The save may have been overwritten since the screenshot was last loaded.
                if is_done(assets.get_load_state(&handle)) {
                    assets.reload(path);
                }
                handle
            })
            .clone()
    }
}

/// Whether loading has finished, successfully or not.
fn is_done(state: Option<LoadState>) -> bool {
    matches!(state, Some(LoadState::Loaded | LoadState::Failed(_)))
}

/// Opens the save or load screen.
pub fn open_save_screen(world: &mut World, mode: SaveScreenMode) {
    let assets = world.resource::<AssetServer>().clone();
    let list_path = save_list_path();
    let list = assets.load::<SaveList>(list_path.clone());
    // The saves may have changed since the list was last loaded.
    if is_done(assets.get_load_state(&list)) {
        assets.reload(list_path);
    }

    let pending_screenshot = match mode {
        SaveScreenMode::Save => world
            .get_resource::<PendingSaveScreenshot>()
            .map(|screenshot| Image {
                // Screenshots are only kept on the CPU, but the preview needs it on the GPU.
                asset_usage: RenderAssetUsages::default(),
                ..screenshot.0.clone()
            })
            .map(|image| world.resource_mut::<Assets<Image>>().add(image)),
        SaveScreenMode::Load => None,
    };

    let name = match ConsoleInput::with_prompt("", Default::default()) {
        Ok(name) => name,
        Err(e) => {
            bevy::log::error!("Can't open the save screen: {e}");
            return;
        }
    };

    world.insert_resource(SaveScreen {
        mode,
        list,
        selected: 0,
        name,
        screenshots: HashMap::default(),
        pending_screenshot,
    });
    // Not `set`: when opened from the menu, re-entering it would run `OnExit(InputFocus::Menu)`,
    // which goes back to the main page.
    world.resource_mut::<NextState<InputFocus>>().set_if_different(InputFocus::Menu);
    world.resource_mut::<NextState<MenuPage>>().set(MenuPage::Saves);
}

pub(crate) mod systems {
    use super::*;

    pub fn spawn_save_screen_ui(
        mut commands: Commands,
        root: Single<bevy::ecs::entity::Entity, With<MenuRoot>>,
        conchars: Res<Conchars>,
    ) {
        let canvas = commands
            .spawn((
                Name::new("save screen canvas"),
                SaveScreenCanvas,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Percent(50.),
                    top: Val::Percent(50.),
                    margin: UiRect {
                        left: px(-CANVAS_WIDTH / 2.),
                        top: px(-CANVAS_HEIGHT / 2.),
                        ..Default::default()
                    },
                    width: px(CANVAS_WIDTH),
                    height: px(CANVAS_HEIGHT),
                    display: Display::None,
                    ..Default::default()
                },
                ChildOf(*root),
            ))
            .id();

        // `M_DrawPic ((320-p->width)/2, 4, p)`
        commands.spawn((
            Name::new("title"),
            Node {
                position_type: PositionType::Absolute,
                top: px(TITLE_TOP),
                width: Val::Percent(100.),
                justify_content: JustifyContent::Center,
                ..Default::default()
            },
            ChildOf(canvas),
            bevy::ecs::children![(
                SaveScreenTitle,
                ui_image(Handle::default()),
                Visibility::Hidden,
                NativeSize,
            )],
        ));

        for i in 0..VISIBLE_ROWS {
            commands.spawn((
                Name::new(format!("row {i}")),
                SaveScreenRow(i),
                abs_rect(ROW_LEFT, ROW_TOP + i as f32 * GLYPH_SIZE, ROW_WIDTH, GLYPH_SIZE),
                ui_text(&conchars),
                ChildOf(canvas),
            ));
        }

        let (left, top, width, height) = PREVIEW_RECT;
        commands.spawn((
            Name::new("preview"),
            SaveScreenPreview,
            abs_rect(left, top, width, height),
            ui_image(Handle::default()),
            Visibility::Hidden,
            ChildOf(canvas),
        ));
    }

    /// Shows the save screen's canvas instead of the menu's while it's open.
    pub fn update_save_screen_visibility(
        page: Res<State<MenuPage>>,
        mut canvas: Single<&mut Node, With<SaveScreenCanvas>>,
    ) {
        let display = if *page.get() == MenuPage::Saves { Display::Flex } else { Display::None };
        write_if_neq!(canvas.display, display);
    }

    /// The text of a row.
    fn row_text(screen: &SaveScreen, row: &Row, selected: bool, secs: f32) -> QString {
        match row {
            Row::New => {
                let name = screen.name.buffer().collect::<String>();
                if !selected {
                    if name.is_empty() {
                        return QString::from("New save...".to_owned());
                    }
                    let name = &name[..name.floor_char_boundary(MAX_ROW_LEN)];
                    return QString::from(name.to_owned());
                }

                let mut bytes = gold_text(&name).raw.to_vec();
                let cursor = screen.name.cursor().min(bytes.len());
                bytes.insert(cursor, caret_glyph(secs));
                QStr::from(visible_window(&bytes, cursor, MAX_ROW_LEN)).into_owned()
            }
            Row::Save { name, .. } => {
                let name = &name[..name.floor_char_boundary(MAX_ROW_LEN)];
                if selected { gold_text(name) } else { QString::from(name.to_owned()) }
            }
            Row::Empty => QString::from("No saved games".to_owned()),
        }
    }

    /// The part of `text` that fits in `len` glyphs and shows the glyph at `cursor`, scrolling
    /// as little as possible.
    pub(super) fn visible_window(text: &[u8], cursor: usize, len: usize) -> &[u8] {
        let start = (cursor + 1).saturating_sub(len).min(text.len().saturating_sub(len));
        &text[start..text.len().min(start + len)]
    }

    type RowQuery<'w, 's> =
        Query<'w, 's, (&'static SaveScreenRow, &'static mut AtlasText), Without<SaveScreenPreview>>;

    pub fn update_save_screen(
        mut screen: ResMut<SaveScreen>,
        lists: Res<Assets<SaveList>>,
        assets: Res<AssetServer>,
        time: Res<Time<Real>>,
        mut rows: RowQuery,
        mut title: Single<&mut ImageNode, (With<SaveScreenTitle>, Without<SaveScreenPreview>)>,
        mut preview: Single<(&mut ImageNode, &mut Visibility), With<SaveScreenPreview>>,
    ) {
        let secs = time.elapsed_secs();
        let title_image = assets.load(screen.mode.title_path());
        write_if_neq!(title.image, title_image);

        let list = lists.get(&screen.list);
        let (texts, selected_save) = {
            let screen = &*screen;
            let all_rows = screen.rows(list);
            let selected = screen.selected.min(all_rows.len() - 1);
            let scroll = selected.saturating_sub(VISIBLE_ROWS - 1);

            let texts = all_rows
                .iter()
                .enumerate()
                .skip(scroll)
                .take(VISIBLE_ROWS)
                .map(|(i, row)| row_text(screen, row, i == selected, secs))
                .collect::<Vec<_>>();
            let selected_save = match &all_rows[selected] {
                Row::Save { path, .. } => Some(Some(path.clone())),
                Row::New => Some(None),
                Row::Empty => None,
            };
            (texts, selected_save)
        };

        for (&SaveScreenRow(i), mut text) in &mut rows {
            let new_text = texts.get(i).cloned().unwrap_or_default();
            write_if_neq!(text.text, new_text);
        }

        let image = match selected_save {
            Some(Some(path)) => Some(screen.screenshot(&assets, path)),
            Some(None) => screen.pending_screenshot.clone(),
            None => None,
        };
        let (image_node, visibility) = &mut *preview;
        match image {
            Some(image) => {
                write_if_neq!(image_node.image, image);
                write_if_neq!(**visibility, Visibility::Inherited);
            }
            None => {
                write_if_neq!(**visibility, Visibility::Hidden);
            }
        }
    }

    /// Closes the menu, as when loading or saving from the save screen.
    fn close_menu(conn: bool, next_focus: &mut NextState<InputFocus>) {
        next_focus.set(if conn { InputFocus::Game } else { InputFocus::Console });
    }

    /// The keyboard input of the save screen.
    #[derive(SystemParam)]
    pub struct KeyboardParams<'w> {
        reader: ResMut<'w, InputMessageReader<KeyboardInput>>,
        messages: Res<'w, Messages<KeyboardInput>>,
        buttons: Res<'w, ButtonInput<KeyCode>>,
        bindings: Res<'w, GameInput>,
    }

    #[expect(clippy::too_many_arguments)]
    pub fn save_screen_input(
        mut keyboard: KeyboardParams,
        mut run_cmds: ClientCommands,
        mut screen: ResMut<SaveScreen>,
        lists: Res<Assets<SaveList>>,
        assets: Res<AssetServer>,
        mut forward: ForwardCmds,
        client: Single<(bevy::ecs::entity::Entity, &mut LastSave), With<ClientRoot>>,
        mut pending_screenshot: Option<ResMut<PendingSaveScreenshot>>,
        conn: Option<Res<Connection>>,
        (sounds, mut mixer, mut prints): (
            Res<MenuSounds>,
            MessageWriter<MixerMessage>,
            MessageWriter<ConsolePrint>,
        ),
        (mut next_page, mut next_focus): (
            ResMut<NextState<MenuPage>>,
            ResMut<NextState<InputFocus>>,
        ),
        mut commands: Commands,
    ) {
        let (client, mut last_save) = client.into_inner();
        let mut play = |sound: &Handle<_>| {
            mixer.write(MixerMessage::StartLocalSound { src: sound.clone(), volume: 1. });
        };

        let list = lists.get(&screen.list);
        let row_count = screen.rows(list).len();
        // The file names of the saves, by row.
        let file_names = screen
            .rows(list)
            .into_iter()
            .map(|row| match row {
                Row::Save { file_name, .. } => Some(file_name.to_owned()),
                Row::New | Row::Empty => None,
            })
            .collect::<Vec<_>>();
        screen.selected = screen.selected.min(row_count - 1);

        let mut keys = Vec::new();
        let KeyboardParams { reader, messages, buttons, bindings } = &mut keyboard;
        for KeyboardInput { logical_key, state, .. } in reader.read(messages) {
            // Bindings that work everywhere, e.g. opening the console.
            if let Ok(Some(binding @ Binding { valid: BindingValidState::Any, .. })) =
                bindings.binding(logical_key.clone())
            {
                run_cmds.write_batch(binding_commands(binding, *state));
            } else if *state == ButtonState::Pressed {
                keys.push(logical_key.clone());
            }
        }

        // The name to save to or load, if one was chosen.
        let mut chosen = None;
        for key in keys {
            let input = AnyInput::from(key.clone());
            let editing = screen.mode == SaveScreenMode::Save && screen.selected == 0;

            if input == AnyInput::ESCAPE {
                play(&sounds.enter);
                next_page.set(MenuPage::Main);
                return;
            } else if input == AnyInput::UPARROW {
                play(&sounds.navigate);
                screen.selected = screen.selected.checked_sub(1).unwrap_or(row_count - 1);
            } else if input == AnyInput::DOWNARROW {
                play(&sounds.navigate);
                screen.selected = (screen.selected + 1) % row_count;
            } else if editing {
                let terminal_keys = to_terminal_key(&key, buttons).collect::<Vec<_>>();
                for exec in screen.name.update(terminal_keys, std::iter::empty::<&str>()) {
                    match exec {
                        Ok(name) if !name.trim().is_empty() => {
                            chosen = Some(name.trim().to_owned());
                        }
                        Ok(_) => {}
                        Err(e) => bevy::log::warn!("Save screen error: {e}"),
                    }
                }
            } else if input == AnyInput::ENTER
                && let Some(Some(file_name)) = file_names.get(screen.selected)
            {
                chosen = Some(file_name.clone());
            }

            if chosen.is_some() {
                break;
            }
        }

        let Some(name) = chosen else {
            return;
        };
        play(&sounds.enter);

        match screen.mode {
            SaveScreenMode::Load => commit_load(&mut forward, client, &name),
            SaveScreenMode::Save => {
                match commit_save(&mut forward, client, &mut last_save, &name, true) {
                    Ok(path) => {
                        if let Some(screenshot) = pending_screenshot.as_deref_mut() {
                            write_screenshot(
                                assets.clone(),
                                std::mem::take(&mut screenshot.0),
                                path,
                            );
                            commands.remove_resource::<PendingSaveScreenshot>();
                        }
                    }
                    Err(e) => {
                        prints.write(ConsolePrint::line(client, e));
                        return;
                    }
                }
            }
        }

        close_menu(conn.is_some(), &mut next_focus);
    }
}

#[cfg(test)]
mod tests {
    use super::systems::visible_window;

    #[test]
    fn visible_window_shows_the_cursor() {
        assert_eq!(visible_window(b"abc", 3, 5), b"abc");
        assert_eq!(visible_window(b"abcdefgh", 0, 4), b"abcd");
        assert_eq!(visible_window(b"abcdefgh", 2, 4), b"abcd");
        assert_eq!(visible_window(b"abcdefgh", 5, 4), b"cdef");
        assert_eq!(visible_window(b"abcdefgh", 7, 4), b"efgh");
    }
}
