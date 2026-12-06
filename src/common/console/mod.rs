use std::{collections::HashMap, fmt, io, marker::PhantomData, mem, time::Duration};

use bevy::{asset::AssetLoader, prelude::*};
use bevy_mod_commands::{
    AsCName, CName, Cmd, CommandsPlugin, CvarValue, OutputType, PendingCommands,
    RegisterCmdExt as _, Registry, clap::Parser,
};
use lined::{
    DefaultWordDivider, Editor, EditorContext, Emacs, Key, KeyBindings, KeyMap as _, Prompt, Tty,
    WordDivider,
};
use seismon_utils::QString;

/// Adds [`CommandsPlugin`] (if it hasn't been added already), configured to capture command output
/// and unhandled commands.
///
/// This only installs the machinery for running commands: registries are components on the
/// entities that own them (e.g. the client and the server), see [`register_core_commands`].
#[derive(Default)]
pub struct SeismonConsoleCorePlugin;

impl SeismonConsoleCorePlugin {
    pub fn new() -> Self {
        Self
    }
}

/// Commands passed on the command line, to be run by `stuffcmds`.
///
/// This lives on the same entity as the [`PendingCommands`] that `stuffcmds` queues them on.
#[derive(Component, Default)]
pub struct StuffCmds(pub Vec<Cmd>);

/// Raw text printed to the console of `console`, e.g. by QuakeC's `print`.
///
/// Unlike [`CommandOutput`](bevy_mod_commands::CommandOutput), this isn't necessarily a whole
/// line: it is printed exactly as given.
#[derive(Message, Debug, Clone)]
pub struct ConsolePrint {
    /// The entity whose console this is printed to (e.g. a client or a server).
    pub console: Entity,
    pub text: QString,
    pub ty: OutputType,
}

impl ConsolePrint {
    pub fn new(console: Entity, text: impl Into<QString>) -> Self {
        Self { console, text: text.into(), ty: OutputType::Console }
    }

    /// Like [`ConsolePrint::new`], with a newline appended.
    pub fn line(console: Entity, text: impl AsRef<[u8]>) -> Self {
        let mut text = text.as_ref().to_vec();
        text.push(b'\n');
        Self::new(console, text)
    }
}

/// A copy of the cvars of the console that hosts this one, on a console's registry entity, e.g.
/// the local client's cvars on a listen server.
///
/// In Quake, a listen server shares its client's cvars, and some QuakeC relies on that (e.g. Arcane
/// Dimensions' cutscenes set `viewsize` and `crosshair` from the server). Here, the two have
/// separate registries, which can be in different worlds, so the host keeps this up to date and
/// the hosted console falls back to it for cvars that it doesn't have itself.
#[derive(Component, Debug, Default)]
pub struct LocalClientReplicatedCvars {
    values: HashMap<CName, CvarValue>,
    /// Cvars set here, which haven't yet been passed on to the host.
    changed: Vec<(CName, CvarValue)>,
}

impl LocalClientReplicatedCvars {
    /// The host's value of the cvar `name`, if the host has one.
    pub fn get(&self, name: impl AsCName) -> Option<&CvarValue> {
        self.values.get(&*name.as_cname())
    }

    /// Updates the copy with values from the host.
    pub fn update(&mut self, values: impl IntoIterator<Item = (CName, CvarValue)>) {
        self.values.extend(values);
    }

    /// Sets a local client's cvars, returning whether the client has it. It is set here
    /// immediately, and on the host once [`LocalClientReplicatedCvars::take_changed`] has been passed on.
    pub fn set(&mut self, name: impl AsCName, value: CvarValue) -> bool {
        let name = name.as_cname();
        let Some(current) = self.values.get_mut(&*name) else {
            return false;
        };
        *current = value.clone();
        self.changed.push((name.into_owned(), value));
        true
    }

    /// The cvars that have been [set](LocalClientReplicatedCvars::set) since the last call, in order.
    pub fn take_changed(&mut self) -> Vec<(CName, CvarValue)> {
        mem::take(&mut self.changed)
    }
}

