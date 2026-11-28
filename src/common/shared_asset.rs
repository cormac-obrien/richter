//! Sharing parsed assets between worlds, so that a file isn't loaded once per world.
//!
//! The world that owns an asset (e.g. the client, which renders the map) loads it as usual. Another
//! world (e.g. a server, possibly on another thread with its own [`AssetServer`]) loads a
//! [`Shared<A>`] from the same path instead. [`SharedLoader`] asks the owning [`AssetServer`] for
//! the asset, waits for the owning world to publish its [`SharedAsset::ServerAsset`] view, and
//! never reads the file itself.
//!
//! Both halves can be installed in the same world with [`SharedAssetPlugin`].

use std::{
    marker::PhantomData,
    ops::Deref,
    sync::{Arc, RwLock},
};

use bevy::{
    asset::{AssetLoadFailedEvent, AssetLoader, AssetPath, LoadContext, io::Reader},
    platform::collections::HashMap,
    prelude::*,
};
use bevy_trenchbroom::bsp::Bsp;
use event_listener::Event;
use qbsp::BspData;
use snafu::Snafu;

/// An asset that other worlds can load as a [`Shared<Self>`] without loading it again.
pub trait SharedAsset: Asset {
    /// What the other worlds see of this asset. Created from a borrow, because the owning world
    /// keeps the original, so this should be cheap (e.g. cloning `Arc`s).
    type ServerAsset: for<'a> From<&'a Self> + Clone + Send + Sync + 'static;
}

/// An asset loaded by another world, as seen by this one.
///
/// Holds the owning world's handle, which keeps the source asset alive while this is in use.
#[derive(Asset, TypePath)]
pub struct Shared<A: SharedAsset> {
    value: A::ServerAsset,
    source: Handle<A>,
}

impl<A: SharedAsset> Shared<A> {
    /// The owning world's handle to the source asset.
    pub fn source(&self) -> &Handle<A> {
        &self.source
    }
}

impl<A: SharedAsset> Deref for Shared<A> {
    type Target = A::ServerAsset;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

/// A failure loading the source asset, as recorded by the owning world.
type SourceError = Arc<str>;

#[expect(type_alias_bounds, reason = "We need the bound to access `A::ServerAsset`")]
type CacheMap<A: SharedAsset> = HashMap<AssetId<A>, Result<A::ServerAsset, SourceError>>;

struct CacheInner<A: SharedAsset> {
    entries: RwLock<CacheMap<A>>,
    /// Notified whenever an entry is published.
    published: Event,
}

/// The [`SharedAsset::ServerAsset`]s that the owning world has published, by source asset.
///
/// A resource in the owning world. Clones share the same cache.
#[derive(Resource)]
pub struct SharedAssetCache<A: SharedAsset>(Arc<CacheInner<A>>);

impl<A: SharedAsset> Clone for SharedAssetCache<A> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<A: SharedAsset> Default for SharedAssetCache<A> {
    fn default() -> Self {
        Self(Arc::new(CacheInner { entries: default(), published: Event::new() }))
    }
}

impl<A: SharedAsset> SharedAssetCache<A> {
    fn publish(&self, id: AssetId<A>, entry: Result<A::ServerAsset, SourceError>) {
        self.0.entries.write().unwrap().insert(id, entry);
        self.0.published.notify(usize::MAX);
    }

    fn remove(&self, id: AssetId<A>) {
        self.0.entries.write().unwrap().remove(&id);
    }

    fn get(&self, id: AssetId<A>) -> Option<Result<A::ServerAsset, SourceError>> {
        self.0.entries.read().unwrap().get(&id).cloned()
    }

