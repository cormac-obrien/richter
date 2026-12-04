//! Extension builtins that don't depend on which side (server or client) they run on: maths,
//! strings, string buffers, tokenizing, cvars, entity introspection and files.
//!
//! These are FTEQW and DarkPlaces extensions to Quake's builtins, and like in FTEQW they are
//! registered for both the server's QuakeC and CSQC (see [`ext_builtins`]). FTEQW's `pr_bgcmd.c` is
//! the reference for their behaviour.
//!
//! This VM has no integer opcodes (CRC 5927 `progs.dat`s are compiled for vanilla Quake), so
//! FTEQW's `int` values are floats: builtins that take or return `int` (`stoi`, `ftoi` etc.) use
//! the float's value.
//!
//! Per-VM state (string buffers, tokens, open files) is stored in components on the calling VM's
//! worldspawn, so VMs never see each other's state.

pub mod buffers;
pub mod cvars;
pub mod entities;
pub mod files;
pub mod functions;
pub mod math;
pub mod printf;
pub mod strings;
pub mod tokens;

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{
    InteropError, NamespaceBuilder, ReflectBase, ScriptValue, ThreadWorldContainer, V,
};
use bevy_mod_scripting_qcvm::{
    QcEntity, QcField, QcString,
    qcvm::{BuiltinAddress, QcDefs, strum::VariantArray},
};
use qcvm_defs_quake1::{BuiltinAddr, FieldAddr, GlobalAddr, Quake1};

use crate::common::script::ScriptFn;

/// Registers the extension builtins that both SSQC and CSQC have.
pub fn ext_builtins<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    math::register(ns);
    strings::register(ns);
    buffers::register(ns);
    tokens::register(ns);
    cvars::register(ns);
    entities::register(ns);
    files::register(ns);
    functions::register(ns);
}

/// The defs of the `progs.dat`s that seismon runs: [`Quake1`]'s globals and fields, with the
/// numbers of the extension builtins that seismon supports on top of Quake's.
///
/// Builtins whose number is known to the defs are dispatched by number under their canonical name,
/// so `progs.dat`s can declare them under any name (e.g. Arcane Dimensions' `ext_min3 = #94`).
/// Extension builtins that aren't listed here are still looked up by their name in the `progs.dat`.
#[derive(Debug, Copy, Clone, Default)]
pub struct SeismonDefs;

impl QcDefs for SeismonDefs {
    type GlobalAddr = GlobalAddr;
    type FieldAddr = FieldAddr;
    type BuiltinAddr = SeismonBuiltinAddr;

    const CRC: i32 = <Quake1 as QcDefs>::CRC;
}

/// Extension builtins that seismon knows the numbers of, as numbered by DarkPlaces and FTEQW.
///
/// These are dispatched by number, as `progs.dat`s can be compiled without builtin names. They
/// include both the builtins of [`ext_builtins`] and side-specific ones (e.g. SSQC's `addstat`).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum ExtBuiltinAddr {
    /// `#60`: `sin` (`DP_QC_SINCOSSQRTPOW`)
    Sin,
    /// `#61`: `cos` (`DP_QC_SINCOSSQRTPOW`)
    Cos,
    /// `#62`: `sqrt` (`DP_QC_SINCOSSQRTPOW`)
    Sqrt,
    /// `#91`: `randomvec` (`DP_QC_RANDOMVEC`)
    RandomVec,
    /// `#94`: `min` (`DP_QC_MINMAXBOUND`)
    Min,
    /// `#95`: `max` (`DP_QC_MINMAXBOUND`)
    Max,
    /// `#96`: `bound` (`DP_QC_MINMAXBOUND`)
    Bound,
    /// `#97`: `pow` (`DP_QC_SINCOSSQRTPOW`)
    Pow,
    /// `#99`: `checkextension`
    CheckExtension,
    /// `#218`: `bitshift` (`EXT_BITSHIFT`)
    BitShift,
    /// `#232`: `addstat` (SSQC only, see the stub in `server::qc::builtins`)
    AddStat,
}