/// A read-only copy of the cvars of the local server, on the local client's registry entity.
///
/// The reverse of [`LocalClientReplicatedCvars`]. Quake's local client and server shared a cvar
/// registry, so CSQC could read server cvars such as `skill` (e.g. Quake Brutalist Jam 3's HUD).
/// None of the protocols we support replicate server cvars, so this only exists in-process, and
/// it holds all of the server's cvars instead of a whitelist. The client's own cvars take
/// precedence over these, and nothing can set them from the client.
///
/// This is only filled in while the local server is running a level, so that a client connected
/// to a remote server never reads stale values.
#[derive(Component, Debug, Default)]
pub struct LocalServerReplicatedCvars {
    values: HashMap<CName, CvarValue>,
}

impl LocalServerReplicatedCvars {
    /// The local server's value of the cvar `name`, if the server has one.
    pub fn get(&self, name: impl AsCName) -> Option<&CvarValue> {
        self.values.get(&*name.as_cname())
    }

    /// Updates the copy with values from the local server.
    pub fn update(&mut self, values: impl IntoIterator<Item = (CName, CvarValue)>) {
        self.values.extend(values);
    }

    /// Forgets every value, e.g. because the local server stopped running a level and the client
    /// may connect to another server.
    pub fn clear(&mut self) {
        self.values.clear();
    }
}

/// The cvars called `names` whose values in `registry` differ from those in `sent`, which is
/// updated to match. Names that `registry` doesn't have are skipped.
///
/// Used to replicate cvars between a local client and a local server, in either direction.
pub fn changed_cvars(
    registry: &Registry,
    names: impl IntoIterator<Item = impl AsCName>,
    sent: &mut HashMap<CName, CvarValue>,
) -> Vec<(CName, CvarValue)> {
    names
        .into_iter()
        .filter_map(|name| {
            let name = name.as_cname();
            let value = registry.cvar_value(&*name).ok()?;
            if sent.get(&*name) == Some(&value) {
                return None;
            }
            let name = name.into_owned();
            sent.insert(name.clone(), value.clone());
            Some((name, value))
        })
        .collect()
}

impl Plugin for SeismonConsoleCorePlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<CommandsPlugin>() {
            app.add_plugins(CommandsPlugin { capture_out: true, capture_unhandled: true });
        }

        app.add_message::<ConsolePrint>();
    }
}

/// Registers the commands that every Seismon console has, e.g. `stuffcmds`.
pub fn register_core_commands(registry: &mut EntityWorldMut) {
    #[derive(Parser)]
    #[command(name = "stuffcmds", about = "Run the commands from the CLI input arguments")]
    struct StuffCmdsArgs;

    registry.command(
        |In((caller, StuffCmdsArgs)): In<(Entity, StuffCmdsArgs)>,
         mut queues: Query<(&mut StuffCmds, &mut PendingCommands)>| {
            let Ok((mut stuffcmds, mut pending_commands)) = queues.get_mut(caller) else {
                return;
            };
            for cmd in stuffcmds.0.drain(..).rev() {
                pending_commands.push_front(cmd);
            }
        },
    );
}

#[derive(Asset, Reflect)]
pub struct TextAsset {
    pub text: String,
}

#[derive(Default, Reflect)]
#[non_exhaustive]
pub struct TextLoader {}

impl AssetLoader for TextLoader {
    type Asset = TextAsset;
    type Error = io::Error;
    type Settings = ();

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        _: &Self::Settings,
        _: &mut bevy::asset::LoadContext,
    ) -> impl bevy::tasks::ConditionalSendFuture<Output = std::result::Result<Self::Asset, Self::Error>>
    {
        async move {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await?;
            Ok(TextAsset { text: String::from_utf8(bytes).map_err(io::Error::other)? })
        }
    }

    fn extensions(&self) -> &[&str] {
        &["cfg", "rc"]
    }
}

/// The line of text currently being edited in the console.
#[derive(Default)]
pub struct ConsoleInputContext {
    pub input_buf: String,
    pub history: lined::History,
    pub key_bindings: KeyBindings,
    pub commands: Vec<Cmd>,
    pub terminal: ConsoleInputTerminal,
    pub cmd_buf: String,
}

