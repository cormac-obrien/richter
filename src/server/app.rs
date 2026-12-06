//! Running a server in a world of its own, as a [`SubApp`].
//!
//! [`build_server_app`] builds the sub-app, with its own [`AssetServer`] over the same asset
//! sources as its host. Maps are loaded once, by the host, and shared with the server (see
//! [`crate::common::shared_asset`]). The sub-app is then either updated by the host after each of
//! its own updates ([`insert_server_app`]), or run on a thread of its own ([`spawn_server_thread`]).
//! Either way, [`HostLink`] and [`ServerLink`] pass messages between the two worlds.

use std::{thread::JoinHandle, time::Instant};

use bevy::{
    app::{AppLabel, ScheduleRunnerPlugin},
    ecs::message::MessageCursor,
    prelude::*,
};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use seismon_bsp::bsp::Bsp;

use super::{
    LocalClientRequest, SeismonServerPlugin, ServerEvent, clock::ServerClock, spawn_server,
};
use crate::common::{
    net::{ClientMessage, ServerMessage},
    shared_asset::{SharedAssetCache, add_shared_loader, add_shared_source},
};

/// The label of a server [`SubApp`] (see [`build_server_app`]).
#[derive(AppLabel, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServerApp;

/// A server running in a world of its own, before it is inserted into its host.
pub struct ServerSubApp {
    pub sub_app: SubApp,
    /// The server entity, in the sub-app's world.
    pub server: Entity,
}

/// Builds a server in a world of its own, for a host whose world is `host`.
///
/// `asset_sources` registers the server's asset sources (e.g. with `PakfilePlugin`), which should
/// be the host's. The host keeps loading maps, which it shares with the server, so `host` must be
/// able to load [`Bsp`]s.
pub fn build_server_app(host: &mut App, asset_sources: impl FnOnce(&mut App)) -> ServerSubApp {
    let bsp_cache: SharedAssetCache<Bsp> = add_shared_source(host);
    let host_assets = host.world().resource::<AssetServer>().clone();

    let mut app = App::new();
    asset_sources(&mut app);
    app.add_plugins((
        MinimalPlugins.build().disable::<ScheduleRunnerPlugin>(),
        AssetPlugin::default(),
        bevy::world_serialization::WorldSerializationPlugin,
    ));
    add_shared_loader(&mut app, host_assets, bsp_cache);
    app.add_plugins(SeismonServerPlugin);
    app.finish();
    app.cleanup();

    let server = spawn_server(app.world_mut()).id();

    let sub_app = std::mem::replace(app.main_mut(), SubApp::new());

    ServerSubApp { sub_app, server }
}

/// Inserts a server built with [`build_server_app`] into `host`, which updates it after each of its
/// own updates. Returns the server entity, in the server's world.
pub fn insert_server_app(
    host: &mut App,
    ServerSubApp { mut sub_app, server }: ServerSubApp,
) -> Entity {
    add_link_messages(host);
    host.init_resource::<HostLink>();
    sub_app.init_resource::<ServerLink>();

    sub_app.set_extract(|host, server| {
        host.resource_scope(|host, mut host_link: Mut<HostLink>| {
            server.resource_scope(|server, mut server_link: Mut<ServerLink>| {
                let to_host = server_link.outgoing(server);
                host_link.incoming(host, to_host);
                let to_server = host_link.outgoing(host);
                ServerLink::incoming(server, to_server);
            });
        });
    });
    host.insert_sub_app(ServerApp, sub_app);

    server
}

/// Runs a server built with [`build_server_app`] on a thread of its own, at its own tick rate.
/// Returns the server entity, in the server's world.
///
/// The thread stops when `host`'s world is dropped, and `host` exits with an error if the thread
/// panics.
pub fn spawn_server_thread(
    host: &mut App,
    ServerSubApp { sub_app, server }: ServerSubApp,
) -> Entity {
    add_link_messages(host);

    let (to_server, server_rx) = crossbeam_channel::unbounded();
    let (server_tx, from_server) = crossbeam_channel::unbounded();
    let thread = std::thread::Builder::new()
        .name("Server thread".into())
        .spawn(move || run_server_thread(sub_app, server_rx, server_tx))
        .expect("Failed to spawn the server thread");

    host.insert_resource(ServerThread {
        to_server: Some(to_server),
        from_server,
        thread: Some(thread),
        link: HostLink::default(),
    })
    .add_systems(PreUpdate, receive_from_server_thread)
    .add_systems(Last, send_to_server_thread);

    server
}

fn add_link_messages(host: &mut App) {
    host.add_message::<ClientMessage>()
        .add_message::<ServerMessage>()
        .add_message::<LocalClientRequest>()
        .add_message::<ServerEvent>();
}

/// A message from a host to its server.
#[derive(Debug, Clone)]
pub enum ToServer {
    Client(ClientMessage),
    Host(LocalClientRequest),
}

/// A message from a server to its host.
#[derive(Debug, Clone)]
pub enum ToHost {
    Server(ServerMessage),
    Event(ServerEvent),
}

/// The host's half of the link to a server in another world. Collects the [`ClientMessage`]s and
/// [`HostRequest`]s written in the host's world, and writes the server's messages into it.
///
/// Messages are read with cursors rather than drained, so that other readers still see them.
#[derive(Resource, Default)]
pub struct HostLink {
    client_messages: MessageCursor<ClientMessage>,
    host_requests: MessageCursor<LocalClientRequest>,
}

