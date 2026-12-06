//! Requests from a server's host (e.g. the local client of a listen server), and the replies that
//! let the host know when they have been dealt with.
//!
//! These are messages in the server's world, so a host in the same world writes and reads them
//! directly, and a host in another world forwards them (see [`crate::listen`]).

use std::collections::HashMap;

use bevy::{ecs::entity::EntityHashMap, prelude::*};
use bevy_mod_commands::{Cmd, CommandsSystems, CvarValue, PendingCommands, Registry, RunCmd};

use super::{PendingLevel, Server, ServerEvent, Session, end_session, server_registry};
use crate::common::console::{LocalClientReplicatedCvars, changed_cvars};

/// A request to a server from a local client.
#[derive(Message, Debug, Clone)]
pub enum LocalClientRequest {
    /// Run a command on the server's own console.
    ///
    /// `host` identifies the requester in the [`ServerEvent::Handled`] replies. The server doesn't
    /// otherwise use it, so it can be an entity in another world.
    RunCmd { server: Entity, host: Entity, cmd: Cmd<'static> },
    /// End the server's session, e.g. because its host connected to another server.
    Shutdown { server: Entity },
    /// Reply with a [`ServerEvent::CommandList`].
    ListCommands { server: Entity },
    /// Whether the host's own client, in slot `client_id`, has its game in the background (e.g.
    /// its console or menu is open). The server is paused meanwhile, but only while that client
    /// is its only one, like Quake pausing single-player games.
    SetPaused { server: Entity, client_id: usize, paused: bool },
    /// The current values of the host's cvars that the server can see (see [`LocalClientReplicatedCvars`]): all of
    /// them at first, and then the ones that have changed.
    ReplicateLocalClientCvars { server: Entity, cvars: Vec<(String, CvarValue)> },
    /// Send [`ServerEvent::ReplicateLocalServerCvars`] with all of the server's cvars, and again
    /// whenever any of them change.
    SubscribeServerCvars { server: Entity },
    /// Stop sending [`ServerEvent::ReplicateLocalServerCvars`].
    UnsubscribeServerCvars { server: Entity },
}

/// On a [`Server`] entity whose cvars are replicated to its local client (see
/// [`LocalClientRequest::SubscribeServerCvars`]): what has been sent so far.
#[derive(Component, Debug, Default)]
struct LocalServerCvarsSent {
    /// The server registry's [`Registry::cvar_generation`] when they were sent, or `None` if
    /// nothing has been sent yet.
    generation: Option<u64>,
    values: HashMap<String, CvarValue>,
}

/// On a [`Server`] entity where a local client has asked for it to be paused (see
/// [`HostRequest::SetPaused`]).
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LocalPause {
    /// The slot of the local client.
    pub client_id: usize,
}

/// The [`LocalClientRequest::RunCmd`]s that a server has received from each host, and how many of those
/// it has reported as handled.
#[derive(Component, Default, Debug)]
struct LocalClientCommands {
    received: EntityHashMap<u64>,
    reported: EntityHashMap<u64>,
}

pub(super) fn build(app: &mut App) {
    app.add_message::<LocalClientRequest>()
        .add_systems(PreUpdate, handle_host_requests.before(CommandsSystems))
        .add_systems(
            Last,
            (
                report_status,
                report_handled,
                report_local_client_cvar_changes,
                report_local_server_cvars,
            )
                .chain(),
        );
}

fn handle_host_requests(world: &mut World) {
    let requests = world.resource_mut::<Messages<LocalClientRequest>>().drain().collect::<Vec<_>>();

    for request in requests {
        match request {
            LocalClientRequest::RunCmd { server, host, cmd } => {
                let Ok(mut server_entity) = world.get_entity_mut(server) else {
                    warn!("Host request for {server}, which doesn't exist");
                    continue;
                };
                if !server_entity.contains::<LocalClientCommands>() {
                    server_entity.insert(LocalClientCommands::default());
                }
                let mut commands =
                    server_entity.get_mut::<LocalClientCommands>().expect("Inserted above");
                *commands.received.entry(host).or_default() += 1;

                world.trigger(RunCmd::new(server, cmd));
            }
            LocalClientRequest::Shutdown { server } => {
                let runs_session = world.get_resource::<Session>().map(Session::server);
                let loads_level = world.get_resource::<PendingLevel>().map(|level| level.server);

                if loads_level == Some(server) {
                    world.remove_resource::<PendingLevel>();
                }
                if runs_session == Some(server) {
                    end_session(world);
                }
            }
            LocalClientRequest::ListCommands { server } => {
                if world.get::<Server>(server).is_none() {
                    continue;
                }
                let names =
                    server_registry(world, server).all_names().map(ToString::to_string).collect();
                world.write_message(ServerEvent::CommandList { server, names });
            }
            LocalClientRequest::SetPaused { server, client_id, paused } => {
                let Ok(mut server_entity) = world.get_entity_mut(server) else {
                    warn!("Host request for {server}, which doesn't exist");
                    continue;
                };
                if !server_entity.contains::<Server>() {
                    warn!("Host request for {server}, which isn't a server");
                    continue;
                }

                if paused {
                    server_entity.insert(LocalPause { client_id });
                } else {
                    server_entity.remove::<LocalPause>();
                }
            }
            LocalClientRequest::ReplicateLocalClientCvars { server, cvars } => {
                let Ok(mut server_entity) = world.get_entity_mut(server) else {
                    warn!("Host request for {server}, which doesn't exist");
                    continue;
                };
                if !server_entity.contains::<Server>() {
                    warn!("Host request for {server}, which isn't a server");
                    continue;
                }

                server_entity
                    .entry::<LocalClientReplicatedCvars>()
                    .or_default()
                    .get_mut()
                    .update(cvars);
            }
            LocalClientRequest::SubscribeServerCvars { server } => {
                let Ok(mut server_entity) = world.get_entity_mut(server) else {
                    warn!("Host request for {server}, which doesn't exist");
                    continue;
                };
                if !server_entity.contains::<Server>() {
                    warn!("Host request for {server}, which isn't a server");
                    continue;
                }

                // Resubscribing sends everything again.
                server_entity.insert(LocalServerCvarsSent::default());
            }
            LocalClientRequest::UnsubscribeServerCvars { server } => {
                if let Ok(mut server_entity) = world.get_entity_mut(server) {
                    server_entity.remove::<LocalServerCvarsSent>();
                }
            }
        }
    }
}

/// Sends [`ServerEvent::Status`] for each server whose status changed.
fn report_status(
    servers: Query<Entity, With<Server>>,
    session: Option<Res<Session>>,
    pending: Option<Res<PendingLevel>>,
    mut reported: Local<EntityHashMap<bool>>,
    mut events: MessageWriter<ServerEvent>,
) {
    reported.retain(|server, _| servers.contains(*server));

    for server in &servers {
        let active = session.as_ref().is_some_and(|session| session.server() == server)
            || pending.as_ref().is_some_and(|pending| pending.server == server);

        if reported.insert(server, active) != Some(active) {
            events.write(ServerEvent::Status { server, active });
        }
    }
}

/// Sends [`ServerEvent::Handled`] once a server has run all of a host's commands.
///
/// Ordered after [`report_status`], so that the host sees a level that a command started before
/// it sees that the command was handled.
// TODO: A command that continues over several frames (e.g. `exec`) counts as handled once it has
//       started, as the queue is empty by then.
fn report_handled(
    mut servers: Query<(Entity, &mut LocalClientCommands, &PendingCommands)>,
    mut events: MessageWriter<ServerEvent>,
) {
    for (server, mut commands, pending) in &mut servers {
        if !pending.is_empty() {
            continue;
        }

        let LocalClientCommands { received, reported } = &mut *commands;
        for (&host, &count) in received.iter() {
            if reported.insert(host, count) != Some(count) {
                events.write(ServerEvent::Handled { server, host, count });
            }
        }
    }
}

/// Sends [`ServerEvent::SetLocalClientCvar`] for the host's cvars that the server has set.
fn report_local_client_cvar_changes(
    mut servers: Query<(Entity, &mut LocalClientReplicatedCvars), With<Server>>,
    mut events: MessageWriter<ServerEvent>,
) {
    for (server, mut cvars) in &mut servers {
        events.write_batch(
            cvars
                .bypass_change_detection()
                .take_changed()
                .into_iter()
                .map(|(name, value)| ServerEvent::SetLocalClientCvar { server, name, value }),
        );
    }
}

/// Sends [`ServerEvent::ReplicateLocalServerCvars`] for the server's cvars that changed since they
/// were last sent, on each server whose local client has subscribed to them.
fn report_local_server_cvars(
    mut servers: Query<(Entity, &Registry, &mut LocalServerCvarsSent), With<Server>>,
    mut events: MessageWriter<ServerEvent>,
) {
    for (server, registry, mut sent) in &mut servers {
        let generation = registry.cvar_generation();
        if sent.generation == Some(generation) {
            continue;
        }
        sent.generation = Some(generation);

        let cvars = changed_cvars(registry, registry.cvar_names(), &mut sent.values);
        if !cvars.is_empty() {
            events.write(ServerEvent::ReplicateLocalServerCvars { server, cvars });
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_mod_commands::{ExecResult, RegisterCmdExt as _};
    use clap::Parser;

    use super::*;
    use crate::common::console::SeismonConsoleCorePlugin;

    #[derive(Parser)]
    #[command(name = "count")]
    struct Count;

    #[derive(Resource, Default)]
    struct Counted(Vec<Entity>);

    fn app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, SeismonConsoleCorePlugin::new()))
            .add_message::<ServerEvent>()
            .init_resource::<Counted>();
        build(&mut app);

        let server = app
            .world_mut()
            .spawn((Server, PendingCommands::new()))
            .command(|In((caller, Count)): In<(Entity, Count)>, mut counted: ResMut<Counted>| {
                counted.0.push(caller);
                ExecResult::default()
            })
            .cvar("sv_test", "1", "")
            .id();

        (app, server)
    }

