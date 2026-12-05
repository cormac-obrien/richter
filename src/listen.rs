//! Glue for running a listen server that the local client connects to in-process, e.g. for
//! single-player games.
//!
//! This is the only module that depends on both [`crate::client`] and [`crate::server`]; neither
//! of those depends on the other. It talks to the server only through [`HostRequest`]s and
//! [`ServerEvent`]s, so that the server could run in another world.

use std::sync::Arc;

use bevy::prelude::*;
use bevy_mod_commands::{Cmd, CommandsSystems, RunCmd};

use crate::{
    client::{
        ClientRoot, ConnectionStage, LocalServer, NewConnection,
        console::{ForwardTo, ForwardToServer},
        input::InputFocus,
    },
    common::{
        console::ConsolePrint,
        net::{ClientMessage, LOCAL_CLIENT_ID, ServerMessage, SignOnStage},
    },
    server::{
        HostRequest, SeismonServerPlugin, ServerEvent,
        app::{build_server_app, spawn_server_thread},
        spawn_server,
    },
};

/// Enable running a listen server that the local client can connect to directly,
/// e.g. for single-player games.
#[derive(Default, Clone)]
pub struct SeismonListenServerPlugin {
    pub mode: ListenServerMode,
}

/// Where a listen server runs.
#[derive(Default, Clone)]
pub enum ListenServerMode {
    /// In the client's world.
    #[default]
    SameWorld,
    /// In a world of its own, on a thread of its own, so that it ticks independently of the
    /// client's frames.
    Thread {
        /// As for [`ListenServerMode::SubApp`].
        asset_sources: Arc<dyn Fn(&mut App) + Send + Sync>,
    },
}

/// The listen server that a client hosts.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
struct HostOf(Entity);

/// Attaches every client to the listen server.
#[expect(clippy::type_complexity, reason = "Factoring out `impl Trait` bounds is too messy")]
fn attach_clients(
    server: Entity,
) -> impl FnMut(Commands, Query<Entity, (With<ClientRoot>, Without<HostOf>)>, MessageWriter<HostRequest>)
{
    move |mut commands, clients, mut requests| {
        for client in &clients {
            commands.entity(client).insert((HostOf(server), LocalServer::default()));
            requests.write(HostRequest::ListCommands { server });
        }
    }
}

/// Connect the local client to the level that the local server just started loading.
fn connect_to_local_server(mut new_connection: MessageWriter<NewConnection>) {
    new_connection
        .write(NewConnection::Server(None, ConnectionStage::SignOn(SignOnStage::Prespawn)));
}

/// Drops any messages that were sent to or from the previous level, when a server in the same
/// world starts a new one. A server in another world has its link do this (see [`ServerLink`]).
///
/// [`ServerLink`]: crate::server::app::ServerLink
fn clear_stale_messages(
    mut events: MessageReader<ServerEvent>,
    mut client_messages: ResMut<Messages<ClientMessage>>,
    mut server_messages: ResMut<Messages<ServerMessage>>,
) {
    if events.read().any(|event| matches!(event, ServerEvent::LevelStarted { .. })) {
        client_messages.clear();
        server_messages.clear();
    }
}

/// Handles the listen server's events for the clients attached to it.
fn handle_server_events(
    mut commands: Commands,
    mut events: MessageReader<ServerEvent>,
    mut clients: Query<(Entity, &HostOf, &mut LocalServer)>,
    mut prints: MessageWriter<ConsolePrint>,
) {
    for event in events.read() {
        match event {
            ServerEvent::LevelStarted { .. } => commands.run_system_cached(connect_to_local_server),
            ServerEvent::LevelFailed { server } => {
                for (client, ..) in clients.iter().filter(|(_, host, _)| host.0 == *server) {
                    commands.trigger(RunCmd::new(client, Cmd::from("startdemos")));
                }
            }
            ServerEvent::ConsoleOutput { server, text, ty } => {
                for (client, ..) in clients.iter().filter(|(_, host, _)| host.0 == *server) {
                    prints.write(ConsolePrint { console: client, text: text.clone(), ty: *ty });
                }
            }
            ServerEvent::Status { server, active } => {
                for (.., mut local) in clients.iter_mut().filter(|(_, host, _)| host.0 == *server) {
                    local.set_active(*active);
                }
            }
            ServerEvent::Handled { host, count, .. } => {
                if let Ok((.., mut local)) = clients.get_mut(*host) {
                    local.set_handled(*count);
                }
            }
            ServerEvent::CommandList { server, names } => {
                for (.., mut local) in clients.iter_mut().filter(|(_, host, _)| host.0 == *server) {
                    local.set_commands(names.iter().cloned());
                }
            }
        }
    }
}

/// Passes on the commands that clients forward to the server they host.
fn forward_to_local_server(
    mut forwarded: MessageReader<ForwardToServer>,
    clients: Query<&HostOf>,
    mut requests: MessageWriter<HostRequest>,
) {
    for ForwardToServer { client, cmd, to } in forwarded.read() {
        if *to != ForwardTo::LocalServer {
            continue;
        }

        match clients.get(*client) {
            Ok(HostOf(server)) => {
                requests.write(HostRequest::RunCmd {
                    server: *server,
                    host: *client,
                    cmd: cmd.clone(),
                });
            }
            Err(_) => warn!("{client} doesn't host a server, so can't run \"{cmd}\" on one"),
        }
    }
}

/// Pauses the listen server while the game is in the background (i.e. the console or menu is
/// open), like Quake's single-player games. The server only pauses while the local client is its
/// only client.
fn pause_local_server(
    focus: Res<State<InputFocus>>,
    clients: Query<&HostOf>,
    mut requests: MessageWriter<HostRequest>,
) {
    let paused = *focus.get() != InputFocus::Game;
    requests.write_batch(clients.iter().map(|&HostOf(server)| HostRequest::SetHostPaused {
        server,
        client_id: LOCAL_CLIENT_ID,
        paused,
    }));
}

fn shutdown_on_remote_connect(
    mut new_connections: MessageReader<NewConnection>,
    clients: Query<&HostOf>,
    mut requests: MessageWriter<HostRequest>,
) {
    // If we connect to a remote server, i.e. `NewConnection::Server` with a `QSocket`,
    // shut down the listen server session.
    if new_connections.read().any(|conn| matches!(conn, NewConnection::Server(Some(_), _))) {
        let mut servers = clients.iter().map(|host| host.0).collect::<Vec<_>>();
        servers.sort_unstable();
        servers.dedup();
        requests.write_batch(servers.into_iter().map(|server| HostRequest::Shutdown { server }));
    }
}

impl Plugin for SeismonListenServerPlugin {
    fn build(&self, app: &mut App) {
        let server = match &self.mode {
            ListenServerMode::SameWorld => {
                app.add_plugins(SeismonServerPlugin)
                    .add_systems(PostUpdate, clear_stale_messages.before(handle_server_events));
                spawn_server(app.world_mut()).id()
            }
            ListenServerMode::Thread { asset_sources } => {
                let server_app = build_server_app(app, |server| asset_sources(server));
                spawn_server_thread(app, server_app)
            }
        };

        // Clients are attached before they run their first commands.
        app.add_systems(PreUpdate, attach_clients(server).before(CommandsSystems))
            .add_systems(
                PostUpdate,
                (
                    forward_to_local_server,
                    handle_server_events,
                    pause_local_server.run_if(
                        state_changed::<InputFocus>.or_else(any_match_filter::<Added<HostOf>>),
                    ),
                ),
            )
            .add_systems(Last, shutdown_on_remote_connect.run_if(on_message::<NewConnection>));
    }
}
