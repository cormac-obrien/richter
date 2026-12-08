//! Cvar and console builtins (`registercvar`, `cvar_string`, `print` etc.), as in FTEQW.

use bevy::prelude::*;
use bevy_mod_commands::{CmdKind, Registry};
use bevy_mod_scripting::bindings::{NamespaceBuilder, V};
use bevy_mod_scripting_qcvm::qcvm::{BuiltinListDefs, QcDefs};
use bevy_mod_scripting_qcvm::{QcString, builtin_argc};

use super::qc_string;
use crate::common::{
    console::ConsolePrint,
    qc::{
        QC_CREATED_HELP,
        extension::SeismonExtension,
        stub::{S, string},
        text::wildcmp,
        with_vm_ctx,
    },
};

/// `cvar_type`'s flags (`CVAR_TYPEFLAG_*`).
pub mod cvar_type {
    pub const EXISTS: u32 = 1 << 0;
    pub const SAVED: u32 = 1 << 1;
    pub const PRIVATE: u32 = 1 << 2;
    pub const ENGINE: u32 = 1 << 3;
    pub const HAS_DESCRIPTION: u32 = 1 << 4;
    pub const READONLY: u32 = 1 << 5;
}

/// `cvar_type` for the cvar `name`.
pub fn cvar_type_flags(registry: &Registry, name: &str) -> u32 {
    let Some(command) = registry.get(name) else {
        return 0;
    };
    let CmdKind::Cvar { cvar, .. } = &command.kind else {
        return 0;
    };

    let mut flags = cvar_type::EXISTS;
    if cvar.archive {
        flags |= cvar_type::SAVED;
    }
    if &*command.help != QC_CREATED_HELP {
        flags |= cvar_type::ENGINE;
    }
    if !command.help.is_empty() {
        flags |= cvar_type::HAS_DESCRIPTION;
    }
    flags
}

/// Whether `name` matches `buf_cvarlist`'s `pattern`: a wildcard pattern if it has `*` or `?`, or
/// otherwise a prefix. An empty pattern matches everything.
fn matches_pattern(name: &[u8], pattern: &[u8]) -> bool {
    if pattern.contains(&b'*') || pattern.contains(&b'?') {
        wildcmp(pattern, name, false)
    } else {
        name.starts_with(pattern)
    }
}

/// The names of the cvars for `buf_cvarlist`: those matching `pattern` but not `antipattern`
/// (where empty patterns are ignored), sorted.
pub fn cvar_list(registry: &Registry, pattern: &[u8], antipattern: &[u8]) -> Vec<String> {
    let mut names = registry
        .cvar_names()
        .filter(|name| pattern.is_empty() || matches_pattern(name.as_bytes(), pattern))
        .filter(|name| antipattern.is_empty() || !matches_pattern(name.as_bytes(), antipattern))
        .map(|name| name.as_str().to_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// `checkcommand`: 1 for a command, 2 for an alias, 3 for a cvar and 0 if `name` doesn't exist.
pub fn check_command(registry: &Registry, name: &str) -> f32 {
    match registry.get(name).map(|command| &command.kind) {
        Some(CmdKind::Builtin(_) | CmdKind::Action { .. }) => 1.,
        Some(CmdKind::Alias(_)) => 2.,
        Some(CmdKind::Cvar { .. }) => 3.,
        None => 0.,
    }
}

/// Prints to the console of `console`, like `print`.
pub fn console_print(world: &mut World, console: Entity, text: &[u8]) {
    info!("{}", String::from_utf8_lossy(text).trim_end());
    world.write_message(ConsolePrint::new(console, text.to_vec()));
}

fn lossy(s: &S) -> String {
    String::from_utf8_lossy(string(s)).into_owned()
}

/// Cvar and console builtins (`registercvar`, `cvar_string`, `checkcommand`, `print` etc.).
#[derive(Debug, Clone, Copy, Default)]
pub struct CvarExtension;

/// The numbers of [`CvarExtension`]'s builtins, as numbered by DarkPlaces and FTEQW.
static CVAR_BUILTINS: BuiltinListDefs = BuiltinListDefs(&[(339, "print")]);

impl SeismonExtension for CvarExtension {
    fn names(&self) -> &'static [&'static str] {
        &[
            "DP_QC_CVAR_DEFSTRING",
            "DP_QC_CVAR_DESCRIPTION",
            "DP_QC_CVAR_STRING",
            "DP_QC_CVAR_TYPE",
            "DP_REGISTERCVAR",
            "DP_SV_PRINT",
            "FTE_QC_CHECKCOMMAND",
        ]
    }

    fn defs(&self) -> Option<&'static dyn QcDefs> {
        Some(&CVAR_BUILTINS)
    }

    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        register(ns);
    }
}

fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("registercvar", |name: S, value: S, _flags: f32| {
        // FTEQW ignores the default value unless the flags are passed too.
        let value = if builtin_argc() > 2 { lossy(&value) } else { String::new() };
        with_vm_ctx(|ctx| {
            let mut registry = ctx.registry_mut()?;
            let name = lossy(&name);
            if registry.contains(&name) {
                return Ok(0.);
            }
            registry.insert_cvar(name, value, QC_CREATED_HELP);
            Ok(1.)
        })
    })
    .register("cvar_string", |name: S| {
        with_vm_ctx(|ctx| {
            let name = lossy(&name);
            let value = ctx
                .registry()?
                .cvar_value(&name)
                .ok()
                .or_else(|| ctx.fallback_cvar(&name).cloned());
            Ok(match value {
                Some(value) => qc_string(value.to_string()),
                None => V(QcString::from("")),
            })
        })
    })
    .register("cvar_defstring", |name: S| {
        with_vm_ctx(|ctx| {
            let registry = ctx.registry()?;
            Ok(match registry.get_cvar(lossy(&name)) {
                Some(cvar) => qc_string(cvar.default.to_string()),
                None => V(QcString::from("")),
            })
        })
    })
    .register("cvar_description", |name: S| {
        with_vm_ctx(|ctx| {
            let registry = ctx.registry()?;
            Ok(match registry.get(lossy(&name)) {
                Some(command) if matches!(command.kind, CmdKind::Cvar { .. }) => {
                    qc_string(command.help.as_bytes())
                }
                _ => V(QcString::from("")),
            })
        })
    })
    .register("cvar_type", |name: S| {
        with_vm_ctx(|ctx| {
            let name = lossy(&name);
            let flags = match cvar_type_flags(ctx.registry()?, &name) {
                0 if ctx.fallback_cvar(&name).is_some() => cvar_type::EXISTS | cvar_type::ENGINE,
                flags => flags,
            };
            Ok(flags as f32)
        })
    })
    .register("checkcommand", |name: S| {
        with_vm_ctx(|ctx| Ok(check_command(ctx.registry()?, &lossy(&name))))
    })
    .register("print", |a: S, b: S, c: S, d: S, e: S, f: S, g: S, h: S| {
        let args = [&a, &b, &c, &d, &e, &f, &g, &h];
        let count = builtin_argc().clamp(1, args.len());
        let text = args[..count].iter().flat_map(|s| string(s)).copied().collect::<Vec<_>>();
        with_vm_ctx(|ctx| {
            let console = ctx.console()?;
            console_print(ctx.world, console, &text);
            Ok(())
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_queries() {
        let mut registry = Registry::new();
        // An engine cvar, and two created by QuakeC.
        registry.insert_cvar("sv_gravity", "800", "Gravity");
        registry.insert_cvar("qc_thing", "a b", QC_CREATED_HELP);
        registry.insert_cvar("sv_maxspeed", "320", QC_CREATED_HELP);

        assert_eq!(registry.get_cvar("qc_thing").unwrap().value().as_str(), "a b");
        assert_eq!(
            cvar_type_flags(&registry, "sv_gravity"),
            cvar_type::EXISTS | cvar_type::ENGINE | cvar_type::HAS_DESCRIPTION
        );
        assert_eq!(
            cvar_type_flags(&registry, "qc_thing"),
            cvar_type::EXISTS | cvar_type::HAS_DESCRIPTION
        );
        assert_eq!(cvar_type_flags(&registry, "nope"), 0);
        assert_eq!(check_command(&registry, "sv_gravity"), 3.);
        assert_eq!(check_command(&registry, "nope"), 0.);

        assert_eq!(cvar_list(&registry, b"sv_", b""), ["sv_gravity", "sv_maxspeed"]);
        assert_eq!(cvar_list(&registry, b"*", b"sv_g*"), ["qc_thing", "sv_maxspeed"]);
    }
}
