use std::{marker::PhantomData, ops::ControlFlow};

use bevy::{asset::LoadState, prelude::*};
use bevy_mod_commands::{
    AliasInfo, CName, Cmd, CmdRegistry, CommandIncomplete, ExecResult, PendingCommands,
    RegisterCmdExt as _,
};
use clap::Parser;

use crate::{
    client::NewConnection,
    common::{console::TextAsset, net::SignOnStage},
};

use super::{
    Connection, ConnectionStage, ConnectionTarget, DemoQueue, LocalServer, connect,
    console::ForwardCmds,
    input::InputFocus,
    post_process::{Bonus, ColorShift, EmptyContentsShift},
    sound::{MixerMessage, MusicSource},
};

pub fn register_commands(client: &mut EntityWorldMut) {
    // Commands the client doesn't know are the server's.
    client.on_unhandled(|In((caller, cmd)): In<(Entity, Cmd)>, mut forward: ForwardCmds| {
        forward.forward(caller, cmd);
        ExecResult::default()
    });

    super::saves::register_commands(client);
    super::screenshot::register_commands(client);

    client
        .action("forward")
        .action("mlook")
        .action("moveleft")
        .action("back")
        .action("moveright")
        .action("moveup")
        .action("movedown")
        .action("jump")
        .action("speed")
        .action("strafe")
        .action("klook")
        .action("lookup")
        .action("left")
        .action("lookdown")
        .action("right")
        .action("attack")
        .action("use")
        .action("showscores");

    #[derive(Parser)]
    #[command(name = "toggleconsole", about = "Open or close the console")]
    struct ToggleConsole;

    // set up overlay/ui toggles
    client.command(
        |In((_, ToggleConsole)): In<(Entity, ToggleConsole)>,
         conn: Option<Res<Connection>>,
         focus: Res<State<InputFocus>>,
         mut next_focus: ResMut<NextState<InputFocus>>| {
            if conn.is_some() {
                match focus.get() {
                    InputFocus::Menu | InputFocus::Game => next_focus.set(InputFocus::Console),
                    InputFocus::Console => next_focus.set(InputFocus::Game),
                }
            } else {
                match focus.get() {
                    InputFocus::Console => next_focus.set(InputFocus::Menu),
                    InputFocus::Menu => next_focus.set(InputFocus::Console),
                    InputFocus::Game => {
                        unreachable!("Game focus is invalid when we are disconnected")
                    }
                }
            }

            ""
        },
    );

    // TODO: Support server pause
    #[derive(Parser)]
    #[command(name = "pausedemo", about = "Pause/unpause demo playback")]
    struct PauseDemo;

    // set up overlay/ui toggles
    client.command(
        |In((_, PauseDemo)): In<(Entity, PauseDemo)>, mut time: ResMut<Time<Virtual>>| {
            if time.is_paused() {
                time.unpause();
            } else {
                time.pause();
            }

            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "togglemenu", about = "Open or close the menu")]
    struct ToggleMenu;

    client.command(
        |In((_, ToggleMenu)): In<(Entity, ToggleMenu)>,
         conn: Option<Res<Connection>>,
         focus: Res<State<InputFocus>>,
         mut next_focus: ResMut<NextState<InputFocus>>| {
            if conn.is_some() {
                match focus.get() {
                    InputFocus::Game => next_focus.set(InputFocus::Menu),
                    InputFocus::Console => next_focus.set(InputFocus::Menu),
                    InputFocus::Menu => next_focus.set(InputFocus::Game),
                }
            } else {
                match focus.get() {
                    InputFocus::Console => next_focus.set(InputFocus::Menu),
                    InputFocus::Menu => next_focus.set(InputFocus::Console),
                    InputFocus::Game => {
                        unreachable!("Game focus is invalid when we are disconnected")
                    }
                }
            }
            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "menu_main", about = "Open the main menu")]
    struct MenuMain;

    client.command(
        |In((_, MenuMain)): In<(Entity, MenuMain)>,
         focus: Res<State<InputFocus>>,
         mut next_focus: ResMut<NextState<InputFocus>>,
         mut next_page: ResMut<NextState<super::menu::MenuPage>>,
         menu: Option<ResMut<super::menu::Menu>>| {
            if *focus.get() == InputFocus::Menu {
                // Entering the menu resets it, so only reset it here if it's already open.
                if let Some(mut menu) = menu {
                    menu.reset();
                }
                next_page.set(super::menu::MenuPage::Main);
            } else {
                next_focus.set(InputFocus::Menu);
            }
            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "connect", about = "Connect to a remote server")]
    struct Connect {
        remote: String,
    }

    // set up connection console commands
    client.command(|In((_, Connect { remote })): In<(Entity, Connect)>, mut commands: Commands| {
        match connect(&remote) {
            Ok((new_conn, new_state)) => {
                commands.write_message(NewConnection::Server(Some(Box::new(new_conn)), new_state));
                ExecResult::default()
            }
            Err(e) => e.to_string().into(),
        }
    });

    #[derive(Parser)]
    #[command(name = "reconnect", about = "Reconnect to the current server")]
    struct Reconnect;

    client.command(
        |In((_, Reconnect)): In<(Entity, Reconnect)>,
         mut conn: Option<ResMut<Connection>>,
         mut next_focus: ResMut<NextState<InputFocus>>| {
            if let Some(conn) = conn.as_deref_mut()
                && let ConnectionTarget::Server { stage, .. } = &mut conn.target
            {
                // TODO: is this all that's needed to reconnect to a server?
                *stage = ConnectionStage::SignOn(SignOnStage::Prespawn);
                next_focus.set(InputFocus::Game);
                ExecResult::default()
            } else {
                "not connected".into()
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "reconnect", about = "Disconnect from the current server")]
    struct Disconnect;

    client.command(
        |In((_, Disconnect)): In<(Entity, Disconnect)>,
         mut commands: Commands,
         conn: Option<Res<Connection>>| {
            if conn.is_some() {
                commands.write_message(crate::client::Disconnect);
                ExecResult::default()
            } else {
                "not connected".into()
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "playdemo", about = "Play a specific demo")]
    struct PlayDemo {
        demo: String,
    }

    // TODO: Deduplicate this and `StartDemos`
    client.command(
        |In((_, PlayDemo { demo })): In<(Entity, PlayDemo)>,
         mut commands: Commands,
         assets: Res<AssetServer>,
         mut time: ResMut<Time<Virtual>>| {
            // TODO: Commands should be async and this should use `wait_for_asset`
            *time = Time::default();

            // TODO: This should look for demos in root or `/demos`
            commands.write_message(NewConnection::Demo(assets.load(format!("{demo}.dem"))));

            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "startdemos", about = "Play a specific demo")]
    struct StartDemos {
        demos: Vec<String>,
    }

    #[expect(
        clippy::box_collection,
        reason = "`CommandIncomplete` passes its context as a `Box<T>`, so the `Vec` must be boxed"
    )]
    fn start_demos(
        In((caller, demos)): In<(Entity, Box<Vec<String>>)>,
        local_servers: Query<&LocalServer>,
        mut commands: Commands,
        assets: Res<AssetServer>,
        mut time: ResMut<Time<Virtual>>,
        mut demo_queue: ResMut<DemoQueue>,
    ) -> ControlFlow<ExecResult, Box<Vec<String>>> {
        let local_server = local_servers.get(caller).ok();

        // Wait for the commands sent to the server so far, so that e.g. `map start; startdemos
        // demo1` sees the level that `map` starts, as it does in Quake.
        if local_server.is_some_and(LocalServer::is_busy) {
            return ControlFlow::Continue(demos);
        }

        let local_server_active = local_server.is_some_and(LocalServer::is_active);
        let demos = *demos;

        if demos.is_empty() {
            demo_queue.reset();
        } else {
            *demo_queue = DemoQueue::new(demos);
        }

        *time = Time::default();

        // Only actually start playing the demos if we aren't already running a server
        // (this appears to be Quake's expected behaviour?)
        if !local_server_active && let Some(demo) = demo_queue.next_demo() {
            // TODO: This should look for demos in root or `/demos`
            commands.write_message(NewConnection::Demo(assets.load(format!("{demo}.dem"))));
        }

        ControlFlow::Break(ExecResult::default())
    }

    client.command(|In((_, StartDemos { demos })): In<(Entity, StartDemos)>| CommandIncomplete {
        context: Box::new(demos),
        system: start_demos,
        marker: PhantomData,
    });

    #[derive(Parser)]
    #[command(name = "music", about = "Play a named music track")]
    struct Music {
        #[arg(value_name = "TRACKNAME")]
        track: String,
    }

    client.command(
        |In((_, Music { track })): In<(Entity, Music)>, mut events: MessageWriter<MixerMessage>| {
            events.write(MixerMessage::StartMusic(Some(MusicSource::Named(track))));
            ExecResult::default()
        },
    );

    // TODO: Make these subcommands of `music`, with aliases
    #[derive(Parser)]
    #[command(name = "music_stop", about = "Stop the current music track")]
    struct MusicStop;

    client.command(
        |In((_, MusicStop)): In<(Entity, MusicStop)>, mut events: MessageWriter<MixerMessage>| {
            events.write(MixerMessage::StopMusic);
            ExecResult::default()
        },
    );

    // TODO: Make these subcommands of `music`, with aliases
    #[derive(Parser)]
    #[command(name = "music_pause", about = "Pause playback of the current music track")]
    struct MusicPause;

    client.command(
        |In((_, MusicPause)): In<(Entity, MusicPause)>, mut events: MessageWriter<MixerMessage>| {
            events.write(MixerMessage::PauseMusic);
            ExecResult::default()
        },
    );

    // TODO: Make these subcommands of `music`, with aliases
    #[derive(Parser)]
    #[command(name = "music_resume", about = "Resume playback of the current music track")]
    struct MusicResume;

    client.command(
        |In((_, MusicResume)): In<(Entity, MusicResume)>,
         mut events: MessageWriter<MixerMessage>| {
            events.write(MixerMessage::StartMusic(None));
            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "echo", about = "Echo to the console")]
    struct Echo {
        args: Vec<String>,
    }

    client.command(|In((_, Echo { args })): In<(Entity, Echo)>| -> ExecResult {
        args.join(" ").trim().to_owned().into()
    });

    #[derive(Parser)]
    #[command(name = "alias", about = "Make an alias command")]
    struct Alias {
        alias_name: Option<String>,
        commands: Option<String>,
    }

    client.command(
        |In((caller, Alias { alias_name, commands })): In<(Entity, Alias)>,
         mut registries: CmdRegistry| {
            let Some(mut registry) = registries.get_mut(caller) else {
                return ExecResult::default();
            };

            match (alias_name, commands) {
                (None, None) => {
                    let aliases = registry.aliases();

                    // TODO: There's probably a better way to do this
                    let mut count = 0;
                    let alias_text = aliases.flat_map(|AliasInfo { name, target, help: _ }| {
                        count += 1;
                        ["    ", name, ": ", target, "\n"]
                    });
                    let mut out = String::new();
                    for text in alias_text {
                        out.push_str(text);
                    }
                    out.push_str(&count.to_string());
                    out.push_str("alias command(s)");

                    out.into()
                }

                (Some(from), Some(to)) => {
                    registry.alias(from, to);

                    ExecResult::default()
                }

                // TODO: Alias info for just one alias
                _ => String::new().into(),
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "find", about = "Find a command by name")]
    struct Find {
        pattern: String,
    }

    client.command(
        move |In((caller, Find { pattern })): In<(Entity, Find)>,
              registries: CmdRegistry|
              -> ExecResult {
            let Some(cmds) = registries.get(caller) else {
                return ExecResult::default();
            };

            // Take every item starting with the target.
            let it = cmds
                .all_names()
                .skip_while(|item| !item.starts_with(&pattern))
                .take_while(|item| item.starts_with(&pattern))
                .map(CName::as_str)
                .collect::<Vec<_>>()
                .join("\n");

            it.into()
        },
    );

    #[derive(Parser)]
    #[command(name = "exec", about = "Execute a cfg file")]
    struct Exec {
        #[arg(required = true)]
        cfgs: Vec<String>,
    }

    client.command(move |In((_, Exec { cfgs })): In<(Entity, Exec)>, world: &mut World| {
        #[expect(
            clippy::box_collection,
            reason = "`CommandIncomplete` passes its context as a `Box<T>`, so the `Vec` must be boxed"
        )]
        fn continuation(
            // Have to double-box because we can't downcast `Box<dyn Any>` to `Box<[..]>`
            // Handles are in reverse order to allow `pop`
            In((caller, mut cfg_handles)): In<(Entity, Box<Vec<Handle<TextAsset>>>)>,
            asset_server: Res<AssetServer>,
            assets: Res<Assets<TextAsset>>,
            mut pending_commands: Query<&mut PendingCommands>,
        ) -> ControlFlow<ExecResult, Box<Vec<Handle<TextAsset>>>> {
            let Ok(mut pending_commands) = pending_commands.get_mut(caller) else {
                return ControlFlow::Break("exec: the caller has no command queue".into());
            };

            while let Some(cfg) = cfg_handles.pop() {
                match asset_server.load_state(&cfg) {
                    LoadState::Loaded => {}
                    LoadState::Loading => {
                        cfg_handles.push(cfg);

                        return ControlFlow::Continue(cfg_handles);
                    }
                    LoadState::NotLoaded => {
                        return ControlFlow::Break(
                            "Failed to exec file: load not initiated correctly".into(),
                        );
                    }
                    LoadState::Failed(asset_load_error) => {
                        return ControlFlow::Break(
                            format!("Failed to exec file: {asset_load_error}").into(),
                        );
                    }
                }

                let script_file =
                    assets.get(&cfg).expect("Asset marked loaded but it was not found");

                match Cmd::parse_many(&script_file.text) {
                    Ok(commands) => {
                        for cmd in commands.into_iter().rev() {
                            pending_commands.push_front(cmd);
                        }
                    }
                    Err(e) => {
                        return ControlFlow::Break(format!("Couldn't parse file: {e}").into());
                    }
                }
            }

            ControlFlow::Break("".into())
        }

        let asset_server = world.resource::<AssetServer>();
        // Reversed order so we can `pop` in the continuation
        let cfg_handles = cfgs.iter().rev().map(|cfg| asset_server.load(cfg)).collect::<Vec<_>>();

        CommandIncomplete {
            context: Box::new(cfg_handles),
            system: continuation,
            marker: PhantomData,
        }
    });

    #[derive(Parser)]
    #[command(name = "bf", about = "Flash the screen")]
    struct Bf;

    client.command(
        |In((_, Bf)): In<(Entity, Bf)>,
         conn: Option<Res<Connection>>,
         mut shifts: Query<&mut ColorShift<Bonus>>| {
            let view = conn.and_then(|conn| conn.client_state.as_ref()?.view_entity());

            if let Some(mut shift) = view.and_then(|view| shifts.get_mut(view).ok()) {
                *shift = ColorShift::new([215, 186, 69], 50.).with_decay(100.);
            }

            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "v_cshift", about = "Tint the screen while not in a liquid")]
    struct CShift {
        r: f32,
        g: f32,
        b: f32,
        /// The strength of the tint, out of 255.
        #[arg(default_value_t = 0.)]
        density: f32,
        /// How much `density` decreases per second.
        #[arg(default_value_t = 0.)]
        decay: f32,
    }

    client.command(
        |In((caller, CShift { r, g, b, density, decay })): In<(Entity, CShift)>,
         mut shifts: Query<&mut EmptyContentsShift>| {
            if let Ok(mut shift) = shifts.get_mut(caller) {
                let rgb = [r, g, b].map(|v| v.clamp(0., u8::MAX.into()) as u8);
                let density = density.clamp(0., u8::MAX.into());
                shift.0 = ColorShift::new(rgb, density).with_decay(decay);
            }

            ExecResult::default()
        },
    );

    #[derive(Parser)]
    #[command(name = "name", about = "Set the player name")]
    struct Name {
        new_name: String,
    }

    client.command(
        move |In((caller, Name { new_name })): In<(Entity, Name)>,
              mut registries: CmdRegistry|
              -> ExecResult {
            let Some(mut registry) = registries.get_mut(caller) else {
                return ExecResult::default();
            };

            match registry.set_cvar_raw("_cl_name", new_name.into()) {
                Ok(_) => default(),
                Err(e) => format!("Error: {e}").into(),
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "help", about = "Show help text for a command or cvar")]
    struct Help {
        #[arg(value_name = "COMMAND")]
        arg_name: Option<String>,
    }

    // TODO: Show help for the server's commands too.
    client.command(
        |In((caller, Help { arg_name })): In<(Entity, Help)>,
         registries: CmdRegistry|
         -> ExecResult {
            let Some(registry) = registries.get(caller) else {
                return ExecResult::default();
            };

            let names = match arg_name {
                Some(name) => vec![CName::from(name)],
                None => registry.all_names().cloned().collect(),
            };

            let mut out = String::new();
            for name in names {
                match registry.help_text(&name) {
                    Some(help) => out.push_str(&help),
                    None => {
                        out.push_str("Unknown command: ");
                        out.push_str(&name);
                    }
                }
                out.push('\n');
            }

            out.into()
        },
    );

    #[derive(Parser)]
    #[command(name = "reset", about = "Reset a cvar to its initial value")]
    struct Reset {
        #[arg(required = true)]
        cvars: Vec<String>,
    }

    // Resets the client's cvars, and passes the ones it doesn't have on to the server.
    client.command(
        |In((caller, Reset { cvars })): In<(Entity, Reset)>,
         mut registries: CmdRegistry,
         mut forward: ForwardCmds| {
            let Some(mut registry) = registries.get_mut(caller) else {
                return;
            };

            let (local, remote): (Vec<_>, Vec<_>) =
                cvars.into_iter().partition(|name| registry.get_cvar(name).is_some());
            for name in local {
                registry.reset_cvar(name).expect("Checked above");
            }

            if !remote.is_empty() {
                let cmd = Cmd("reset".into(), remote.into_iter().map(CName::from).collect());
                forward.forward(caller, cmd);
            }
        },
    );

    #[derive(Parser)]
    #[command(name = "resetall", about = "Reset all cvars to their initial values")]
    struct ResetAll;

    // Resets the client's cvars, then the server's.
    client.command(
        |In((caller, ResetAll)): In<(Entity, ResetAll)>,
         mut registries: CmdRegistry,
         mut forward: ForwardCmds| {
            if let Some(mut registry) = registries.get_mut(caller) {
                registry.reset_all();
            }

            forward.forward(caller, Cmd::from("resetall"));
        },
    );
}