/// The editor's output terminal. The console draws its input line from the editor's buffer
/// directly, so the terminal escape codes the editor writes here are discarded.
#[derive(Default)]
pub struct ConsoleInputTerminal;

impl io::Write for ConsoleInputTerminal {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Tty for ConsoleInputTerminal {
    fn width(&self) -> io::Result<usize> {
        Ok(80) // TODO: Make this actually read the console width
    }
}

impl fmt::Write for ConsoleInputContext {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.cmd_buf.push_str(s);

        Ok(())
    }
}

impl EditorContext for ConsoleInputContext {
    type Terminal = ConsoleInputTerminal;
    type WordDividerIter = <DefaultWordDivider as WordDivider>::DividerIter;

    fn history(&self) -> &lined::History {
        &self.history
    }

    fn history_mut(&mut self) -> &mut lined::History {
        &mut self.history
    }

    fn word_divider(&self, buf: &lined::Buffer) -> Self::WordDividerIter {
        DefaultWordDivider.divide(buf)
    }

    fn terminal(&self) -> &Self::Terminal {
        &self.terminal
    }

    fn terminal_mut(&mut self) -> &mut Self::Terminal {
        &mut self.terminal
    }

    fn key_bindings(&self) -> lined::KeyBindings {
        self.key_bindings
    }
}

pub fn to_terminal_key<'a>(
    key: &'a bevy::input::keyboard::Key,
    button_state: &bevy::input::ButtonInput<KeyCode>,
) -> impl Iterator<Item = Key> + 'a {
    use bevy::input::keyboard::Key::*;
    use itertools::Either;

    let make_char =
        if button_state.pressed(KeyCode::AltLeft) || button_state.pressed(KeyCode::AltRight) {
            Key::Alt
        } else if button_state.pressed(KeyCode::ControlLeft)
            || button_state.pressed(KeyCode::ControlRight)
        {
            Key::Ctrl
        } else {
            Key::Char
        };

    match key {
        Character(c) => Either::Left(c.chars().map(make_char)),
        Backspace => Either::Right(Some(Key::Backspace).into_iter()),
        Delete => Either::Right(Some(Key::Delete).into_iter()),
        Enter => Either::Right(Some(Key::Char('\n')).into_iter()),
        Tab => Either::Right(Some(Key::Char('\t')).into_iter()),
        Space => Either::Right(Some(Key::Char(' ')).into_iter()),
        ArrowUp => Either::Right(Some(Key::Up).into_iter()),
        ArrowDown => Either::Right(Some(Key::Down).into_iter()),
        ArrowLeft => Either::Right(Some(Key::Left).into_iter()),
        ArrowRight => Either::Right(Some(Key::Right).into_iter()),
        End => Either::Right(Some(Key::End).into_iter()),
        Home => Either::Right(Some(Key::Home).into_iter()),
        Fn | FnLock | ScrollLock | Symbol | SymbolLock | Meta | Hyper | Shift | Control | Alt
        | Super | Escape | CapsLock | Dead(_) => Either::Right(None.into_iter()),

        // TODO
        _ => Either::Right(None.into_iter()),
    }
}

// TODO: This can be a tree for much better completions but we don't have enough commands to make it
// necessary right now       The `lined` interface allocates a lot anyway, so micro-optimisation
// isn't necessary here.
struct IterCompleter<'a, I> {
    iter: I,
    _marker: PhantomData<&'a ()>,
}

impl<'iter, I, Item> lined::Completer for IterCompleter<'iter, I>
where
    Item: ?Sized + 'iter,
    I: Iterator<Item = &'iter Item> + Clone + 'iter,
    &'iter Item: Into<std::borrow::Cow<'iter, str>>,
{
    fn completions<'a>(
        &'a mut self,
        start: &'a str,
    ) -> impl Iterator<Item = std::borrow::Cow<'a, str>> + 'a {
        self.iter.clone().filter_map(move |candidate: &'iter Item| {
            let candidate = candidate.into();
            if candidate.starts_with(start) { Some(candidate) } else { None }
        })
    }
}

#[derive(Resource)]
pub struct ConsoleInput {
    prompt: &'static str,
    editor: Option<Editor<ConsoleInputContext>>,
    keymap: Emacs,
}