    fn events(app: &mut App) -> Vec<ServerEvent> {
        app.world_mut().resource_mut::<Messages<ServerEvent>>().drain().collect()
    }

    #[test]
    fn run_cmd_runs_on_server_console_and_is_acknowledged() {
        let (mut app, server) = app();
        let host = app.world_mut().spawn_empty().id();

        app.update();
        assert!(matches!(
            events(&mut app)[..],
            [ServerEvent::Status { server: s, active: false }] if s == server
        ));

        for _ in 0..2 {
            app.world_mut().write_message(LocalClientRequest::RunCmd {
                server,
                host,
                cmd: Cmd::from("count"),
            });
        }
        app.update();

        assert_eq!(app.world().resource::<Counted>().0, [server, server]);
        assert!(matches!(
            events(&mut app)[..],
            [ServerEvent::Handled { server: s, host: h, count: 2 }] if s == server && h == host
        ));

        // Nothing new to report.
        app.update();
        assert!(events(&mut app).is_empty());
    }

    #[test]
    fn set_host_paused_toggles_pause() {
        let (mut app, server) = app();

        app.world_mut().write_message(LocalClientRequest::SetPaused {
            server,
            client_id: 0,
            paused: true,
        });
        app.update();
        assert_eq!(app.world().get::<LocalPause>(server), Some(&LocalPause { client_id: 0 }));

        app.world_mut().write_message(LocalClientRequest::SetPaused {
            server,
            client_id: 0,
            paused: false,
        });
        app.update();
        assert_eq!(app.world().get::<LocalPause>(server), None);
    }

