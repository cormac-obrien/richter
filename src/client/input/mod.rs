// Copyright © 2018 Cormac O'Brien
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software
// and associated documentation files (the "Software"), to deal in the Software without
// restriction, including without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all copies or
// substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
// BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

pub mod commands;
pub mod game;

use bevy::{
    input::{keyboard::KeyboardInput, mouse::MouseButtonInput},
    prelude::*,
};

use self::{game::GameInput, systems::InputMessageReader};

pub struct SeismonInputPlugin;

impl Plugin for SeismonInputPlugin {
    fn build(&self, app: &mut bevy::prelude::App) {
        app.init_state::<InputFocus>()
            .init_resource::<GameInput>()
            .init_resource::<InputMessageReader<KeyboardInput>>()
            .init_resource::<InputMessageReader<MouseButtonInput>>()
            .add_systems(
                Update,
                (
                    systems::game_input.run_if(in_state(InputFocus::Game)),
                    systems::console_input.run_if(in_state(InputFocus::Console)),
                    systems::menu_input.run_if(in_state(InputFocus::Menu)),
                    systems::reset_mouse_delta.run_if(state_changed::<InputFocus>),
                )
                    .run_if(systems::window_is_focused),
            );

        commands::register_commands(app);
    }
}

// TODO: Turn this into a state instead of a resource
#[derive(States, Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputFocus {
    #[default]
    Console,
    Game,
    Menu,
}

pub mod systems {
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

    use bevy_mod_commands::{Registry, RunCmd};

    use bevy_seedling::prelude::AudioSample;

    use crate::{
        client::{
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

    impl<E: Message> Default for InputMessageReader<E> {
        fn default() -> Self {
            Self { reader: default() }
        }
    }

    pub fn reset_mouse_delta(mut run_cmds: MessageWriter<RunCmd<'static>>) {
        run_cmds.write(RunCmd("mousedelta".into(), Box::new(["#(0 0)".into()])));
    }

    /// The commands to run for `binding` when its input changes to `state`: the commands
    /// themselves on press, and the inverted `+`/`-` commands on release.
    fn binding_commands<'a>(
        binding: &'a Binding<'static>,
        state: ButtonState,
    ) -> impl Iterator<Item = RunCmd<'static>> + 'a {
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
        run_cmds: &mut MessageWriter<RunCmd<'static>>,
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
        mut run_cmds: MessageWriter<RunCmd<'static>>,
        input: Res<GameInput>,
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

        let mut mouse_total: Vec2 = mouse_events.read().map(|motion| motion.delta).sum();
        if csqc_consumed.mouse_motion {
            mouse_total = Vec2::ZERO;
        }
        let mouse_x = mouse_total.x;
        let mouse_y = mouse_total.y;

        match format!("mousedelta ({mouse_x} {mouse_y})").parse() {
            Ok(cmd) => {
                run_cmds.write(cmd);
            }
            Err(e) => error!("Invalid mouse movement: {mouse_total} ({e})"),
        }
    }

    // TODO: Should use a proper input manager
    #[expect(clippy::too_many_arguments)]
    pub fn console_input(
        mut reader: ResMut<InputMessageReader<KeyboardInput>>,
        keyboard_events: Res<Messages<KeyboardInput>>,
        button_state: Res<ButtonInput<KeyCode>>,
        mut mouse_button_reader: ResMut<InputMessageReader<MouseButtonInput>>,
        mouse_button_events: Res<Messages<MouseButtonInput>>,
        mut run_cmds: MessageWriter<RunCmd<'static>>,
        input: Res<GameInput>,
        mut console_in: ResMut<ConsoleInput>,
        mut console_out: ResMut<ConsoleOutput>,
        wall_time: Res<Time<Real>>,
        registry: Res<Registry>,
    ) {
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
            registry.all_names(),
        ) {
            match exec {
                Ok(cmd) => {
                    console_out.print(ConsoleInput::PROMPT, &wall_time);
                    console_out.println(&cmd, &wall_time);

                    let cmd = RunCmd::parse(&cmd);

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
        mut run_cmds: MessageWriter<RunCmd<'static>>,
        mut menu: ResMut<Menu>,
        input: Res<GameInput>,
        registry: Res<Registry>,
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
                func(commands.reborrow());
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
                func(commands.reborrow());
            }
        }
    }
}
