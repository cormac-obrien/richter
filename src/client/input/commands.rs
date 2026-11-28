use bevy_mod_commands::{ExecResult, RegisterCmdExt};

use crate::client;

use bevy::prelude::*;
use clap::Parser;

use super::game::GameInput;

pub fn register_commands(client: &mut EntityWorldMut) {
    #[derive(Parser)]
    #[command(name = "bind", about = "Attach a command to a key")]
    struct Bind {
        from: String,
        to: Option<String>,
    }

    client.command(
        |In((_, Bind { from, to })): In<(Entity, Bind)>, mut game_input: ResMut<GameInput>| match to
        {
            None => match game_input.binding(&from[..]) {
                Ok(Some(t)) => format!("\"{from}\" = \"{t}\"").into(),
                _ => format!("\"{from}\" is not bound").into(),
            },
            // bind (key) [command]
            Some(to) => match game_input.bind(&from[..], &to[..]) {
                Ok(_) => {
                    debug!("Bound {from:?} to {to:?}");
                    ExecResult::default()
                }
                Err(e) => format!("Bind failed: {e}").into(),
            },
        },
    );

    #[derive(Parser)]
    #[command(name = "unbind", about = "Remove bindings from a key")]
    struct Unbind {
        from: String,
    }

    client.command(
        |In((_, Unbind { from })): In<(Entity, Unbind)>, mut game_input: ResMut<GameInput>| {
            match game_input.unbind(&from[..]) {
                Ok(_) => {
                    debug!("Unbound {from:?}");
                    ExecResult::default()
                }
                Err(e) => format!("Bind failed: {e}").into(),
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "unbindall", about = "Delete all keybindings")]
    struct UnbindAll;

    // "unbindall"
    client.command(
        |In((_, UnbindAll)): In<(Entity, UnbindAll)>, mut game_input: ResMut<GameInput>| {
            game_input.bindings = default();
            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "impulse", about = "Apply various effects depending on number")]
    /// Apply various effects depending on number:
    ///
    /// impulse 1-8: Select corresponding weapon
    /// impulse 9: All weapons at full ammo, plus both keys
    /// impulse 10: Select next weapon
    /// impulse 11: Receive a single rune, repeat 4 times to get all 4 runes
    /// impulse 12: Select previous weapon
    struct Impulse {
        number: u8,
    }

    // "impulse"
    // TODO: Add "extended help" for cases like this
    client.command(
        move |In((_, Impulse { number })): In<(Entity, Impulse)>,
              mut impulse: MessageWriter<client::Impulse>| {
            impulse.write(client::Impulse(number));
            ExecResult::default()
        },
    );
}
