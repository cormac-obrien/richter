// Generated from the core CSQC builtin table (the builtins that both FTEQW and QuakeSpasm-Spiked
// support in CSQC, as in `qcvm_defs_csqc`), with signatures from FTEQW's `pr_dumpplatform`.
// Builtins are implemented by replacing the body of their stub (and moving shared ones that don't
// depend on the client to `core_builtins`).

//! Stubs for the CSQC builtins that aren't [`core_builtins`](crate::common::qc::core_builtins).
//!
//! Each stub has the Rust signature of its QuakeC prototype, and returns an error until it is
//! implemented. Calling one shuts CSQC down (see [`super::call_entry`]).

use bevy_mod_scripting::bindings::{InteropError, NamespaceBuilder, V};
use bevy_mod_scripting_qcvm::QCString;

use crate::common::qc::stub::{Any, Ent, S, Vec3Arg, unimplemented_builtin};

/// Quake builtins whose behaviour depends on running on the client (e.g. local sounds, the
/// client's precaches and collision), so they can't share the server's implementation.
pub fn engine_builtins<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns
        // `void(float lightstyle, string stylestring, optional vector rgb)`
        .register(
            "lightstyle",
            |_lightstyle: f32, _stylestring: S, _rgb: Vec3Arg| -> Result<(), InteropError> {
                unimplemented_builtin!("lightstyle", 35)
            },
        );
}

/// Extension builtins that both SSQC and CSQC have in FTEQW, which Seismon's SSQC doesn't
/// implement yet.
pub fn extension_builtins<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns
        // `vector(vector org)`
        .register("getlight", |_org: Vec3Arg| -> Result<[f32; 3], InteropError> {
            unimplemented_builtin!("getlight", 92)
        })
        // `void(string texturename, optional float flags, optional float is2d)`
        .register(
            "R_BeginPolygon",
            |_texturename: S, _flags: f32, _is2d: f32| -> Result<(), InteropError> {
                unimplemented_builtin!("R_BeginPolygon", 306)
            },
        )
        // `void(vector org, vector texcoords, vector rgb, float alpha)`
        .register(
            "R_PolygonVertex",
            |_org: Vec3Arg,
             _texcoords: Vec3Arg,
             _rgb: Vec3Arg,
             _alpha: f32|
             -> Result<(), InteropError> {
                unimplemented_builtin!("R_PolygonVertex", 307)
            },
        )
        // `void()`
        .register("R_EndPolygon", || -> Result<(), InteropError> {
            unimplemented_builtin!("R_EndPolygon", 308)
        })
        // `float(entity e, float s)`
        .register("getsurfacenumpoints", |_e: Ent, _s: f32| -> Result<f32, InteropError> {
            unimplemented_builtin!("getsurfacenumpoints", 434)
        })
        // `vector(entity e, float s, float n)`
        .register(
            "getsurfacepoint",
            |_e: Ent, _s: f32, _n: f32| -> Result<[f32; 3], InteropError> {
                unimplemented_builtin!("getsurfacepoint", 435)
            },
        )
        // `vector(entity e, float s)`
        .register("getsurfacenormal", |_e: Ent, _s: f32| -> Result<[f32; 3], InteropError> {
            unimplemented_builtin!("getsurfacenormal", 436)
        })
        // `string(entity e, float s)`
        .register("getsurfacetexture", |_e: Ent, _s: f32| -> Result<V<QCString>, InteropError> {
            unimplemented_builtin!("getsurfacetexture", 437)
        })
        // `float(entity e, vector p)`
        .register("getsurfacenearpoint", |_e: Ent, _p: Vec3Arg| -> Result<f32, InteropError> {
            unimplemented_builtin!("getsurfacenearpoint", 438)
        })
        // `vector(entity e, float s, vector p)`
        .register(
            "getsurfaceclippedpoint",
            |_e: Ent, _s: f32, _p: Vec3Arg| -> Result<[f32; 3], InteropError> {
                unimplemented_builtin!("getsurfaceclippedpoint", 439)
            },
        )
        // `vector(entity e, float s, float n, float a)`
        .register(
            "getsurfacepointattribute",
            |_e: Ent, _s: f32, _n: f32, _a: f32| -> Result<[f32; 3], InteropError> {
                unimplemented_builtin!("getsurfacepointattribute", 486)
            },
        )
        // `float(entity e, float s)`
        .register("getsurfacenumtriangles", |_e: Ent, _s: f32| -> Result<f32, InteropError> {
            unimplemented_builtin!("getsurfacenumtriangles", 628)
        })
        // `vector(entity e, float s, float n)`
        .register(
            "getsurfacetriangle",
            |_e: Ent, _s: f32, _n: f32| -> Result<[f32; 3], InteropError> {
                unimplemented_builtin!("getsurfacetriangle", 629)
            },
        );
}

/// Builtins that only CSQC has.
pub fn csqc_only_builtins<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register(
        "dynamiclight_add",
        |_org: Vec3Arg,
         _radius: f32,
         _lightcolours: Vec3Arg,
         _style: f32,
         _cubemapname: S,
         _pflags: f32|
         -> Result<f32, InteropError> { unimplemented_builtin!("dynamiclight_add", 305) },
    )
    // `void(string evname, string evargs, ...)`
    .register(
        "sendevent",
        |_evname: S,
         _evargs: S,
         _va0: Any,
         _va1: Any,
         _va2: Any,
         _va3: Any,
         _va4: Any,
         _va5: Any|
         -> Result<(), InteropError> { unimplemented_builtin!("sendevent", 359) },
    )
    // `float()`
    .register("readbyte", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readbyte", 360)
    })
    // `float()`
    .register("readchar", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readchar", 361)
    })
    // `float()`
    .register("readshort", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readshort", 362)
    })
    // `float()`
    .register("readlong", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readlong", 363)
    })
    // `float()`
    .register("readcoord", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readcoord", 364)
    })
    // `float()`
    .register("readangle", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readangle", 365)
    })
    // `string()`
    .register("readstring", || -> Result<V<QCString>, InteropError> {
        unimplemented_builtin!("readstring", 366)
    })
    // `float()`
    .register("readfloat", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readfloat", 367)
    })
    // `float()`
    .register("readentitynum", || -> Result<f32, InteropError> {
        unimplemented_builtin!("readentitynum", 368)
    })
    // `__variant(float entnum, float fieldnum)`
    .register("getentity", |_entnum: f32, _fieldnum: f32| -> Result<Any, InteropError> {
        unimplemented_builtin!("getentity", 504)
    })
    // `float(string sample)`
    .register("soundlength", |_sample: S| -> Result<f32, InteropError> {
        unimplemented_builtin!("soundlength", 534)
    })
    // `__double()`
    .register("readdouble", || -> Result<Any, InteropError> {
        unimplemented_builtin!("readdouble", 0)
    })
    // `int()`
    .register("readint", || -> Result<Any, InteropError> { unimplemented_builtin!("readint", 0) })
    // `__int64()`
    .register("readint64", || -> Result<Any, InteropError> {
        unimplemented_builtin!("readint64", 0)
    })
    // `__uint64()`
    .register("readuint64", || -> Result<Any, InteropError> {
        unimplemented_builtin!("readuint64", 0)
    });
}
