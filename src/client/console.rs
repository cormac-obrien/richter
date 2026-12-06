//! Rendering and client-side behaviour of the console.
//!
//! The console core (command execution, line editing, output buffering) lives in
//! [`crate::common::console`].

use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
    time::Duration,
};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_mod_commands::{Cmd, CommandOutput, CvarCache, CvarCacheExt as _, OutputType, Registry};
use seismon_utils::{QStr, QString};
use serde::Deserialize;

use crate::{
    client::{
        ClientRoot, Connection, Disconnect, LocalServer, NewConnection, csqc::hooks::CsqcCommands,
        input::InputFocus, text::AtlasText,
    },
    common::{
        console::{
            ConsoleInput, ConsoleOutput, ConsolePrint, ConsoleText, SeismonConsoleCorePlugin,
            Timestamp, millis_i64,
        },
        net::{ClientCmd, ClientMessage, ClientPayload, MessageKind},
    },
};

pub struct SeismonConsoleRenderPlugin;

impl Plugin for SeismonConsoleRenderPlugin {
    fn build(&self, app: &mut App) {
        warn!(target: "console", "Console history unimplemented for now");

        fn resize_small(mut console_ui: Query<&mut Node, With<ConsoleUi>>) {
            for mut style in &mut console_ui {
                style.height = Val::Percent(30.);
            }
        }

        fn resize_large(mut console_ui: Query<&mut Node, With<ConsoleUi>>) {
            for mut style in &mut console_ui {
                style.height = Val::Percent(100.);
            }
        }

        app.add_plugins(SeismonConsoleCorePlugin::new())
            .cache_cvars::<ClientRoot, ConsoleVars>()
            .add_message::<ForwardToServer>()
            .init_resource::<ConsoleOutput>()
            .insert_resource(ConsoleInput::new(Default::default()).unwrap())
            .init_resource::<RenderConsoleOutput>()
            .init_resource::<RenderConsoleInput>()
            .init_resource::<ConsoleAlertSettings>()
            .add_systems(
                Startup,
                (systems::startup::init_alert_output, systems::startup::init_console),
            )
            .add_systems(
                PreUpdate,
                (
                    resize_large.run_if(on_message::<Disconnect>),
                    resize_small.run_if(on_message::<NewConnection>),
                ),
            )
            .add_systems(
                Update,
                (
                    systems::update_render_console,
                    systems::write_alert,
                    // Every frame, as the console may have been opened or resized.
                    systems::write_console_out.after(systems::update_render_console),
                    systems::write_center_print.run_if(resource_changed::<RenderConsoleOutput>),
                    systems::write_console_in.run_if(resource_changed::<RenderConsoleInput>),
                    systems::update_console_visibility.run_if(state_changed::<InputFocus>),
                ),
            )
            .add_systems(PostUpdate, (systems::write_command_output, systems::forward_to_server));
    }
}

/// Sends a command from a client to a server, e.g. a command the client doesn't know, or the
/// server's half of `reset`. Write these with [`ForwardCmds`], which picks the server.
#[derive(Message, Debug, Clone)]
pub struct ForwardToServer {
    /// The client entity that ran the command.
    pub client: Entity,
    pub cmd: Cmd<'static>,
    pub to: ForwardTo,
}

/// Where a [`ForwardToServer`] goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardTo {
    /// The console of the server that the client hosts (see [`LocalServer`]), as Quake runs host
    /// commands such as `map`.
    LocalServer,
    /// The server that the client is playing on, as the client's player (Quake's
    /// `Cmd_ForwardToServer`).
    Connection,
}

/// Forwards commands from a client to a server.
#[derive(SystemParam)]
pub struct ForwardCmds<'w, 's> {
    forward: MessageWriter<'w, ForwardToServer>,
    local: Query<'w, 's, &'static mut LocalServer>,
    conn: Option<Res<'w, Connection>>,
}