impl ExtBuiltinAddr {
    /// Every extension builtin.
    pub const ALL: [Self; 11] = [
        Self::Sin,
        Self::Cos,
        Self::Sqrt,
        Self::RandomVec,
        Self::Min,
        Self::Max,
        Self::Bound,
        Self::Pow,
        Self::CheckExtension,
        Self::BitShift,
        Self::AddStat,
    ];

    /// The builtin number (`#n` in QuakeC).
    pub const fn number(self) -> u32 {
        match self {
            Self::Sin => 60,
            Self::Cos => 61,
            Self::Sqrt => 62,
            Self::RandomVec => 91,
            Self::Min => 94,
            Self::Max => 95,
            Self::Bound => 96,
            Self::Pow => 97,
            Self::CheckExtension => 99,
            Self::BitShift => 218,
            Self::AddStat => 232,
        }
    }

    /// The name that the builtin is registered under.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sin => "sin",
            Self::Cos => "cos",
            Self::Sqrt => "sqrt",
            Self::RandomVec => "randomvec",
            Self::Min => "min",
            Self::Max => "max",
            Self::Bound => "bound",
            Self::Pow => "pow",
            Self::CheckExtension => "checkextension",
            Self::BitShift => "bitshift",
            Self::AddStat => "addstat",
        }
    }
}

/// The builtins of [`SeismonDefs`]: Quake's, and the [extensions](ExtBuiltinAddr).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum SeismonBuiltinAddr {
    Quake1(BuiltinAddr),
    Ext(ExtBuiltinAddr),
}

const QUAKE1_BUILTINS: &[BuiltinAddr] = <BuiltinAddr as VariantArray>::VARIANTS;

const SEISMON_BUILTINS: [SeismonBuiltinAddr; QUAKE1_BUILTINS.len() + ExtBuiltinAddr::ALL.len()] = {
    let mut out = [SeismonBuiltinAddr::Ext(ExtBuiltinAddr::Sin);
        QUAKE1_BUILTINS.len() + ExtBuiltinAddr::ALL.len()];
    let mut i = 0;
    while i < QUAKE1_BUILTINS.len() {
        out[i] = SeismonBuiltinAddr::Quake1(QUAKE1_BUILTINS[i]);
        i += 1;
    }
    let mut j = 0;
    while j < ExtBuiltinAddr::ALL.len() {
        out[i + j] = SeismonBuiltinAddr::Ext(ExtBuiltinAddr::ALL[j]);
        j += 1;
    }
    out
};

impl VariantArray for SeismonBuiltinAddr {
    const VARIANTS: &'static [Self] = &SEISMON_BUILTINS;
}

impl BuiltinAddress for SeismonBuiltinAddr {
    fn number(&self) -> u32 {
        match self {
            Self::Quake1(builtin) => builtin.number(),
            Self::Ext(builtin) => builtin.number(),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Quake1(builtin) => builtin.name(),
            Self::Ext(builtin) => builtin.name(),
        }
    }

