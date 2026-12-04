//! Builtins about QuakeC functions and engine extensions (`isfunction`, `callfunction`,
//! `checkbuiltin`, `checkextension`).

use std::any::TypeId;

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{
    AppScriptFunctionRegistry, InteropError, NamespaceBuilder, ReflectReference, ScriptValue,
};
use bevy_mod_scripting_qcvm::{builtin_argc, builtin_vector_arg};

use super::AnyArg;
use crate::common::{
    qc::{
        qc_error,
        stub::{Any, S, string},
        with_vm_ctx,
    },
    script,
};

/// The extensions that both SSQC and CSQC support, see [`ext_builtins`](super::ext_builtins).
// TODO: `FRIK_FILE`, `DP_QC_FS_SEARCH`, `DP_QC_WHICHPACK` (and probably others too) are
// waiting on being able to synchronously access `AssetServer` from QuakeC.
pub const COMMON_EXTENSIONS: &[&str] = &[
    "DP_QC_ASINACOSATANATAN2TAN",
    "DP_QC_COPYENTITY",
    "DP_QC_CRC16",
    "DP_QC_CVAR_DEFSTRING",
    "DP_QC_CVAR_DESCRIPTION",
    "DP_QC_CVAR_STRING",
    "DP_QC_CVAR_TYPE",
    "DP_QC_DIGEST",
    "DP_QC_EDICT_NUM",
    "DP_QC_ENTITYDATA",
    "DP_QC_ENTITYSTRING",
    "DP_QC_ETOS",
    "DP_QC_FINDCHAIN",
    "DP_QC_FINDCHAINFLAGS",
    "DP_QC_FINDCHAINFLOAT",
    "DP_QC_FINDCHAIN_TOFIELD",
    "DP_QC_FINDFLAGS",
    "DP_QC_FINDFLOAT",
    "DP_QC_LOG",
    "DP_QC_MINMAXBOUND",
    "DP_QC_RANDOMVEC",
    "DP_QC_SINCOSSQRTPOW",
    "DP_QC_SPRINTF",
    "DP_QC_STRFTIME",
    "DP_QC_STRINGBUFFERS",
    "DP_QC_STRINGBUFFERS_CVARLIST",
    "DP_QC_STRINGCOLORFUNCTIONS",
    "DP_QC_STRING_CASE_FUNCTIONS",
    "DP_QC_STRREPLACE",
    "DP_QC_TOKENIZEBYSEPARATOR",
    "DP_QC_TOKENIZE_CONSOLE",
    "DP_QC_UNLIMITEDTEMPSTRINGS",
    "DP_QC_URI_ESCAPE",
    "DP_QC_VECTORVECTORS",
    "DP_REGISTERCVAR",
    "EXT_BITSHIFT",
    "FTE_QC_CHECKCOMMAND",
    "FTE_STRINGS",
    "KRIMZON_SV_PARSECLIENTCOMMAND",
];

/// The extensions that a VM supports on top of [`COMMON_EXTENSIONS`], on its worldspawn.
#[derive(Component, Debug, Clone, Default)]
pub struct QcExtensions(pub &'static [&'static str]);

pub fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("isfunction", |name: S| {
        with_vm_ctx(|ctx| {
            let name = String::from_utf8_lossy(string(&name));
            Ok(if ctx.schema()?.defines(&name) { 1. } else { 0. })
        })
    })
    .register("callfunction", |a: Any, b: Any, c: Any, d: Any, e: Any, f: Any, g: Any, h: Any| {
        let argc = builtin_argc();
        if argc == 0 {
            return Err(qc_error("callfunction needs at least one argument"));
        }
        let raw = [a, b, c, d, e, f, g, h];
        let decoded = raw[..argc.min(raw.len())]
            .iter()
            .map(AnyArg::decode)
            .collect::<Result<Vec<_>, InteropError>>()?;
        let (name, args) = decoded.split_last().expect("argc > 0");
        let AnyArg::String(name) = name else {
            return Err(qc_error("callfunction: the last argument must be a function name"));
        };

        with_vm_ctx(|ctx| {
            // FTEQW does nothing for undefined functions.
            let Some(name) = name.to_string_lossy() else {
                return Ok(());
            };
            let Some(function) = ctx.schema()?.function(&name).cloned() else {
                return Ok(());
            };

            // The arguments are passed through as they are. Their types aren't known, so
            // anything that isn't a string or entity is passed as a vector, which a float
            // parameter reads the first component of.
            let args = args
                .iter()
                .enumerate()
                .map(|(i, arg)| match arg {
                    AnyArg::Void => ScriptValue::Unit,
                    AnyArg::String(s) => {
                        ScriptValue::Reference(ReflectReference::new_allocated(s.clone()))
                    }
                    AnyArg::Entity(e) => ScriptValue::Reference(ctx.entity_ref(*e)),
                    AnyArg::Function(f) => f.to_script(),
                    AnyArg::Field(f) => ScriptValue::Reference(ReflectReference::new_allocated(*f)),
                    AnyArg::Float(x) => match builtin_vector_arg(i) {
                        Some(v) => ScriptValue::List(
                            v.to_array()
                                .into_iter()
                                .map(|f| ScriptValue::Float(f.into()))
                                .collect(),
                        ),
                        None => ScriptValue::Float((*x).into()),
                    },
                })
                .collect::<Vec<_>>();

            script::call_fn_with(ctx.world, &function, args)?;

            Ok(())
        })
    })
    .register("checkbuiltin", |function: Any| {
        let function = AnyArg::decode(&function)?;
        with_vm_ctx(|ctx| {
            let AnyArg::Function(function) = function else {
                return Ok(0.);
            };
            let Some(function) = function.function() else {
                return Ok(0.);
            };
            // Builtins are the functions registered in this namespace.
            let registered = ctx
                .world
                .resource::<AppScriptFunctionRegistry>()
                .read()
                .get_function(TypeId::of::<N>(), function.name().clone())
                .is_ok_and(|registered| registered == function);
            Ok(if registered { 1. } else { 0. })
        })
    })
    .register("checkextension", |name: S| {
        with_vm_ctx(|ctx| {
            let name = String::from_utf8_lossy(string(&name));
            let extra = ctx.world.get::<QcExtensions>(ctx.root).map_or(&[][..], |e| e.0);
            let supported = COMMON_EXTENSIONS
                .iter()
                .chain(extra)
                .any(|extension| extension.eq_ignore_ascii_case(&name));
            Ok(if supported { 1. } else { 0. })
        })
    });
}
