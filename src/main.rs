#[cfg(feature = "dev-tools")]
mod dev;
mod menu;

use std::{path::PathBuf, process::ExitCode, sync::Arc};

use bevy::{
    audio::AudioPlugin,
    camera::{Exposure, Hdr},
    core_pipeline::tonemapping::Tonemapping,
    image::{ImageFilterMode, ImageSamplerDescriptor},
    post_process::bloom::Bloom,
    prelude::*,
    render::view::ColorGrading,
    window::{PresentMode, PrimaryWindow},
};
use bevy_mod_commands::{Cmd, CvarValue, PendingCommands, RegisterCmdExt as _};
use bevy_mod_mdl::MdlPlugin;
use bevy_mod_pakfile::PakfilePlugin;
use bevy_mod_spr::SprPlugin;
use bevy_seedling::{
    context::AudioContextConfig, firewheel::FirewheelConfig, spatial::SpatialListener3D,
};
use clap::Parser;
use seismon::{
    client::{
        SeismonClientPlugin, SeismonGameSettings, check_game_dirs, default_overlay_camera,
        default_world_camera,
    },
    common::{Template, console::StuffCmds, default_base_dir},
    listen::{ListenServerMode, SeismonListenServerPlugin},
};

#[derive(Parser, Debug)]
struct Opt {
    /// The path to the directory that contains `id1` (the base game).
    #[arg(long, short = 'd')]
    base_dir: Option<PathBuf>,

    /// If specified, which mod to run.
    #[arg(long)]
    game: Option<String>,

    /// How to run the listen server.
    #[arg(long, value_enum, default_value_t)]
    listen_server_mode: ListenServerKind,

