pub mod commands;
pub mod game;

use bevy::{
    input::{InputSystems, keyboard::KeyboardInput, mouse::MouseButtonInput},
    prelude::*,
};
use bevy_mod_commands::CommandsSystems;

use self::{game::GameInput, systems::InputMessageReader};
use crate::client::menu::MenuPage;

pub struct SeismonInputPlugin;

impl Plugin for SeismonInputPlugin {
    fn build(&self, app: &mut bevy::prelude::App) {
        app.init_state::<InputFocus>()
            .init_resource::<GameInput>()
            .init_resource::<InputMessageReader<KeyboardInput>>()
            .init_resource::<InputMessageReader<MouseButtonInput>>()
            .add_systems(
                // Between reading input and running commands, so binds take effect this frame.
                PreUpdate,
                (
                    systems::game_input.run_if(in_state(InputFocus::Game)),
                    systems::console_input.run_if(in_state(InputFocus::Console)),
                    systems::menu_input
                        .run_if(in_state(InputFocus::Menu).and_then(in_state(MenuPage::Main))),
                    crate::client::menu::saves::systems::save_screen_input.run_if(
                        in_state(InputFocus::Menu)
                            .and_then(in_state(MenuPage::Saves))
                            .and_then(resource_exists::<crate::client::menu::saves::SaveScreen>),
                    ),
                    systems::reset_mouse_delta.run_if(state_changed::<InputFocus>),
                )
                    .run_if(systems::window_is_focused)
                    .after(InputSystems)
                    .before(CommandsSystems),
            );
    }
}

/// How far the mouse moved this frame, on the client entity.
#[derive(Component, Default, Debug, Clone, Copy, PartialEq)]
pub struct MouseDelta(pub Vec2);

// TODO: Turn this into a state instead of a resource
#[derive(States, Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputFocus {
    #[default]
    Console,
    Game,
    Menu,
}

pub mod systems {
    use super::MouseDelta;

    use bevy::{
        ecs::message::MessageCursor,
        input::{
            ButtonState,
            keyboard::KeyboardInput,
            mouse::{MouseButtonInput, MouseMotion},
        },
        prelude::*,
        window::PrimaryWindow,
    };

    use bevy_mod_commands::{Cmd, Registry};

    use bevy_seedling::prelude::AudioSample;

    use crate::{
        client::{
            ClientCommands, ClientRoot, LocalServer,
            menu::{Item, Menu, render::MenuSounds},
            sound::MixerMessage,
        },
        common::console::{ConsoleInput, ConsoleOutput, to_terminal_key},
    };

    use super::game::{AnyInput, Binding, BindingValidState, GameInput, Trigger};

    pub fn window_is_focused(windows: Query<&Window, With<PrimaryWindow>>) -> bool {
        let Ok(window) = windows.single() else {
            return false;
        };
        window.focused
    }

    #[derive(Resource)]
    pub struct InputMessageReader<E: Message> {
        reader: MessageCursor<E>,
    }

    impl<E: Message> InputMessageReader<E> {
        /// Reads the messages that haven't been read yet.
        pub fn read<'a>(&'a mut self, messages: &'a Messages<E>) -> impl Iterator<Item = &'a E> {
            self.reader.read(messages)
        }
    }

    impl<E: Message> Default for InputMessageReader<E> {
        fn default() -> Self {
            Self { reader: default() }
        }
    }

    pub fn reset_mouse_delta(mut mouse_delta: Single<&mut MouseDelta, With<ClientRoot>>) {
        mouse_delta.0 = Vec2::ZERO;
    }