impl ForwardCmds<'_, '_> {
    /// The server that `client` hosts, if it hosts one.
    pub fn local_server(&self, client: Entity) -> Option<&LocalServer> {
        self.local.get(client).ok()
    }

    /// Whether `client` is playing a game on a server that it hosts (and not a demo).
    pub fn playing_local_game(&self, client: Entity) -> bool {
        self.conn.as_ref().is_some_and(|conn| !conn.is_demo())
            && self.local_server(client).is_some_and(LocalServer::is_active)
    }

    /// Forwards `cmd`, run by `client`.
    ///
    /// While the client is playing on a server, commands go to that server, as the client's
    /// player. Otherwise (e.g. at startup or in a demo), they go to the console of the server that
    /// the client hosts. The hosted server's own commands always go to it, as Quake's host
    /// commands do.
    pub fn forward(&mut self, client: Entity, cmd: Cmd<'static>) {
        let playing = self.conn.as_ref().is_some_and(|conn| !conn.is_demo());

        let to = match self.local.get_mut(client) {
            Ok(mut local) if !playing || (!local.is_active() && local.has_command(&cmd.0.name)) => {
                local.record_sent();
                ForwardTo::LocalServer
            }
            _ => ForwardTo::Connection,
        };

        self.forward.write(ForwardToServer { client, cmd, to });
    }
}

#[derive(Resource, Default)]
pub struct RenderConsoleInput {
    pub cur_text: String,
}

#[derive(Resource, Default)]
pub struct RenderConsoleOutput {
    /// The most recent prints, for alerts.
    text_chunks: BTreeMap<Timestamp, ConsoleText>,
    /// The lines shown in the console.
    scrollback: Scrollback,
    center_print: (Timestamp, QString),
}

/// The most recent lines printed to the console.
#[derive(Default)]
struct Scrollback {
    lines: VecDeque<Vec<u8>>,
    /// The ID of the first line in `lines`. Lines are numbered in the order they were started.
    first_id: u64,
    /// Whether the last line is still to be ended, so the next print continues it.
    open: bool,
}

impl Scrollback {
    fn push(&mut self, text: &[u8]) {
        for part in text.split_inclusive(|&b| b == b'\n') {
            let (part, ended) = match part.strip_suffix(b"\n") {
                Some(part) => (part, true),
                None => (part, false),
            };

            match self.lines.back_mut() {
                Some(line) if self.open => line.extend_from_slice(part),
                _ => self.lines.push_back(part.to_vec()),
            }
            self.open = !ended;
        }
    }

    /// Drops the oldest lines until there are at most `max_lines`.
    fn truncate(&mut self, max_lines: usize) {
        while self.lines.len() > max_lines {
            self.lines.pop_front();
            self.first_id += 1;
        }
    }

    /// One more than the ID of the last line.
    fn end_id(&self) -> u64 {
        self.first_id + self.lines.len() as u64
    }

    fn get(&self, id: u64) -> Option<&[u8]> {
        let index = usize::try_from(id.checked_sub(self.first_id)?).ok()?;
        self.lines.get(index).map(Vec::as_slice)
    }
}

impl RenderConsoleOutput {
    pub fn text(&self) -> impl Iterator<Item = (i64, &ConsoleText)> + '_ {
        self.text_chunks.iter().map(|(Timestamp { timestamp: k, .. }, v)| (*k, v))
    }

    pub fn center_print(&self, since: Duration) -> Option<QStr<'_>> {
        if self.center_print.0.timestamp >= millis_i64(since) {
            Some(self.center_print.1.reborrow())
        } else {
            None
        }
    }

    /// Return an iterator over lines that have been printed in the last
    /// `interval` of time.
    ///
    /// The iterator yields the oldest results first.
    ///
    /// `max_candidates` specifies the maximum number of lines to consider,
    /// while `max_results` specifies the maximum number of lines that should
    /// be returned.
    pub fn recent(&self, since: i64) -> impl DoubleEndedIterator<Item = (i64, &ConsoleText)> + '_ {
        self.text_chunks
            .range(Timestamp::new(since, 0)..)
            .map(|(Timestamp { timestamp: k, .. }, v)| (*k, v))
    }
}