    /// Waits until the owning world has published `id`.
    async fn wait_for(&self, id: AssetId<A>) -> Result<A::ServerAsset, SourceError> {
        loop {
            // Listen before checking, so that a publish in between isn't missed.
            let listener = self.0.published.listen();
            if let Some(entry) = self.get(id) {
                return entry;
            }
            listener.await;
        }
    }
}

/// Publishes the owning world's assets to its [`SharedAssetCache`].
fn publish_shared<A: SharedAsset>(
    cache: Res<SharedAssetCache<A>>,
    assets: Res<Assets<A>>,
    mut events: MessageReader<AssetEvent<A>>,
    mut failures: MessageReader<AssetLoadFailedEvent<A>>,
) {
    for event in events.read() {
        match *event {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => {
                if let Some(asset) = assets.get(id) {
                    cache.publish(id, Ok(asset.into()));
                }
            }
            AssetEvent::Removed { id } | AssetEvent::Unused { id } => cache.remove(id),
            AssetEvent::LoadedWithDependencies { .. } => {}
        }
    }

    for failure in failures.read() {
        cache.publish(failure.id, Err(failure.error.to_string().into()));
    }
}

/// Loads a [`Shared<A>`] by asking the owning world's [`AssetServer`] for the `A` at the same
/// path.
///
/// Declares no extensions, so it is only used for loads typed as [`Shared<A>`], and doesn't
/// compete with `A`'s own loader.
#[derive(TypePath)]
pub struct SharedLoader<A: SharedAsset> {
    owner: AssetServer,
    cache: SharedAssetCache<A>,
}

/// The owning world failed to load the source of a [`Shared`] asset.
#[derive(Snafu, Debug)]
#[snafu(display("Failed loading shared asset {path}: {message}"))]
pub struct SharedAssetError {
    path: AssetPath<'static>,
    message: SourceError,
}

impl<A: SharedAsset> AssetLoader for SharedLoader<A> {
    type Asset = Shared<A>;
    type Settings = ();
    type Error = SharedAssetError;

    async fn load(
        &self,
        // The owning world reads the file.
        _reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<Shared<A>, SharedAssetError> {
        let path = load_context.path().clone_owned();
        let source = self.owner.load::<A>(path.clone());
        match self.cache.wait_for(source.id()).await {
            Ok(value) => Ok(Shared { value, source }),
            Err(message) => Err(SharedAssetError { path, message }),
        }
    }
}

/// Makes this world the owner of `A`s that other worlds can load as [`Shared<A>`]. Returns the
/// cache to pass to [`add_shared_loader`] in those worlds.
pub fn add_shared_source<A: SharedAsset>(app: &mut App) -> SharedAssetCache<A> {
    if let Some(cache) = app.world().get_resource::<SharedAssetCache<A>>() {
        return cache.clone();
    }

    let cache = SharedAssetCache::<A>::default();
    app.insert_resource(cache.clone()).add_systems(Last, publish_shared::<A>);
    cache
}

/// Lets this world load [`Shared<A>`]s from the world that owns `owner` and `cache`.
pub fn add_shared_loader<A: SharedAsset>(
    app: &mut App,
    owner: AssetServer,
    cache: SharedAssetCache<A>,
) {
    app.init_asset::<Shared<A>>().register_asset_loader(SharedLoader { owner, cache });
}

/// Installs both halves in one world, so that it can load [`Shared<A>`]s of its own `A`s.
pub struct SharedAssetPlugin<A>(PhantomData<fn() -> A>);

impl<A> Default for SharedAssetPlugin<A> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<A: SharedAsset> Plugin for SharedAssetPlugin<A> {
    fn build(&self, app: &mut App) {
        let cache = add_shared_source::<A>(app);
        let owner = app.world().resource::<AssetServer>().clone();
        add_shared_loader(app, owner, cache);
    }
}

/// What a server needs of a [`Bsp`]: the parsed file, without the client's meshes and textures.
#[derive(Clone, Debug)]
pub struct ServerBsp {
    pub data: Arc<BspData>,
}

impl From<&Bsp> for ServerBsp {
    fn from(bsp: &Bsp) -> Self {
        Self { data: bsp.data.clone() }
    }
}

impl SharedAsset for Bsp {
    type ServerAsset = ServerBsp;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::asset::{
        LoadState,
        io::{
            AssetSourceBuilder, AssetSourceId,
            memory::{Dir, MemoryAssetReader},
        },
    };

    use super::*;

    #[derive(Asset, TypePath, Debug)]
    struct Text(Arc<str>);

    impl From<&Text> for Arc<str> {
        fn from(text: &Text) -> Self {
            text.0.clone()
        }
    }