    #[test]
    fn host_cvars_are_mirrored_and_set() {
        let (mut app, server) = app();
        app.update();
        events(&mut app);

        app.world_mut().write_message(LocalClientRequest::ReplicateLocalClientCvars {
            server,
            cvars: vec![
                ("viewsize".to_owned(), "100".into()),
                ("crosshair".to_owned(), "1".into()),
            ],
        });
        app.update();
        app.world_mut().write_message(LocalClientRequest::ReplicateLocalClientCvars {
            server,
            cvars: vec![("viewsize".to_owned(), "110".into())],
        });
        app.update();

        let mut cvars =
            app.world_mut().get_mut::<LocalClientReplicatedCvars>(server).expect("Inserted");
        assert_eq!(cvars.get("viewsize"), Some(&"110".into()));
        assert_eq!(cvars.get("crosshair"), Some(&"1".into()));
        assert!(!cvars.set("missing", "1".into()));
        assert!(cvars.set("viewsize", "120".into()));
        assert_eq!(cvars.get("viewsize"), Some(&"120".into()));
        app.update();

        assert!(matches!(
            &events(&mut app)[..],
            [ServerEvent::SetLocalClientCvar { server: s, name, value }]
                if *s == server && name == "viewsize" && value.as_str() == "120"
        ));
    }

    #[test]
    fn list_commands_replies_with_names() {
        let (mut app, server) = app();
        app.world_mut().write_message(LocalClientRequest::ListCommands { server });
        app.update();

        let names = events(&mut app)
            .into_iter()
            .find_map(|event| match event {
                ServerEvent::CommandList { names, .. } => Some(names),
                _ => None,
            })
            .expect("Replied with a command list");
        assert!(names.contains(&"count".to_owned()));
        assert!(names.contains(&"sv_test".to_owned()));
    }

    fn replicated_server_cvars(app: &mut App) -> Vec<Vec<(String, CvarValue)>> {
        events(app)
            .into_iter()
            .filter_map(|event| match event {
                ServerEvent::ReplicateLocalServerCvars { cvars, .. } => Some(cvars),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn subscribed_server_cvars_are_replicated() {
        let (mut app, server) = app();

        // Nothing is sent before the local client subscribes.
        app.update();
        assert!(replicated_server_cvars(&mut app).is_empty());

        // Then every cvar, once.
        app.world_mut().write_message(LocalClientRequest::SubscribeServerCvars { server });
        app.update();
        assert_eq!(replicated_server_cvars(&mut app), [vec![("sv_test".to_owned(), "1".into())]]);
        app.update();
        assert!(replicated_server_cvars(&mut app).is_empty());

        // Then only the ones that change, including new ones.
        let mut registry = app.world_mut().get_mut::<Registry>(server).expect("Has a registry");
        registry.set_cvar("sv_test", "2").unwrap();
        registry.insert_cvar("sv_new", "3", "");
        app.update();
        let mut changed = replicated_server_cvars(&mut app).concat();
        changed.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            changed,
            [("sv_new".to_owned(), "3".into()), ("sv_test".to_owned(), "2".into())]
        );
    }
}
