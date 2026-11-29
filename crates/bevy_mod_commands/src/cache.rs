//! Caching structs deserialized from cvars, so that code which reads them often (e.g. every
//! frame) doesn't deserialize them every time.

use std::marker::PhantomData;

use bevy_app::{App, PreUpdate};
use bevy_ecs::{
    component::Component, query::With, schedule::IntoScheduleConfigs as _, system::Query,
};
use serde::de::DeserializeOwned;

use crate::{CommandsSystems, ConsoleError, Registry};

/// A `T` deserialized from the cvars of the [`Registry`] on the same entity (see
/// [`Registry::read_cvars`]).
///
/// Add these with [`CvarCacheExt::cache_cvars`], which also keeps them up to date. Reading is
/// always correct: if a cvar has changed since the cache was refreshed (even earlier in the same
/// system), [`CvarCache::read`] deserializes it afresh.
#[derive(Component)]
pub struct CvarCache<T: Send + Sync + 'static> {
    /// The value, and the [`Registry::cvar_generation`] that it was read at.
    cached: Option<(u64, T)>,
}

impl<T: Send + Sync + 'static> Default for CvarCache<T> {
    fn default() -> Self {
        Self { cached: None }
    }
}

impl<T> CvarCache<T>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn current(&self, registry: &Registry) -> Option<&T> {
        self.cached
            .as_ref()
            .filter(|(generation, _)| *generation == registry.cvar_generation())
            .map(|(_, value)| value)
    }

    /// The current value of `T` according to `registry`, which should be the registry on the same
    /// entity as this cache.
    pub fn read(&self, registry: &Registry) -> Result<T, ConsoleError> {
        match self.current(registry) {
            Some(value) => Ok(value.clone()),
            None => registry.read_cvars(),
        }
    }

    /// Whether the cvars have changed since this was last refreshed.
    pub fn is_stale(&self, registry: &Registry) -> bool {
        self.current(registry).is_none()
    }

    /// Reads `T` from `registry` again. If that fails the cache is left empty, so that
    /// [`CvarCache::read`] returns the error.
    pub fn refresh(&mut self, registry: &Registry) {
        self.cached = registry.read_cvars().ok().map(|value| (registry.cvar_generation(), value));
    }
}

fn refresh_cvar_cache<O, T>(mut caches: Query<(&Registry, &mut CvarCache<T>), With<O>>)
where
    O: Component,
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    for (registry, mut cache) in &mut caches {
        if cache.is_stale(registry) {
            cache.refresh(registry);
        }
    }
}

/// See [`CvarCacheExt::cache_cvars`].
struct CacheCvars<O, T>(PhantomData<fn() -> (O, T)>);

/// Extension trait for caching cvars.
pub trait CvarCacheExt {
    /// Gives every `O` a [`CvarCache<T>`], refreshed in `PreUpdate` after commands have run.
    ///
    /// `O` entities should also have the [`Registry`] that the cvars are in. This must be called
    /// before the first `O` is spawned.
    fn cache_cvars<O, T>(&mut self) -> &mut Self
    where
        O: Component,
        T: DeserializeOwned + Clone + Send + Sync + 'static;
}

impl CvarCacheExt for App {
    fn cache_cvars<O, T>(&mut self) -> &mut Self
    where
        O: Component,
        T: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        // Adding a plugin twice panics, and so would registering the requirement twice.
        if self.world().contains_non_send::<CacheCvars<O, T>>() {
            return self;
        }
        self.world_mut().insert_non_send(CacheCvars::<O, T>(PhantomData));

        self.register_required_components::<O, CvarCache<T>>()
            .add_systems(PreUpdate, refresh_cvar_cache::<O, T>.after(CommandsSystems))
    }
}