    /// Supply extra commands to run by passing, for example, `+somecmd arg1 arg2 arg3`.
    ///
    /// Each `+` starts a new command, so you can run multiple commands at startup if
    /// desired.
    commands: Vec<String>,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
enum ListenServerKind {
    /// In the client's world.
    SingleThreaded,
    /// In a world of its own, on a thread of its own.
    MultiThreaded,
}

impl Default for ListenServerKind {
    fn default() -> Self {
        // There are no threads on the web.
        if cfg!(target_family = "wasm") { Self::SingleThreaded } else { Self::MultiThreaded }
    }
}

const DEFAULT_EXPOSURE: Exposure = Exposure { ev100: 8.6 };

fn cmd_exposure(
    In((_, val)): In<(Entity, CvarValue)>,
    mut exposures: Query<(&mut Exposure, Has<Template>)>,
) {
    let new_exposure = match val.as_str() {
        "indoor" => Exposure::INDOOR,
        "blender" => Exposure::BLENDER,
        "sunlight" => Exposure::SUNLIGHT,
        "overcast" => Exposure::OVERCAST,
        "default" => DEFAULT_EXPOSURE,
        _ => match val.read() {
            Ok(exposure) => Exposure { ev100: exposure },
            Err(_) => {
                // TODO: Error handling
                return;
            }
        },
    };

    for (mut exposure, _) in &mut exposures {
        *exposure = new_exposure;
    }
}

fn cmd_saturation(
    In((_, saturation)): In<(Entity, CvarValue)>,
    mut gradings: Query<(&mut ColorGrading, Has<Template>)>,
) {
    let saturation: f32 = match saturation.read() {
        Ok(saturation) => saturation,
        Err(_) => {
            // TODO: Error handling
            return;
        }
    };

    for (mut grading, _) in &mut gradings {
        grading.highlights.saturation = saturation;
        grading.midtones.saturation = saturation;
        grading.shadows.saturation = saturation;
    }
}

fn cmd_postsaturation(
    In((_, saturation)): In<(Entity, CvarValue)>,
    mut gradings: Query<(&mut ColorGrading, Has<Template>)>,
) {
    let saturation: f32 = match saturation.read() {
        Ok(saturation) => saturation,
        Err(_) => {
            // TODO: Error handling
            return;
        }
    };

    for (mut grading, _) in &mut gradings {
        grading.global.post_saturation = saturation;
    }
}

fn cmd_gamma(
    In((_, gamma)): In<(Entity, CvarValue)>,
    mut gradings: Query<(&mut ColorGrading, Has<Template>)>,
) {
    let gamma: f32 = match gamma.read() {
        Ok(gamma) => gamma,
        Err(_) => {
            // TODO: Error handling
            return;
        }
    };

    for (mut grading, _) in &mut gradings {
        grading.highlights.gamma = gamma;
        grading.midtones.gamma = gamma;
        grading.shadows.gamma = gamma;
    }
}

fn cmd_tonemapping(
    In((_, new_tonemapping)): In<(Entity, CvarValue)>,
    mut tonemapping: Query<&mut Tonemapping>,
) {
    let new_tonemapping = match &*new_tonemapping.as_str().to_lowercase() {
        "tmmf" => Tonemapping::TonyMcMapface,
        "agx" => Tonemapping::AgX,
        "aces" => Tonemapping::AcesFitted,
        "blender" => Tonemapping::BlenderFilmic,
        "sbdt" => Tonemapping::SomewhatBoringDisplayTransform,
        // TODO: Should we rename the setting to "linear" to match Bevy?
        "none" => Tonemapping::Linear,
        _ => {
            // TODO: Error handling
            return;
        }
    };

    for mut tonemapping in &mut tonemapping {
        *tonemapping = new_tonemapping;
    }
}

fn cmd_gametitle(
    In((_, new_name)): In<(Entity, CvarValue)>,
    mut window: Query<&mut Window, With<PrimaryWindow>>,
) {
    if let Ok(mut window) = window.single_mut() {
        window.title = new_name.to_string();
    }
}

fn startup(mut commands: Commands, mut game_settings: ResMut<SeismonGameSettings>) {
    let quake_camera_bundle =
        (Hdr, Tonemapping::TonyMcMapface, Exposure::BLENDER, Bloom::default());

    let world_camera_bundle =
        (default_world_camera(), SpatialListener3D, quake_camera_bundle.clone());
    let overlay_camera_bundle = (default_overlay_camera(), quake_camera_bundle);

    // main game camera
    let world_camera_template = commands.spawn(world_camera_bundle).id();
    // overlay camera for viewmodel/HUD
    let overlay_camera_template = commands.spawn(overlay_camera_bundle).id();

    game_settings.camera_templates.world = Some(world_camera_template);
    game_settings.camera_templates.overlay = Some(overlay_camera_template);
}

/// Parses the `+cmd args...` command-line arguments, to be run by `stuffcmds`.
fn stuff_cmds(args: &[String]) -> Vec<Cmd<'static>> {
    let mut out = Vec::new();
    let mut args = args.iter();
    let mut next = args.next();
    while let Some(cur) = next {
        if let Some(rest) = cur.strip_prefix("+") {
            let mut cmd = rest.to_string();
            loop {
                next = args.next();

                if let Some(arg) = next {
                    if arg.starts_with("+") {
                        break;
                    }

                    cmd.push(' ');
                    cmd.push_str(arg);
                } else {
                    break;
                }
            }

            match Cmd::parse(&cmd) {
                Ok(parsed) => out.push(parsed.into_owned()),
                Err(e) => warn!("Couldn't parse cmd {:?}: {}", cmd, e),
            }
        } else {
            warn!("Arg without command: {}", cur);
            next = args.next();
        }
    }

    out
}

