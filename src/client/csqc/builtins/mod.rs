//! The CSQC builtins that depend on running on the client (and aren't shared with the server, as
//! [`core_builtins`](crate::common::qc::core_builtins) and
//! the [shared extensions](crate::common::qc::ext::SeismonExtensionsPlugins) are).

pub mod client;
pub mod draw;
pub mod effects;
pub mod hostcache;
pub mod light;
pub mod physics;
pub mod scene;
pub mod sound;

use bevy_mod_scripting::bindings::NamespaceBuilder;

/// Registers the client-only CSQC builtins.
pub fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    client::register(ns);
    draw::register(ns);
    effects::register(ns);
    hostcache::register(ns);
    light::register(ns);
    physics::register(ns);
    scene::register(ns);
    sound::register(ns);
}