impl HostLink {
    /// The messages for the server written since the last call.
    pub fn outgoing(&mut self, host: &World) -> Vec<ToServer> {
        let client = self.client_messages.read(host.resource::<Messages<ClientMessage>>());
        let requests = self.host_requests.read(host.resource::<Messages<LocalClientRequest>>());
        client.cloned().map(ToServer::Client).chain(requests.cloned().map(ToServer::Host)).collect()
    }

    /// Writes the messages that the server sent in one of its updates into the host's world.
    pub fn incoming(&mut self, host: &mut World, batch: Vec<ToHost>) {
        // Messages sent to or from the previous level are stale once a new one starts. The host
        // only finds out about the new level after a delay, so its link drops them.
        let level_started =
            batch.iter().any(|msg| matches!(msg, ToHost::Event(ServerEvent::LevelStarted { .. })));
        if level_started {
            self.client_messages.read(host.resource::<Messages<ClientMessage>>()).for_each(drop);
            host.resource_mut::<Messages<ClientMessage>>().clear();
            host.resource_mut::<Messages<ServerMessage>>().clear();
        }

        for msg in batch {
            match msg {
                // A new level's first messages are sent no earlier than the update after it starts,
                // so the server's messages from the same update are for the previous level.
                ToHost::Server(_) if level_started => {}
                ToHost::Server(msg) => {
                    host.write_message(msg);
                }
                ToHost::Event(event) => {
                    host.write_message(event);
                }
            }
        }
    }
}

/// The server's half of the link to its host, in the server's world. Collects the
/// [`ServerMessage`]s and [`ServerEvent`]s written in the server's world.
#[derive(Resource, Default)]
pub struct ServerLink {
    server_messages: MessageCursor<ServerMessage>,
    server_events: MessageCursor<ServerEvent>,
}

impl ServerLink {
    /// The messages for the host written since the last call.
    pub fn outgoing(&mut self, server: &World) -> Vec<ToHost> {
        let messages = self.server_messages.read(server.resource::<Messages<ServerMessage>>());
        let events = self.server_events.read(server.resource::<Messages<ServerEvent>>());
        messages.cloned().map(ToHost::Server).chain(events.cloned().map(ToHost::Event)).collect()
    }

    /// Writes messages from the host into the server's world.
    pub fn incoming(server: &mut World, msgs: impl IntoIterator<Item = ToServer>) {
        for msg in msgs {
            match msg {
                ToServer::Client(msg) => {
                    server.write_message(msg);
                }
                ToServer::Host(request) => {
                    server.write_message(request);
                }
            }
        }
    }
}

/// A server running on its own thread (see [`spawn_server_thread`]). A resource in the host's
/// world.
#[derive(Resource)]
pub struct ServerThread {
    /// Dropped to stop the thread.
    to_server: Option<Sender<Vec<ToServer>>>,
    /// Each item is the output of one of the server's updates.
    from_server: Receiver<Vec<ToHost>>,
    thread: Option<JoinHandle<()>>,
    link: HostLink,
}

impl Drop for ServerThread {
    fn drop(&mut self) {
        self.to_server = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            error!("The server thread panicked");
        }
    }
}

fn receive_from_server_thread(world: &mut World) {
    world.resource_scope(|world, mut thread: Mut<ServerThread>| {
        let ServerThread { from_server, link, .. } = &mut *thread;
        for batch in from_server.try_iter() {
            link.incoming(world, batch);
        }

        if thread.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            error!("The server thread stopped unexpectedly");
            world.write_message(AppExit::error());
        }
    });
}

fn send_to_server_thread(world: &mut World) {
    world.resource_scope(|world, mut thread: Mut<ServerThread>| {
        let msgs = thread.link.outgoing(world);
        if !msgs.is_empty()
            && let Some(to_server) = &thread.to_server
        {
            // If the thread has stopped, `receive_from_server_thread` reports it.
            let _ = to_server.send(msgs);
        }
    });
}

/// The server thread's loop: handles messages from the host, updates the server, sends its
/// output, and waits for the next tick. Messages which arrive while waiting are queued for the
/// next update, so that the server isn't updated more often than it ticks.
fn run_server_thread(
    mut sub_app: SubApp,
    from_host: Receiver<Vec<ToServer>>,
    to_host: Sender<Vec<ToHost>>,
) {
    let mut link = ServerLink::default();
    loop {
        // Handle every message that has arrived, so that the update sees them all.
        loop {
            match from_host.try_recv() {
                Ok(msgs) => ServerLink::incoming(sub_app.world_mut(), msgs),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        let updated_at = Instant::now();
        sub_app.update();

        let msgs = link.outgoing(sub_app.world());
        if !msgs.is_empty() && to_host.send(msgs).is_err() {
            return;
        }

        // Measured from the start of the update, which is when the clock last read the time.
        let next_tick = updated_at + sub_app.world().resource::<ServerClock>().until_next_tick();
        while Instant::now() < next_tick {
            match from_host.recv_deadline(next_tick) {
                Ok(msgs) => ServerLink::incoming(sub_app.world_mut(), msgs),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}