impl Default for ConsoleInput {
    fn default() -> Self {
        Self::new(default()).unwrap()
    }
}

impl ConsoleInput {
    pub const PROMPT: &'static str = "] ";

    /// Constructs a new `ConsoleInput`.
    ///
    /// Initializes the text content to be empty and places the cursor at position 0.
    pub fn new(history: lined::History) -> io::Result<ConsoleInput> {
        Self::with_prompt(Self::PROMPT, history)
    }

    /// Constructs a new `ConsoleInput` with a prompt other than [`Self::PROMPT`], e.g. for text
    /// fields outside of the console.
    pub fn with_prompt(prompt: &'static str, history: lined::History) -> io::Result<ConsoleInput> {
        let mut keymap = Emacs::new();

        let editor = match Editor::new(
            Prompt::from(prompt.to_owned()),
            ConsoleInputContext { history, ..default() },
        ) {
            Ok(mut editor) => {
                keymap.init(&mut editor)?;
                Some(editor)
            }
            Err(e) => {
                error!("{e}");
                None
            }
        };

        Ok(ConsoleInput { prompt, editor, keymap })
    }

    /// Send characters to the inner editor
    pub fn update<'a, I, C, Item>(
        &'a mut self,
        keys: I,
        candidates: C,
    ) -> impl Iterator<Item = io::Result<String>> + 'a
    where
        I: IntoIterator<Item = Key>,
        I::IntoIter: 'a,
        C: Iterator<Item = &'a Item> + Clone + 'a,
        Item: ?Sized + 'a,
        &'a Item: Into<std::borrow::Cow<'a, str>>,
    {
        let mut completer = IterCompleter { iter: candidates, _marker: PhantomData };
        keys.into_iter().filter_map(move |key| {
            let editor = self.editor.as_mut()?;

            // TODO: Completion
            match self.keymap.handle_key(key, editor, &mut completer) {
                Ok(true) => {
                    let out = editor.take_exec_buffer();

                    if let Err(e) = editor.move_to_end_of_history() {
                        warn!(target: "console", "{e}");
                    }

                    Some(
                        editor
                            .context_mut()
                            .history
                            .push(out.clone().into())
                            .and_then(|()| editor.move_cursor_to_start_of_line())
                            .map(|()| out),
                    )
                }
                Ok(false) => None,
                Err(e) => Some(Err(e)),
            }
        })
    }

    /// Returns the text currently being edited, after the prompt.
    pub fn get_text(&self) -> impl Iterator<Item = char> + '_ {
        self.prompt.chars().chain(self.buffer())
    }

    /// Returns the text currently being edited, without the prompt.
    pub fn buffer(&self) -> impl Iterator<Item = char> + '_ {
        self.editor.iter().flat_map(|e| e.current_buffer().chars())
    }

    /// The position of the cursor in [`Self::buffer`], in characters.
    pub fn cursor(&self) -> usize {
        self.editor.as_ref().map_or(0, Editor::cursor)
    }
}

#[derive(Debug, Clone)]
pub struct ConsoleText {
    pub output_type: OutputType,
    pub text: QString,
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Timestamp {
    pub(crate) timestamp: i64,
    /// Extra tag to ensure that messages with the same timestamp are still emitted in the order
    /// they were added
    generation: u16,
}

impl Timestamp {
    pub fn new(timestamp: i64, generation: u16) -> Self {
        Self { timestamp, generation }
    }
}

#[derive(Resource, Default, Debug)]
pub struct ConsoleOutput {
    generation: u16,
    center_print: Option<(Timestamp, QString)>,
    buffer_ty: OutputType,
    buffer: QString,
    last_timestamp: i64,
    unwritten_chunks: Vec<(Timestamp, ConsoleText)>,
}

pub(crate) fn millis_i64(duration: Duration) -> i64 {
    duration.as_millis().try_into().expect("Elapsed overflowed i64")
}

impl ConsoleOutput {
    pub fn print<S: AsRef<[u8]>>(&mut self, s: S, timestamp: &Time<Real>) {
        self.push(s, millis_i64(timestamp.elapsed()), OutputType::Console);
    }