    /// The commands to run for `binding` when its input changes to `state`: the commands
    /// themselves on press, and the inverted `+`/`-` commands on release.
    pub(crate) fn binding_commands<'a>(
        binding: &'a Binding<'static>,
        state: ButtonState,
    ) -> impl Iterator<Item = Cmd<'static>> + 'a {
        binding.commands.iter().filter_map(move |cmd| match (cmd.0.trigger, state) {
            (Some(Trigger::Positive) | None, ButtonState::Pressed) => Some(cmd.clone()),
            (Some(Trigger::Positive) | None, ButtonState::Released) => cmd.clone().invert(),
            (Some(Trigger::Negative), _) => {
                unreachable!("Binding found to a negative edge! TODO: Do we want to support this?")
            }
        })
    }

    /// Run the `*`-prefixed (valid in any focus state) bindings for mouse button presses.
    fn any_state_mouse_bindings(
        reader: &mut InputMessageReader<MouseButtonInput>,
        mouse_button_events: &Messages<MouseButtonInput>,
        input: &GameInput,
        run_cmds: &mut ClientCommands,
    ) {
        for button in reader.reader.read(mouse_button_events) {
            if let Ok(Some(binding @ Binding { valid: BindingValidState::Any, .. })) =
                input.binding(button.button)
            {
                run_cmds.write_batch(binding_commands(binding, button.state));
            }
        }
    }

    #[expect(clippy::too_many_arguments)]
    pub fn game_input(
        mut reader: ResMut<InputMessageReader<KeyboardInput>>,
        keyboard_events: Res<Messages<KeyboardInput>>,
        keyboard_input: Res<ButtonInput<KeyCode>>,
        mut mouse_button_reader: ResMut<InputMessageReader<MouseButtonInput>>,
        mouse_button_events: Res<Messages<MouseButtonInput>>,
        mut mouse_events: MessageReader<MouseMotion>,
        mut run_cmds: ClientCommands,
        input: Res<GameInput>,
        mut mouse_delta: Single<&mut MouseDelta, With<ClientRoot>>,
        csqc_consumed: Res<crate::client::csqc::hooks::ConsumedInput>,
    ) {
        for (key, id) in reader.reader.read_with_id(&keyboard_events) {
            // Handled by CSQC.
            if csqc_consumed.keys.contains(&id) {
                continue;
            }

            // Ignore key-repeat events.
            let is_edge = match key.state {
                ButtonState::Pressed => keyboard_input.just_pressed(key.key_code),
                ButtonState::Released => keyboard_input.just_released(key.key_code),
            };

            if !is_edge {
                continue;
            }

            // TODO: Make this work better if we have arguments - currently we clone the arguments
            // every time TODO: Error handling
            if let Ok(Some(binding)) = input.binding(key.logical_key.clone()) {
                run_cmds.write_batch(binding_commands(binding, key.state));
            }
        }

        for (button, id) in mouse_button_reader.reader.read_with_id(&mouse_button_events) {
            if csqc_consumed.buttons.contains(&id) {
                continue;
            }
            if let Ok(Some(binding)) = input.binding(button.button) {
                run_cmds.write_batch(binding_commands(binding, button.state));
            }
        }

        let mouse_total: Vec2 = mouse_events.read().map(|motion| motion.delta).sum();
        mouse_delta.0 = if csqc_consumed.mouse_motion { Vec2::ZERO } else { mouse_total };
    }

    // TODO: Should use a proper input manager
    #[expect(clippy::too_many_arguments)]
    pub fn console_input(
        mut reader: ResMut<InputMessageReader<KeyboardInput>>,
        keyboard_events: Res<Messages<KeyboardInput>>,
        button_state: Res<ButtonInput<KeyCode>>,
        mut mouse_button_reader: ResMut<InputMessageReader<MouseButtonInput>>,
        mouse_button_events: Res<Messages<MouseButtonInput>>,
        mut run_cmds: ClientCommands,
        input: Res<GameInput>,
        mut console_in: ResMut<ConsoleInput>,
        mut console_out: ResMut<ConsoleOutput>,
        wall_time: Res<Time<Real>>,
        client: Single<(&Registry, Option<&LocalServer>), With<ClientRoot>>,
    ) {
        let (registry, local_server) = *client;

        any_state_mouse_bindings(
            &mut mouse_button_reader,
            &mouse_button_events,
            &input,
            &mut run_cmds,
        );

        // TODO: Use a thread_local vector instead of reallocating
        let mut keys = Vec::new();
        for key in reader.reader.read(&keyboard_events) {
            let KeyboardInput { logical_key, state, .. } = key;

            if AnyInput::from(logical_key.clone()) == AnyInput::ESCAPE {
                run_cmds.write("toggleconsole".into());
                return;
            }

            if let Ok(Some(binding @ Binding { valid: BindingValidState::Any, .. })) =
                input.binding(logical_key.clone())
            {
                run_cmds.write_batch(binding_commands(binding, *state));
            } else {
                keys.push(key);
            }
        }

        for exec in console_in.update(
            keys.iter()
                .filter_map(|KeyboardInput { logical_key: key, state, .. }| {
                    if *state == ButtonState::Pressed {
                        Some(to_terminal_key(key, &button_state))
                    } else {
                        None
                    }
                })
                .flatten(),
            // TODO: Complete the commands of a remote server too.
            registry.all_names().chain(local_server.into_iter().flat_map(LocalServer::commands)),
        ) {
            match exec {
                Ok(cmd) => {
                    console_out.print(ConsoleInput::PROMPT, &wall_time);
                    console_out.println(&cmd, &wall_time);

                    let cmd = Cmd::parse(&cmd);

                    match cmd {
                        Ok(cmd) => {
                            run_cmds.write(cmd.into_owned());
                        }
                        Err(e) => warn!("Console error: {}", e),
                    }
                }
                Err(e) => warn!("Console error: {}", e),
            }
        }
    }

    /// Whether the item is a value (slider, toggle, enum) that changes when activated or moved
    /// left/right.
    fn is_value_item(item: &Item) -> bool {
        matches!(item, Item::Slider(_) | Item::Toggle(_) | Item::Enum(_))
    }

    #[expect(clippy::too_many_arguments)]
    pub fn menu_input(
        mut reader: ResMut<InputMessageReader<KeyboardInput>>,
        keyboard_events: Res<Messages<KeyboardInput>>,
        mut mouse_button_reader: ResMut<InputMessageReader<MouseButtonInput>>,
        mouse_button_events: Res<Messages<MouseButtonInput>>,
        mut commands: Commands,
        mut run_cmds: ClientCommands,
        mut menu: ResMut<Menu>,
        input: Res<GameInput>,
        registry: Single<&Registry, With<ClientRoot>>,
        sounds: Res<MenuSounds>,
        mut mixer: MessageWriter<MixerMessage>,
    ) {
        any_state_mouse_bindings(
            &mut mouse_button_reader,
            &mouse_button_events,
            &input,
            &mut run_cmds,
        );

        let mut play = |sound: &Handle<AudioSample>| {
            mixer.write(MixerMessage::StartLocalSound { src: sound.clone(), volume: 1. });
        };

        // TODO: Use a thread_local vector instead of reallocating
        for key in reader.reader.read(&keyboard_events) {
            let KeyboardInput { logical_key, state, .. } = key;

            if let Ok(Some(binding @ Binding { valid: BindingValidState::Any, .. })) =
                input.binding(logical_key.clone())
            {
                run_cmds.write_batch(binding_commands(binding, *state));

                continue;
            }

            let KeyboardInput { logical_key: key, state: ButtonState::Pressed, .. } = key else {
                continue;
            };

            let input = AnyInput::from(key.clone());

            // TODO: Make this actually respect the `togglemenu` keybinding
            if input == AnyInput::ESCAPE {
                if menu.at_root() {
                    run_cmds.write("togglemenu".into());
                } else {
                    menu.back().expect("TODO: Handle menu failures");
                    play(&sounds.enter);
                }
            } else if input == AnyInput::ENTER {
                let adjusts_value = menu.selected().is_ok_and(is_value_item);
                play(if adjusts_value { &sounds.adjust } else { &sounds.enter });

                menu.sync_from(&registry).expect("TODO: Handle menu failures");
                let func = menu.activate().expect("TODO: Handle menu failures");
                func(commands.reborrow(), run_cmds.client());
            } else if input == AnyInput::UPARROW {
                play(&sounds.navigate);
                menu.select_prev().expect("TODO: Handle menu failures");
            } else if input == AnyInput::DOWNARROW {
                play(&sounds.navigate);
                menu.select_next().expect("TODO: Handle menu failures");
            } else if input == AnyInput::LEFTARROW || input == AnyInput::RIGHTARROW {
                if menu.selected().is_ok_and(is_value_item) {
                    play(&sounds.adjust);
                }

                menu.sync_from(&registry).expect("TODO: Handle menu failures");
                let func = if input == AnyInput::LEFTARROW {
                    menu.left().expect("TODO: Handle menu failures")
                } else {
                    menu.right().expect("TODO: Handle menu failures")
                };
                func(commands.reborrow(), run_cmds.client());
            }
        }
    }
}
