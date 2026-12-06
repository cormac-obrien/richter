//! Glue for running a listen server that the local client connects to in-process, e.g. for
//! single-player games.
//!
//! This is the only module that depends on both [`crate::client`] and [`crate::server`]; neither
//! of those depends on the other. It talks to the server only through [`HostRequest`]s and
//! [`ServerEvent`]s, so that the server could run in another world.

use std::{collections::HashMap, sync::Arc};

use bevy::prelude::*;
use bevy_mod_commands::{Cmd, CommandsSystems, CvarValue, Registry, RunCmd, SetCvar};

use crate::{
    client::{
        ClientRoot, ConnectionStage, LocalClientReplicatedCvarsWhitelist, LocalServer,
        NewConnection,
        console::{ForwardTo, ForwardToServer},
        input::InputFocus,
    },
    common::{
        console::ConsolePrint,
        net::{ClientMessage, LOCAL_CLIENT_ID, ServerMessage, SignOnStage},
    },
    server::{
        LocalClientRequest, SeismonServerPlugin, ServerEvent,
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
struct LocalClientOf(Entity);

/// The values of a client's cvars that are replicated to the locally-hosted server.
///
/// This breaks Quake's expected client/server split, but some mods are single-player only and
/// rely on the client and server sharing a cvar registry.
#[derive(Component, Debug, Default)]
struct LocalClientReplicatedCvarValues {
    /// The client registry's [`Registry::cvar_generation`] when they were sent, or `None` if
    /// nothing has been sent yet.
    generation: Option<u64>,
    values: HashMap<String, CvarValue>,
}

/// Attaches every client to the listen server.
#[expect(clippy::type_complexity, reason = "Factoring out `impl Trait` bounds is too messy")]
fn attach_clients(
    server: Entity,
) -> impl FnMut(
    Commands,
    Query<Entity, (With<ClientRoot>, Without<LocalClientOf>)>,
    MessageWriter<LocalClientRequest>,
) {
    move |mut commands, clients, mut requests| {
        for client in &clients {
            commands.entity(client).insert((
                LocalClientOf(server),
                LocalServer::default(),
                LocalClientReplicatedCvarValues::default(),
            ));
            requests.write(LocalClientRequest::ListCommands { server });
        }
    }
}

/// The cvars called `whitelist` whose values in `registry` differ from those in `sent`, which is
/// updated to match. Names that `registry` doesn't have are skipped.
fn changed_local_client_replicated_cvars(
    registry: &Registry,
    whitelist: &[&str],
    sent: &mut HashMap<String, CvarValue>,
) -> Vec<(String, CvarValue)> {
    whitelist
        .iter()
        .filter_map(|&name| {
            let value = registry.cvar_value(name).ok()?;
            if sent.get(name) == Some(&value) {
                return None;
            }
            sent.insert(name.to_owned(), value.clone());
            Some((name.to_owned(), value))
        })
        .collect()
}

/// Keeps the server's copy of the cvars in each client's [`LocalClientReplicatedCvarsWhitelist`]
/// up to date, sending all of them once the client is attached, and then the ones that changed.
///
/// Runs after [`attach_clients`], so that the server has them before it runs any of the client's
/// commands (e.g. `map`).
fn sync_local_client_cvars(
    mut clients: Query<(
        &LocalClientOf,
        &Registry,
        &LocalClientReplicatedCvarsWhitelist,
        &mut LocalClientReplicatedCvarValues,
    )>,
    mut requests: MessageWriter<LocalClientRequest>,
) {
    for (&LocalClientOf(server), registry, whitelist, mut sent) in &mut clients {
        let generation = registry.cvar_generation();
        if sent.generation == Some(generation) {
            continue;
        }
        sent.generation = Some(generation);

        let cvars = changed_local_client_replicated_cvars(registry, whitelist.0, &mut sent.values);
        if !cvars.is_empty() {
            requests.write(LocalClientRequest::ReplicateLocalClientCvars { server, cvars });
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
    mut clients: Query<(Entity, &LocalClientOf, &mut LocalServer)>,
    replicated_cvars: Query<&LocalClientReplicatedCvarsWhitelist>,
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
            ServerEvent::SetLocalClientCvar { server, name, value } => {
                for (client, ..) in clients.iter().filter(|(_, client, _)| client.0 == *server) {
                    // The server can only set the cvars that it was sent.
                    if replicated_cvars.get(client).is_ok_and(|names| names.0.contains(&&**name)) {
                        commands.trigger(SetCvar::new(client, name.clone(), value.clone()));
                    }
                }
            }
        }
    }
}

/// Passes on the commands that clients forward to the server they host.
fn forward_to_local_server(
    mut forwarded: MessageReader<ForwardToServer>,
    clients: Query<&LocalClientOf>,
    mut requests: MessageWriter<LocalClientRequest>,
) {
    for ForwardToServer { client, cmd, to } in forwarded.read() {
        if *to != ForwardTo::LocalServer {
            continue;
        }

        match clients.get(*client) {
            Ok(LocalClientOf(server)) => {
                requests.write(LocalClientRequest::RunCmd {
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
    clients: Query<&LocalClientOf>,
    mut requests: MessageWriter<LocalClientRequest>,
) {
    let paused = *focus.get() != InputFocus::Game;
    requests.write_batch(clients.iter().map(|&LocalClientOf(server)| {
        LocalClientRequest::SetPaused { server, client_id: LOCAL_CLIENT_ID, paused }
    }));
}

fn shutdown_on_remote_connect(
    mut new_connections: MessageReader<NewConnection>,
    clients: Query<&LocalClientOf>,
    mut requests: MessageWriter<LocalClientRequest>,
) {
    // If we connect to a remote server, i.e. `NewConnection::Server` with a `QSocket`,
    // shut down the listen server session.
    if new_connections.read().any(|conn| matches!(conn, NewConnection::Server(Some(_), _))) {
        let mut servers = clients.iter().map(|host| host.0).collect::<Vec<_>>();
        servers.sort_unstable();
        servers.dedup();
        requests
            .write_batch(servers.into_iter().map(|server| LocalClientRequest::Shutdown { server }));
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
        app.add_systems(
            PreUpdate,
            (attach_clients(server), sync_local_client_cvars).chain().before(CommandsSystems),
        )
        .add_systems(
            PostUpdate,
            (
                forward_to_local_server,
                handle_server_events,
                pause_local_server.run_if(
                    state_changed::<InputFocus>.or_else(any_match_filter::<Added<LocalClientOf>>),
                ),
            ),
        )
        .add_systems(Last, shutdown_on_remote_connect.run_if(on_message::<NewConnection>));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_local_client_replicated_cvars_sends_only_changes() {
        let mut registry = Registry::new();
        registry.insert_cvar("viewsize", "100", "");
        registry.insert_cvar("crosshair", "1", "");
        registry.insert_cvar("not_hosted", "1", "");
        let names = ["viewsize", "crosshair", "missing"];
        let mut sent = HashMap::new();

        // Everything that exists, at first.
        let mut first = changed_local_client_replicated_cvars(&registry, &names, &mut sent);
        first.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            first,
            [
                ("crosshair".to_owned(), CvarValue::from("1")),
                ("viewsize".to_owned(), CvarValue::from("100")),
            ]
        );

        // Then only what changed.
        registry.set_cvar("viewsize", "120").unwrap();
        registry.set_cvar("not_hosted", "2").unwrap();
        assert_eq!(
            changed_local_client_replicated_cvars(&registry, &names, &mut sent),
            [("viewsize".to_owned(), CvarValue::from("120"))]
        );
        assert!(changed_local_client_replicated_cvars(&registry, &names, &mut sent).is_empty());
    }
}