    fn from_number(n: u32) -> Option<Self> {
        match ExtBuiltinAddr::ALL.into_iter().find(|builtin| builtin.number() == n) {
            Some(builtin) => Some(Self::Ext(builtin)),
            None => BuiltinAddr::from_number(n).map(Self::Quake1),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match ExtBuiltinAddr::ALL.into_iter().find(|builtin| builtin.name() == name) {
            Some(builtin) => Some(Self::Ext(builtin)),
            None => BuiltinAddr::from_name(name).map(Self::Quake1),
        }
    }
}

/// The names of the builtins that [`ext_builtins`] registers.
pub fn ext_builtin_names() -> Vec<String> {
    struct Names;

    let mut world = World::new();
    ext_builtins(&mut NamespaceBuilder::<Names>::new_unregistered(&mut world));
    let registry = world.resource::<bevy_mod_scripting::bindings::AppScriptFunctionRegistry>();
    let registry = registry.read();
    let mut names = registry
        .iter_type(std::any::TypeId::of::<Names>())
        .map(|(key, _)| key.name.to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// A string to return to QuakeC.
pub fn qc_string(bytes: impl AsRef<[u8]>) -> V<QcString> {
    V(QcString::from_bytes(bytes.as_ref()))
}

/// An untyped (`__variant`) argument, decoded.
#[derive(Debug, Clone, PartialEq)]
pub enum AnyArg {
    Void,
    Float(f32),
    String(QcString),
    Entity(Entity),
    Function(ScriptFn),
    Field(QcField),
}

impl AnyArg {
    /// Decodes an untyped argument. This needs the thread's world, so it must be called before
    /// [`with_vm_ctx`](crate::common::qc::with_vm_ctx).
    pub fn decode(value: &ScriptValue) -> Result<Self, InteropError> {
        Ok(match value {
            ScriptValue::Unit => Self::Void,
            ScriptValue::Float(f) => Self::Float(*f as f32),
            ScriptValue::Integer(i) => Self::Float(*i as f32),
            ScriptValue::Bool(b) => Self::Float(if *b { 1. } else { 0. }),
            ScriptValue::String(s) => Self::String(QcString::from(&**s)),
            ScriptValue::Function(f) => Self::Function(ScriptFn::new(f.clone())),
            ScriptValue::List(list) => match list.front() {
                Some(first) => Self::decode(first)?,
                None => Self::Void,
            },
            ScriptValue::Reference(r) => {
                if let ReflectBase::Component(entity, _) = *r.base.base_id()
                    && r.base.type_id() == std::any::TypeId::of::<QcEntity>()
                {
                    return Ok(Self::Entity(entity));
                }

                let guard = ThreadWorldContainer::try_get_context()?.world;
                let type_id = r.base.type_id();
                if type_id == std::any::TypeId::of::<QcString>() {
                    Self::String(r.downcast::<QcString>(guard)?)
                } else if type_id == std::any::TypeId::of::<QcField>() {
                    Self::Field(r.downcast::<QcField>(guard)?)
                } else {
                    return Err(crate::common::qc::qc_error(format!(
                        "Unexpected argument {value:?}"
                    )));
                }
            }
            other => {
                return Err(crate::common::qc::qc_error(format!("Unexpected argument {other:?}")));
            }
        })
    }

    /// The argument as a number (0 for non-numbers).
    pub fn float(&self) -> f32 {
        match self {
            Self::Float(f) => *f,
            // Functions aren't numbers, but null is 0 (and other functions aren't).
            Self::Function(f) => {
                if f.is_null() {
                    0.
                } else {
                    1.
                }
            }
            Self::Field(f) => f32::from(f.0),
            _ => 0.,
        }
    }

    /// The argument as a string (empty for non-strings).
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::String(s) => s.as_bytes().unwrap_or_default(),
            _ => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_mod_scripting_qcvm::qcvm::{BuiltinAddress, ErasedDefs};
    use qcvm_defs_quake1::BuiltinAddr;

    use super::*;

    #[test]
    fn extension_numbers_dont_shadow_quake() {
        for builtin in ExtBuiltinAddr::ALL {
            assert_eq!(
                BuiltinAddr::from_number(builtin.number()),
                None,
                "#{} is one of Quake's builtins",
                builtin.number()
            );
        }
    }

    #[test]
    fn builtins_resolve_by_number() {
        let defs: &dyn ErasedDefs = &SeismonDefs;
        assert_eq!(defs.builtin_name(12), Some("vlen"));
        assert_eq!(defs.builtin_name(94), Some("min"));
        assert_eq!(defs.builtin_name(218), Some("bitshift"));
        assert_eq!(defs.builtin_name(232), Some("addstat"));
        assert_eq!(defs.builtin_name(5), None);
        assert_eq!(defs.crc(), 5927);
        assert_eq!(
            SeismonBuiltinAddr::VARIANTS.len(),
            BuiltinAddr::VARIANTS.len() + ExtBuiltinAddr::ALL.len()
        );
    }
}
