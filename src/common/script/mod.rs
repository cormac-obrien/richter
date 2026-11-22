//! Calling into the game's scripts, whatever language they're written in.
//!
//! The engine only talks to scripts through `bevy_mod_scripting`'s language-agnostic APIs, so
//! that `progs.dat` gets `bevy_mod_scripting`'s asset handling (e.g. hot reloading) and so that
//! games could be written in other languages using the same API as QuakeC. Only choosing which
//! script to load (and how, see [`qc`]) knows which language it is.
//!
//! - Each script runs in a VM, which is the root entity the script is attached to with
//!   `bevy_mod_scripting`'s [`ScriptComponent`]. Entities belong to a VM through `QcOwnedBy`.
//! - Named functions (entry points such as `StartFrame` and `CSQC_UpdateView`, and spawn functions)
//!   are run as callbacks with [`AppScriptCallbackRunners`] (the Rust side of
//!   `run_script_callback`), see [`call_named`].
//! - Function values (e.g. the `think` field) are [`ScriptFn`]s, which are called directly, see
//!   [`call_fn`].
//! - What the script defines (functions, fields and globals) is in its [`ScriptSchema`], which the
//!   scripting language's glue code inserts on the VM's root when the script is loaded (and
//!   reloaded).

pub mod qc;

use std::fmt;

use bevy::prelude::*;
use bevy_mod_scripting::{
    asset::Language,
    bindings::{
        CurrentScriptAttachment, DynamicScriptFunction, FunctionCallContext, InteropError,
        ScriptValue, ThreadWorldContainer, WorldAccessGuard, WorldExtensions, WorldGuard,
    },
    core::script::ScriptComponent,
    script::{Recipients, ScriptAttachment},
};
use bevy_mod_scripting_qcvm::qcvm::Type;
use hashbrown::HashMap;

use crate::common::qc::{QcComponentIds, QcValue, qc_error, storage::to_script};

/// A function value from a script (e.g. in an entity's `think` field), which may be null.
///
/// Script functions are `bevy_mod_scripting`'s [`DynamicScriptFunction`]s, which every scripting
/// language can make and call. Two values are equal if they are the same function.
#[derive(Clone, Default)]
pub struct ScriptFn(Option<DynamicScriptFunction>);

impl ScriptFn {
    /// The null function.
    pub const NULL: Self = Self(None);

    pub fn new(function: DynamicScriptFunction) -> Self {
        Self(Some(function))
    }

    pub fn is_null(&self) -> bool {
        self.0.is_none()
    }

    /// The function, or `None` for the null function.
    pub fn function(&self) -> Option<&DynamicScriptFunction> {
        self.0.as_ref()
    }

    /// The name of the function (empty for the null function).
    pub fn name(&self) -> &str {
        self.0.as_ref().map_or("", |f| f.name())
    }

    /// The value to pass to scripts (`Unit` for the null function).
    pub fn to_script(&self) -> ScriptValue {
        match &self.0 {
            Some(f) => ScriptValue::Function(f.clone()),
            None => ScriptValue::Unit,
        }
    }
}

impl PartialEq for ScriptFn {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Debug for ScriptFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(function) => write!(f, "ScriptFn({})", function.name()),
            None => f.write_str("ScriptFn(null)"),
        }
    }
}

/// A field or global that a script defines.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptVar {
    pub name: String,
    /// The offset of the field (as passed to builtins such as `find`) or global. Vectors and their
    /// `_x` etc. components alias, as in QuakeC.
    pub offset: u16,
    pub ty: Type,
}

/// What a VM's script defines, on the VM's root. The VM is loaded once this exists.
///
/// This is made by the glue code of the script's language (e.g. [`qc`]) whenever the script is
/// loaded or reloaded.
#[derive(Component, Debug, Clone, Default)]
pub struct ScriptSchema {
    /// The functions that the script defines (including builtins it declares), by name.
    pub functions: HashMap<String, ScriptFn>,
    /// The entity fields that the script defines, in the order it defines them (which builtins
    /// such as `entityfieldname` number them in). Some may have types that fields can't be stored
    /// as (see [`crate::common::qc::is_storable`]).
    pub fields: Vec<ScriptVar>,
    /// The globals that are stored by the engine (those in the defs, and the extension globals
    /// the engine asked for), including vector components.
    pub globals: Vec<ScriptVar>,
    /// The initial values of the globals in [`ScriptSchema::globals`] (without vector
    /// components, which are initialised with their vector), by name.
    pub initial_globals: Vec<(String, QcValue)>,
}

impl ScriptSchema {
    /// The function called `name`, if the script defines it.
    pub fn function(&self, name: &str) -> Option<&ScriptFn> {
        self.functions.get(name)
    }

    pub fn defines(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }
}