/// Registers the binary's own client commands, and queues the startup config.
fn configure_client(client: &mut EntityWorldMut, stuff_cmds: Vec<Cmd<'static>>) {
    client
        .insert(StuffCmds(stuff_cmds))
        .cvar_on_set("cl_title", "Quake", cmd_gametitle, "Set the title of the window")
        .cvar_on_set(
            "r_exposure",
            "default",
            cmd_exposure,
            "Set the physically-based exposure of the screen: indoor, sunlight, overcast, \
             blender, or a specific ev100 value",
        )
        .cvar_on_set("gamma", "1", cmd_gamma, "Adjust the gamma of the screen")
        .cvar_on_set(
            "r_saturation",
            "1",
            cmd_saturation,
            "Adjust the color saturation of the screen",
        )
        .cvar_on_set(
            "r_postsaturation",
            "1",
            cmd_postsaturation,
            "Adjust the color saturation of the screen (applied after tonemapping)",
        )
        .cvar_on_set(
            "r_tonemapping",
            "sbdt",
            cmd_tonemapping,
            "Set the tonemapping type - Tony McMapFace (tmmf), AgX, ACES, Blender Filmic \
             (blender), Somewhat Boring Display Transform (sbdt), or none",
        );

    if let Some(mut pending) = client.get_mut::<PendingCommands>() {
        pending.push_back(Cmd::parse("exec quake.rc").unwrap().into_owned());
    }
}

/// Set when relaunching after installing LibreQuake, to avoid relaunching forever if the install
/// somehow didn't produce an `id1` that we can find.
#[cfg(all(not(target_family = "wasm"), feature = "lq-auto-download"))]
const RELAUNCH_GUARD: &str = "SEISMON_LQ_INSTALLED";

/// The per-user directory that game data can be put in, and that LibreQuake is installed into.
#[cfg(all(not(target_family = "wasm"), feature = "lq-auto-download"))]
fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "eira-fransham", "seismon")
        .map(|dirs| dirs.data_dir().to_owned())
}

/// Finds the directory containing `id1`: `--base-dir` if given, otherwise the current directory
/// or else the per-user data directory. If neither contains `id1`, offers to install LibreQuake
/// into the data directory. `Err` means that the process should exit with the given code.
fn find_base_dir(opt: &Opt) -> Result<PathBuf, ExitCode> {
    if let Some(base_dir) = &opt.base_dir {
        return Ok(base_dir.clone());
    }

    let cwd = default_base_dir();
    if cwd.join("id1").is_dir() {
        return Ok(cwd);
    }

    #[cfg(all(not(target_family = "wasm"), feature = "lq-auto-download"))]
    if let Some(data_dir) = data_dir() {
        if data_dir.join("id1").is_dir() {
            return Ok(data_dir);
        }

        if std::env::var_os(RELAUNCH_GUARD).is_some() {
            eprintln!(
                "error: LibreQuake was installed, but {} doesn't exist",
                data_dir.join("id1").display()
            );
            return Err(ExitCode::FAILURE);
        }

        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            eprintln!("error: couldn't create {}: {e}", data_dir.display());
            return Err(ExitCode::FAILURE);
        }

        return Err(match seismon_lq_downloader::run(data_dir) {
            seismon_lq_downloader::DownloadOutcome::Installed => relaunch(),
            seismon_lq_downloader::DownloadOutcome::Quit => ExitCode::SUCCESS,
        });
    }

    // `check_game_dirs` reports the missing `id1`.
    Ok(cwd)
}

