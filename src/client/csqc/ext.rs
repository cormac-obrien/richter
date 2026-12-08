//! The engine extensions that only CSQC has.

use bevy::prelude::*;
use bevy_mod_commands::RegisterCmdExt as _;
use bevy_mod_scripting::bindings::NamespaceBuilder;

use super::stubs;
use crate::common::qc::extension::SeismonExtension;

/// CSQC itself: its cvars, and the names of the extensions whose builtins are part of CSQC's
/// builtins (see [`register_builtins`](super::register_builtins)).
#[derive(Debug, Clone, Copy, Default)]
pub struct CsqcExtension;

impl SeismonExtension for CsqcExtension {
    fn names(&self) -> &'static [&'static str] {
        &["DP_QC_GETLIGHT", "DP_QC_TRACEBOX", "DP_QC_TRACETOSS", "DP_SV_POINTSOUND"]
    }

    fn registry(&self, entity: &mut EntityWorldMut) {
        entity.cvar("cl_nocsqc", "0", "Set to 1 to never use client-side QuakeC (csprogs.dat)");
    }
}

/// Drawing polygons (`R_BeginPolygon` etc.).
///
/// These are stubs, so this is added hidden.
// TODO: Design how immediate-mode polygons map onto the renderer.
#[derive(Debug, Clone, Copy, Default)]
pub struct PolygonExtension;

impl SeismonExtension for PolygonExtension {
    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        stubs::polygon_builtins(ns);
    }
}

/// Querying the surfaces of brush models (`getsurfacenumpoints` etc.).
///
/// These are stubs, so this is added hidden.
#[derive(Debug, Clone, Copy, Default)]
pub struct SurfaceQueryExtension;

impl SeismonExtension for SurfaceQueryExtension {
    fn names(&self) -> &'static [&'static str] {
        &["DP_QC_GETSURFACE"]
    }

    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        stubs::surface_builtins(ns);
    }
}