/// The context that the engine calls scripts with. The engine isn't written in a scripting
/// language, so it has no preferences (e.g. for 1-indexing).
const ENGINE_CALL_CONTEXT: FunctionCallContext = FunctionCallContext::new(Language::Unknown);

/// The attachment of the script that is running on this thread (e.g. the one that called the
/// builtin that is running), if any.
pub fn current_attachment() -> Option<ScriptAttachment> {
    ThreadWorldContainer::try_get_context().ok()?.world.current_attachment().0
}

/// The root of the VM whose script is running on this thread (e.g. the one that called the
/// builtin that is running), if any.
pub fn current_root() -> Option<Entity> {
    current_attachment()?.entity()
}

/// Runs `f` with a world guard for `world`, as script functions need one.
///
/// This works both from systems and from inside builtins (with the world that the builtin got
/// from its own guard): the script that is running stays the current one.
fn with_guard<O>(world: &mut World, f: impl FnOnce(WorldGuard<'_>) -> O) -> O {
    let cache = <WorldGuard<'_> as WorldExtensions>::setup_cache(
        world,
        CurrentScriptAttachment(current_attachment()),
    );
    WorldAccessGuard::with_static_guard(world, cache, f)
}

/// Converts arguments to the form that scripts are passed them in.
fn script_args(world: &World, args: impl IntoIterator<Item = QcValue>) -> Vec<ScriptValue> {
    match world.get_resource::<QcComponentIds>() {
        Some(ids) => args.into_iter().map(|arg| to_script(arg, ids)).collect(),
        None => Vec::new(),
    }
}

/// Calls a script function value with `args`, returning what it returned.
///
/// This works from inside builtins too, including while the function's own VM is running (e.g. to
/// run touch functions from a movement builtin). Calling the null function does nothing.
pub fn call_fn(
    world: &mut World,
    function: &ScriptFn,
    args: impl IntoIterator<Item = QcValue>,
) -> Result<ScriptValue, InteropError> {
    let args = script_args(world, args);
    call_fn_with(world, function, args)
}

/// [`call_fn`], with arguments that have already been converted for scripts (e.g. arguments of a
/// builtin that are passed through).
pub fn call_fn_with(
    world: &mut World,
    function: &ScriptFn,
    args: Vec<ScriptValue>,
) -> Result<ScriptValue, InteropError> {
    let Some(function) = function.function().cloned() else {
        // TODO: This might actually be valid! Check against Quake and re-evaluate.
        warn!("Tried to call the null function");
        return Ok(ScriptValue::Unit);
    };
    with_guard(world, |_guard| function.call(args, ENGINE_CALL_CONTEXT))
}

/// The recipients of callbacks for the VM with root `root`: every script attached to it.
fn recipients(world: &World, root: Entity) -> Vec<Recipients> {
    world
        .get::<ScriptComponent>(root)
        .map(|scripts| {
            scripts.iter().map(|script| Recipients::ScriptEntity(script.clone(), root)).collect()
        })
        .unwrap_or_default()
}

/// Calls the function named `name` of the VM with root `root`, returning what it returned, or
/// `None` if the VM's script doesn't define it (or isn't loaded).
///
/// This runs the function as a `bevy_mod_scripting` callback, like `run_script_callback`. Callbacks
/// can't run in a VM that is already running (e.g. from one of its own builtins), so in that case
/// the function value is called directly instead.
pub fn call_named(
    world: &mut World,
    root: Entity,
    name: &str,
    args: impl IntoIterator<Item = QcValue>,
) -> Result<Option<ScriptValue>, InteropError> {
    let Some(function) = world.get::<ScriptSchema>(root).and_then(|schema| schema.function(name))
    else {
        return Ok(None);
    };
    if current_root() == Some(root) {
        let function = function.clone();
        return call_fn(world, &function, args).map(Some);
    }

    let args = script_args(world, args);
    let recipients = recipients(world, root);
    with_guard(world, |guard| {
        let runners = guard.script_callback_runners().clone();
        let mut result = None;
        for recipients in &recipients {
            for (_, value) in runners.run(guard.clone(), recipients, name, args.clone())? {
                result.get_or_insert(value?);
            }
        }
        result
            .map(Some)
            .ok_or_else(|| qc_error(format!("The script of {root} isn't loaded, can't call {name}")))
    })
}

/// A return value as a float, e.g. for functions that return whether they handled something.
/// Values that aren't numbers are 0.
pub fn as_f32(value: &ScriptValue) -> f32 {
    match *value {
        ScriptValue::Float(f) => f as f32,
        ScriptValue::Integer(i) => i as f32,
        ScriptValue::Bool(b) => {
            if b {
                1.
            } else {
                0.
            }
        }
        ScriptValue::List(ref list) => list.front().map_or(0., as_f32),
        _ => 0.,
    }
}