/// The cvars that control the console and center prints.
#[derive(Deserialize, Clone, Copy)]
struct ConsoleVars {
    scr_centertime: f32,
    con_scrollback: usize,
}

const DEFAULT_SCROLLBACK: usize = 1024;

#[derive(Component, Default)]
pub(crate) struct AlertOutput {
    // Semantically this is an inclusive range, but `RangeInclusive` does not implement `Default`
    timestamp_range: Range<Option<i64>>,
}

#[derive(Resource)]
pub struct ConsoleAlertSettings {
    timeout: Duration,
    max_lines: usize,
}

impl Default for ConsoleAlertSettings {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(3), max_lines: 10 }
    }
}

#[derive(Component)]
pub(crate) struct ConsoleUi;

#[derive(Component)]
struct ConsoleTextOutputUi;

/// The scrollback lines that have UI entities, which are only those that can be seen.
#[derive(Component)]
struct ConsoleLines {
    /// How the lines look. Its text is unused.
    style: AtlasText,
    lines: VecDeque<ConsoleLine>,
}

struct ConsoleLine {
    id: u64,
    /// The length of the line's text. Lines are only ever appended to.
    len: usize,
    entity: Entity,
}

#[derive(Component)]
pub(crate) struct ConsoleTextCenterPrintUi;

#[derive(Component)]
struct ConsoleTextInputUi;

mod systems {
    use bevy::ui::ComputedNode;

    use crate::client::text::{fill_line, spawn_line};

    use super::*;

    pub mod startup {
        use crate::client::text::Conchars;

        use super::*;

        pub fn init_alert_output(conchars: Res<Conchars>, mut commands: Commands) {
            const GLYPH_SIZE_MULTIPLIER: f32 = 1.5;

            commands.spawn((
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.),
                    top: Val::Percent(30.),
                    justify_content: JustifyContent::Center,
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                GlobalZIndex(1),
                AtlasText {
                    text: "".into(),
                    image: conchars.image.clone().into(),
                    layout: conchars.layout.clone(),
                    glyph_size: conchars.glyph_size.map(|s| s * GLYPH_SIZE_MULTIPLIER).into(),
                    line_padding: UiRect { top: Val::Px(4.), ..default() },
                    justify: JustifyContent::Center,
                },
                ConsoleTextCenterPrintUi,
            ));

            let [half_w, half_h] = conchars.glyph_size.map(|s| s / 2.);

            commands.spawn((
                Node {
                    left: half_w,
                    top: half_h,
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                AtlasText {
                    text: "".into(),
                    image: conchars.image.clone().into(),
                    layout: conchars.layout.clone(),
                    line_padding: UiRect { top: Val::Px(4.), ..default() },
                    glyph_size: conchars.glyph_size.into(),
                    justify: JustifyContent::Center,
                },
                AlertOutput::default(),
            ));
        }

