//! Builtins about builtins and engine extensions (`checkbuiltin`, `checkextension`).

use std::any::TypeId;

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{AppScriptFunctionRegistry, NamespaceBuilder};
use bevy_mod_scripting_qcvm::qcvm::{BuiltinListDefs, QcDefs};

use super::AnyArg;
use crate::common::qc::{
    extension::{QcExtensions, SeismonExtension},
    stub::{Any, S, string},
    with_vm_ctx,
};

/// The builtins that QuakeC uses to find out which builtins and engine extensions there are
/// (`checkbuiltin` and `checkextension`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ExtensionQueryExtension;

/// The numbers of [`ExtensionQueryExtension`]'s builtins.
static EXTENSION_QUERY_BUILTINS: BuiltinListDefs = BuiltinListDefs(&[(99, "checkextension")]);

impl SeismonExtension for ExtensionQueryExtension {
    fn defs(&self) -> Option<&'static dyn QcDefs> {
        Some(&EXTENSION_QUERY_BUILTINS)
    }

    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        register(ns);
    }
}

fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("checkbuiltin", |function: Any| {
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
            let supported =
                ctx.world.get::<QcExtensions>(ctx.root).is_some_and(|e| e.supports(&name));
            Ok(if supported { 1. } else { 0. })
        })
    });
}