    impl SharedAsset for Text {
        type ServerAsset = Arc<str>;
    }

    #[derive(TypePath)]
    struct TextLoader;

    impl AssetLoader for TextLoader {
        type Asset = Text;
        type Settings = ();
        type Error = std::io::Error;

        async fn load(
            &self,
            reader: &mut dyn Reader,
            _: &(),
            _: &mut LoadContext<'_>,
        ) -> Result<Text, std::io::Error> {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await?;
            let text = String::from_utf8(bytes).map_err(std::io::Error::other)?;
            Ok(Text(text.into()))
        }

        fn extensions(&self) -> &[&str] {
            &["txt"]
        }
    }

    fn dir() -> Dir {
        let dir = Dir::default();
        dir.insert_asset_text("hello.txt".as_ref(), "hello");
        dir.insert_asset("invalid.txt".as_ref(), vec![0xff, 0xfe]);
        dir
    }

    /// An app whose assets are read from `dir`. Both worlds read the same files, as a server
    /// reads the same pak files as its client.
    fn app(dir: Dir) -> App {
        let mut app = App::new();
        app.register_asset_source(
            AssetSourceId::Default,
            AssetSourceBuilder::new(move || Box::new(MemoryAssetReader { root: dir.clone() })),
        )
        .add_plugins((MinimalPlugins, AssetPlugin::default()));
        app
    }

    fn owner_app(dir: Dir) -> App {
        let mut app = app(dir);
        app.init_asset::<Text>().register_asset_loader(TextLoader);
        app
    }

    /// Updates `apps` until `done` returns true.
    fn update_until(apps: &mut [&mut App], mut done: impl FnMut(&[&mut App]) -> bool) {
        for _ in 0..1000 {
            for app in apps.iter_mut() {
                app.update();
            }
            if done(apps) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("Timed out");
    }

    fn is_settled<A: Asset>(app: &App, handle: &Handle<A>) -> bool {
        matches!(
            app.world().resource::<AssetServer>().load_state(handle),
            LoadState::Loaded | LoadState::Failed(_)
        )
    }

    #[test]
    fn same_world() {
        let mut app = owner_app(dir());
        app.add_plugins(SharedAssetPlugin::<Text>::default());

        let shared: Handle<Shared<Text>> = app.world().resource::<AssetServer>().load("hello.txt");
        update_until(&mut [&mut app], |apps| is_settled(apps[0], &shared));

        let world = app.world();
        let shared = world.resource::<Assets<Shared<Text>>>().get(&shared).unwrap();
        assert_eq!(&**shared.deref(), "hello");

        // The source is the owner's own asset, loaded once, and kept alive by `Shared`.
        let texts = world.resource::<Assets<Text>>();
        assert_eq!(texts.len(), 1);
        assert!(Arc::ptr_eq(&texts.get(shared.source()).unwrap().0, &shared.value));
    }

    #[test]
    fn two_worlds() {
        let dir = dir();
        let mut owner = owner_app(dir.clone());
        let cache = add_shared_source::<Text>(&mut owner);

        // The other world has no loader for `Text` of its own.
        let mut other = app(dir);
        let owner_server = owner.world().resource::<AssetServer>().clone();
        add_shared_loader(&mut other, owner_server, cache);

        let shared: Handle<Shared<Text>> =
            other.world().resource::<AssetServer>().load("hello.txt");
        update_until(&mut [&mut owner, &mut other], |apps| is_settled(apps[1], &shared));

        let shared = other.world().resource::<Assets<Shared<Text>>>().get(&shared).unwrap();
        assert_eq!(&**shared.deref(), "hello");
        assert_eq!(owner.world().resource::<Assets<Text>>().len(), 1);
    }

    #[test]
    fn source_failure_fails_shared() {
        let mut app = owner_app(dir());
        app.add_plugins(SharedAssetPlugin::<Text>::default());

        let shared: Handle<Shared<Text>> =
            app.world().resource::<AssetServer>().load("invalid.txt");
        update_until(&mut [&mut app], |apps| is_settled(apps[0], &shared));

        assert!(matches!(
            app.world().resource::<AssetServer>().load_state(&shared),
            LoadState::Failed(_)
        ));
    }
}