/// Runs this binary again with the same arguments. A window can't be created after the
/// downloader's has been closed, as only one event loop can ever be created per process.
#[cfg(all(not(target_family = "wasm"), feature = "lq-auto-download"))]
fn relaunch() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("error: couldn't find the path of the seismon executable: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut command = std::process::Command::new(&exe);
    command.args(std::env::args_os().skip(1)).env(RELAUNCH_GUARD, "1");

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;

        // Only returns on failure.
        let e = command.exec();
        eprintln!("error: couldn't relaunch {}: {e}", exe.display());
        ExitCode::FAILURE
    }

    #[cfg(not(unix))]
    match command.status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("error: couldn't relaunch {}: {e}", exe.display());
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let opt = Opt::parse();

    let base_dir = match find_base_dir(&opt) {
        Ok(base_dir) => base_dir,
        Err(code) => return code,
    };
    if let Err(e) = check_game_dirs(&base_dir, opt.game.as_deref()) {
        // Logging isn't set up until the app is built, so print directly.
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }

    let mut app = App::new();
    let default_plugins = DefaultPlugins
        .set(WindowPlugin {
            primary_window: Some(bevy::window::Window {
                title: "Seismon".into(),
                name: Some("seismon-engine".into()),
                resolution: (1366, 768).into(),
                present_mode: PresentMode::AutoVsync,
                // Tells wasm not to override default event handling, like F5, Ctrl+R etc.
                prevent_default_event_handling: false,
                ..default()
            }),
            ..default()
        })
        .set(ImagePlugin::default().with_default_sampler(ImageSamplerDescriptor {
            mag_filter: ImageFilterMode::Nearest,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            ..default()
        }));

    let default_plugins =
        default_plugins.disable::<AudioPlugin>().add_group(bevy_seedling::SeedlingPlugins);

    let games = [Some("id1"), opt.game.as_deref()].into_iter().flatten().map(|game| {
        let dir = base_dir.join(game);

        dir.canonicalize().unwrap_or(dir)
    });
    let games = games.collect::<Vec<_>>();

    let listen_server = SeismonListenServerPlugin {
        mode: match opt.listen_server_mode {
            ListenServerKind::SingleThreaded => ListenServerMode::SameWorld,
            ListenServerKind::MultiThreaded => {
                let games = games.clone();
                let asset_sources: Arc<dyn Fn(&mut App) + Send + Sync> =
                    Arc::new(move |server: &mut App| {
                        server.add_plugins(PakfilePlugin::from_paths(games.iter().cloned()));
                    });
                ListenServerMode::Thread { asset_sources }
            }
        },
    };

    let stuff = stuff_cmds(&opt.commands);

    app
        // TODO: Respect game dir.
        // TODO: Use `BEVY_ASSET_ROOT`
        .add_plugins(PakfilePlugin::from_paths(games))
        .add_plugins(default_plugins)
        .insert_resource(AudioContextConfig(FirewheelConfig {
            // `bevy_seedling` updates the offset of every spatial emitter every frame that the
            // listener moves, so each live sound sends an event per frame. Maps with many static
            // ambient sounds (e.g. Arcane Dimensions' torches and `ambient_*` entities) easily
            // exceed the defaults, especially when several frames land in one audio block.
            immediate_event_capacity: 4096,
            event_queue_capacity: 512,
            // Keep `bevy_seedling`'s defaults for everything else (e.g. its larger
            // `channel_capacity`).
            ..AudioContextConfig::default().0
        }))
        // TODO: These shouldn't be here, we should have `SeismonCorePlugin`
        .add_plugins(MdlPlugin::default())
        .add_plugins(SprPlugin::default())
        .add_plugins(SeismonClientPlugin {
            base_dir: Some(base_dir),
            game: opt.game.clone(),
            main_menu: menu::build_main_menu,
            configure_client: Box::new(move |client| configure_client(client, stuff.clone())),
            local_client_replicated_cvars_whitelist: &[
                // Arcane Dimensions' cutscene camera accesses these from the server.
                "viewsize",
                "crosshair",
                // QBJ3 accesses `cl_upspeed` to handle swimming upwards, and `hudstyle` to
                // control whether the custom HUD is used.
                "cl_upspeed",
                "hudstyle",
            ],
        })
        .add_plugins(listen_server)
        .add_systems(Startup, startup);

    #[cfg(feature = "screen-record")]
    app.add_plugins(bevy_dev_tools::EasyScreenRecordPlugin {
        toggle: bevy::input::keyboard::KeyCode::F12,
        ..default()
    });

    #[cfg(feature = "dev-tools")]
    app.add_plugins(dev::DevtoolsPlugins);

    app.run();

    0.into()
}