    pub fn print_alert<S: AsRef<[u8]>>(&mut self, s: S, timestamp: &Time<Real>) {
        self.push(s, millis_i64(timestamp.elapsed()), OutputType::Alert);
    }

    pub fn println<S: AsRef<[u8]>>(&mut self, s: S, timestamp: &Time<Real>) {
        self.push_line(s, millis_i64(timestamp.elapsed()), OutputType::Console);
    }

    pub fn println_alert<S: AsRef<[u8]>>(&mut self, s: S, timestamp: &Time<Real>) {
        self.push_line(s, millis_i64(timestamp.elapsed()), OutputType::Alert);
    }

    pub fn new() -> ConsoleOutput {
        ConsoleOutput::default()
    }

    fn push<S: AsRef<[u8]>>(&mut self, chars: S, timestamp: i64, ty: OutputType) {
        let chars = chars.as_ref();

        if chars.is_empty() {
            return;
        }

        self.last_timestamp = timestamp;

        // TODO: set maximum capacity and pop_back when we reach it
        if ty != self.buffer_ty {
            self.flush();
        }

        self.buffer_ty = ty;
        self.buffer.push_bytes(chars);

        self.try_flush();
    }

    fn try_flush(&mut self) {
        if let Some(last_newline) = self.buffer.raw.iter().rposition(|v| *v == b'\n') {
            let (to_flush, rest) = self.buffer.split_at(last_newline + 1);
            let new_buf = rest.to_owned();
            self.buffer.truncate(to_flush.len());
            let generation = self.generation();
            self.unwritten_chunks.push((
                Timestamp::new(self.last_timestamp, generation),
                ConsoleText {
                    text: mem::replace(&mut self.buffer, new_buf.into()),
                    output_type: self.buffer_ty,
                },
            ));
        }
    }

    fn flush(&mut self) {
        let generation = self.generation();
        self.unwritten_chunks.push((
            Timestamp::new(self.last_timestamp, generation),
            ConsoleText { text: mem::take(&mut self.buffer), output_type: self.buffer_ty },
        ));
    }

    fn push_line<S: AsRef<[u8]>>(&mut self, chars: S, timestamp: i64, ty: OutputType) {
        if let Ok(vals) = str::from_utf8(chars.as_ref()) {
            match ty {
                OutputType::Console => debug!(target: "console", "{vals}"),
                OutputType::Alert => warn!(target: "console", "{vals}"),
            }
        }
        self.push(chars, timestamp, ty);
        self.push("\n", timestamp, ty);
    }

    fn generation(&mut self) -> u16 {
        let out = self.generation;
        self.generation = self.generation.wrapping_add(1);
        out
    }

    pub fn set_center_print<S: Into<QString>>(&mut self, print: S, timestamp: &Time<Real>) {
        let generation = self.generation();
        self.center_print =
            Some((Timestamp::new(millis_i64(timestamp.elapsed()), generation), print.into()));
    }

    pub(crate) fn drain_center_print(&mut self) -> Option<(Timestamp, QString)> {
        self.center_print.take()
    }

    pub(crate) fn drain_unwritten(
        &mut self,
    ) -> impl ExactSizeIterator<Item = (Timestamp, ConsoleText)> + '_ {
        self.unwritten_chunks.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_cvars_sends_only_changes() {
        let mut registry = Registry::new();
        registry.insert_cvar("viewsize", "100", "");
        registry.insert_cvar("crosshair", "1", "");
        registry.insert_cvar("not_listed", "1", "");
        let names = ["viewsize", "crosshair", "missing"];
        let mut sent = HashMap::new();

        // Everything that exists, at first.
        let mut first = changed_cvars(&registry, names, &mut sent);
        first.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            first,
            [
                ("crosshair".into(), CvarValue::from("1")),
                ("viewsize".into(), CvarValue::from("100")),
            ]
        );

        // Then only what changed.
        registry.set_cvar("viewsize", "120").unwrap();
        registry.set_cvar("not_listed", "2").unwrap();
        assert_eq!(
            changed_cvars(&registry, names, &mut sent),
            [("viewsize".into(), CvarValue::from("120"))]
        );
        assert!(changed_cvars(&registry, names, &mut sent).is_empty());
    }
}