        pub fn init_console(
            conchars: Res<Conchars>,
            mut commands: Commands,
            assets: Res<AssetServer>,
        ) {
            let image = assets.load("gfx/conback.lmp");

            commands.spawn((
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.),
                    height: Val::Percent(30.),
                    overflow: Overflow::clip(),
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::End,
                    ..default()
                },
                Visibility::Hidden,
                GlobalZIndex(2),
                ConsoleUi,
                children![
                    (
                        ImageNode { image, ..default() },
                        Node {
                            position_type: PositionType::Absolute,
                            width: Val::Vw(100.),
                            ..default()
                        },
                        ZIndex(-1),
                    ),
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            flex_wrap: FlexWrap::NoWrap,
                            justify_content: JustifyContent::End,
                            ..default()
                        },
                        children![
                            (
                                // The margin leaves a blank line above the input line.
                                Node {
                                    flex_direction: FlexDirection::Column,
                                    margin: UiRect::bottom(conchars.glyph_size[1]),
                                    ..default()
                                },
                                ConsoleLines {
                                    style: AtlasText {
                                        text: "".into(),
                                        image: conchars.image.clone().into(),
                                        layout: conchars.layout.clone(),
                                        glyph_size: conchars.glyph_size.into(),
                                        line_padding: UiRect { top: Val::Px(4.), ..default() },
                                        justify: JustifyContent::FlexStart,
                                    },
                                    lines: default(),
                                },
                                ConsoleTextOutputUi,
                            ),
                            (
                                Node { flex_direction: FlexDirection::Column, ..default() },
                                AtlasText {
                                    text: "] ".into(),
                                    image: conchars.image.clone().into(),
                                    layout: conchars.layout.clone(),
                                    glyph_size: conchars.glyph_size.into(),
                                    line_padding: UiRect { top: Val::Px(4.), ..default() },
                                    justify: JustifyContent::FlexStart,
                                },
                                ConsoleTextInputUi,
                            )
                        ]
                    )
                ],
            ));
        }
    }

    pub fn update_console_visibility(
        mut consoles: Query<&mut Visibility, With<ConsoleUi>>,
        focus: Res<State<InputFocus>>,
    ) {
        for mut vis in consoles.iter_mut() {
            match focus.get() {
                InputFocus::Console => {
                    *vis = Visibility::Visible;
                }
                InputFocus::Game | InputFocus::Menu => {
                    *vis = Visibility::Hidden;
                }
            }
        }
    }

    pub fn forward_to_server(
        mut commands: Commands,
        mut forward: MessageReader<ForwardToServer>,
        mut to_server: MessageWriter<ClientMessage>,
        csqc_commands: Res<CsqcCommands>,
    ) {
        for ForwardToServer { cmd, to, .. } in forward.read() {
            // Commands for a local server are passed on by whatever runs it.
            if *to != ForwardTo::Connection {
                continue;
            }

            // Commands registered by CSQC go to CSQC, which sends them to the server if it
            // doesn't handle them.
            if csqc_commands.0.contains(cmd.0.name.as_ref()) {
                commands.queue(crate::client::csqc::hooks::ConsoleCommand(cmd.to_string()));
                continue;
            }

            to_server.write(string_cmd_message(&cmd.to_string()));
        }
    }

    /// Prints the output of commands run by a client, and text printed to its console.
    pub fn write_command_output(
        mut outputs: MessageReader<CommandOutput>,
        mut prints: MessageReader<ConsolePrint>,
        clients: Query<(), With<ClientRoot>>,
        mut console_out: ResMut<ConsoleOutput>,
        time: Res<Time<Real>>,
    ) {
        let outputs = outputs.read().map(|CommandOutput { caller, output, output_ty }| {
            (*caller, output.as_bytes(), output_ty)
        });
        let prints =
            prints.read().map(|ConsolePrint { console, text, ty }| (*console, &*text.raw, ty));

        for (caller, text, ty) in outputs.chain(prints) {
            if !clients.contains(caller) {
                continue;
            }

            match ty {
                OutputType::Console => console_out.println(text, &time),
                OutputType::Alert => console_out.println_alert(text, &time),
            }
        }
    }

    pub fn update_render_console(
        mut console_out: ResMut<ConsoleOutput>,
        mut render_out: ResMut<RenderConsoleOutput>,
        console_in: Res<ConsoleInput>,
        mut render_in: ResMut<RenderConsoleInput>,
        time: Res<Time<Real>>,
        client: Single<(&Registry, &CvarCache<ConsoleVars>), With<ClientRoot>>,
    ) {
        if let Some(center) = console_out.drain_center_print() {
            render_out.center_print = center;
        }

        let (registry, vars) = *client;
        let (center_time, max_lines) = vars
            .read(registry)
            .map_or((2., DEFAULT_SCROLLBACK), |vars| (vars.scr_centertime, vars.con_scrollback));
        if !render_out.center_print.1.is_empty()
            && millis_i64(time.elapsed())
                > (render_out.center_print.0.timestamp + (center_time * 1000.) as i64)
        {
            render_out.center_print.1.clear();
        }

        let new_text = console_out.drain_unwritten();
        if new_text.len() > 0 {
            let render_out = &mut *render_out;
            for (timestamp, chunk) in new_text {
                render_out.scrollback.push(&chunk.text.raw);
                render_out.text_chunks.insert(timestamp, chunk);
            }

            render_out.scrollback.truncate(max_lines);
            while render_out.text_chunks.len() > max_lines {
                render_out.text_chunks.pop_first();
            }
        }

        if !itertools::equal(render_in.cur_text.chars(), console_in.get_text()) {
            render_in.cur_text.clear();
            render_in.cur_text.extend(console_in.get_text());
        }
    }

    /// Keeps UI entities for the lines of scrollback that fit on screen, while the console is
    /// shown.
    pub fn write_console_out(
        mut commands: Commands,
        console_out: Res<RenderConsoleOutput>,
        console_ui: Query<(&Visibility, &ComputedNode), With<ConsoleUi>>,
        mut out_ui: Query<(Entity, &mut ConsoleLines), With<ConsoleTextOutputUi>>,
    ) {
        let Ok((visibility, console_node)) = console_ui.single() else {
            return;
        };
        if *visibility == Visibility::Hidden {
            return;
        }

        let height = console_node.size().y * console_node.inverse_scale_factor();
        let scrollback = &console_out.scrollback;
        let end = scrollback.end_id();

        for (entity, mut out) in &mut out_ui {
            let (Val::Px(glyph_height), Val::Px(padding)) =
                (out.style.glyph_size.1, out.style.line_padding.top)
            else {
                continue;
            };
            // Plus one for the partially visible line at the top.
            let max_visible = (height / (glyph_height + padding)).ceil() as u64 + 1;
            let first = end.saturating_sub(max_visible).max(scrollback.first_id);

            // Don't mark the component as changed unless the lines are.
            let first_shown = out.lines.front().map_or(end, |line| line.id);
            let last_up_to_date = out.lines.back().is_none_or(|line| {
                line.id + 1 == end
                    && scrollback.get(line.id).is_some_and(|text| text.len() == line.len)
            });
            if first_shown == first && last_up_to_date {
                continue;
            }

            let out = &mut *out;

            // If the console grew, earlier lines are needed, so start again.
            let restart = first_shown > first;
            while out.lines.front().is_some_and(|line| restart || line.id < first) {
                let line = out.lines.pop_front().expect("Checked above");
                commands.entity(line.entity).despawn();
            }

            // The last line may have been appended to.
            if let Some(back) = out.lines.back_mut()
                && let Some(text) = scrollback.get(back.id)
                && text.len() != back.len
            {
                fill_line(&mut commands, back.entity, &out.style, text);
                back.len = text.len();
            }

            let next = out.lines.back().map_or(first, |line| line.id + 1);
            for id in next..end {
                let Some(text) = scrollback.get(id) else {
                    continue;
                };
                let line = spawn_line(&mut commands, entity, &out.style);
                fill_line(&mut commands, line, &out.style, text);
                out.lines.push_back(ConsoleLine { id, len: text.len(), entity: line });
            }
        }
    }

    pub fn write_center_print(
        console_out: Res<RenderConsoleOutput>,
        mut center_ui: Query<&mut AtlasText, With<ConsoleTextCenterPrintUi>>,
    ) {
        for mut text in center_ui.iter_mut() {
            // TODO: Write only extra lines
            if !text.text.is_empty() {
                text.text.clear();
            }

            if !console_out.center_print.1.is_empty() {
                text.text.push_bytes(&*console_out.center_print.1.raw);
            }
        }
    }

    pub fn write_console_in(
        console_in: Res<RenderConsoleInput>,
        mut in_ui: Query<&mut AtlasText, With<ConsoleTextInputUi>>,
    ) {
        for mut text in in_ui.iter_mut() {
            if console_in.cur_text.as_bytes() == &*text.text.raw {
                continue;
            }

            // TODO: Write only extra lines
            text.text.clear();
            text.text.push_str(&console_in.cur_text);
        }
    }

    pub fn write_alert(
        mut alert: Query<(&mut AtlasText, &mut AlertOutput)>,
        settings: Res<ConsoleAlertSettings>,
        time: Res<Time<Real>>,
        console_out: Res<RenderConsoleOutput>,
    ) {
        let elapsed = millis_i64(time.elapsed());
        let timeout = millis_i64(settings.timeout);

        let since = elapsed - timeout;
        let mut lines = console_out
            .recent(since)
            .filter(|(_, line)| line.output_type == OutputType::Alert)
            .map(|(ts, line)| (ts, &line.text));

        let first = lines.next();
        let first_timestamp = first.map(|(ts, _)| ts);

        let last = lines.next_back();
        let last_timestamp = last.map(|(ts, _)| ts);

        let mut lines = Some(lines);

        let mut cached_lines = Vec::new();

        for (mut text, mut alert) in alert.iter_mut() {
            if alert.timestamp_range.start == first_timestamp
                && alert.timestamp_range.end == last_timestamp
            {
                continue;
            }

            // We do this here in order to avoid reading the iterator and allocating a vec if no alerts need to be updated.
            if let Some(lines) = lines.take() {
                cached_lines.reserve(settings.max_lines);
                // Lines to emit in reverse order. `- 2` because we already popped two items (first and last).
                cached_lines.extend(
                    last.into_iter()
                        .chain(lines.rev().take(settings.max_lines.saturating_sub(2)))
                        .chain(first),
                );
            }

            alert.timestamp_range = first_timestamp..last_timestamp;

            text.text.clear();

            // Take the last N lines and then emit them in the order that they
            // were returned from `recent` - so we need to `.rev` twice.
            for (_, line) in cached_lines.iter().rev() {
                text.text.push_bytes(&*line.raw);
            }
        }
    }
}

/// A message sending a console command to the server.
pub fn string_cmd_message(cmd: &str) -> ClientMessage {
    ClientMessage {
        client_id: 0,
        kind: MessageKind::Reliable,
        payload: ClientPayload::Structured(
            [ClientCmd::StringCmd { cmd: cmd.to_owned().into() }].into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(scrollback: &Scrollback) -> Vec<&str> {
        (scrollback.first_id..scrollback.end_id())
            .map(|id| str::from_utf8(scrollback.get(id).unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn scrollback_joins_partial_lines() {
        let mut scrollback = Scrollback::default();
        scrollback.push(b"one\ntw");
        assert_eq!(lines(&scrollback), ["one", "tw"]);
        scrollback.push(b"o\n\n");
        assert_eq!(lines(&scrollback), ["one", "two", ""]);
        scrollback.push(b"");
        scrollback.push(b"three\n");
        assert_eq!(lines(&scrollback), ["one", "two", "", "three"]);
    }

    #[test]
    fn scrollback_is_capped_and_keeps_line_ids() {
        let mut scrollback = Scrollback::default();
        scrollback.push(b"a\nb\nc\nd");
        scrollback.truncate(2);
        assert_eq!(lines(&scrollback), ["c", "d"]);
        assert_eq!((scrollback.first_id, scrollback.end_id()), (2, 4));
        assert_eq!(scrollback.get(1), None);

        // The last line is still open.
        scrollback.push(b"!\ne\n");
        scrollback.truncate(2);
        assert_eq!(lines(&scrollback), ["d!", "e"]);
        assert_eq!((scrollback.first_id, scrollback.end_id()), (3, 5));

        scrollback.truncate(0);
        assert_eq!(lines(&scrollback), [] as [&str; 0]);
        assert_eq!(scrollback.first_id, 5);
    }
}
