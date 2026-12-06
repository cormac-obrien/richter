use bevy::{
    ecs::{
        change_detection::DetectChangesMut as _,
        entity::Entity,
        system::{In, ResMut},
        world::EntityWorldMut,
    },
    log::error,
};

use bevy_mod_commands::{Cvar, CvarAccessors, CvarValue, RegisterCmdExt};
use bevy_mod_mdl::MdlInterpolation;

/// Turns MDL frame interpolation on or off.
fn cmd_lerpmodels(
    In((_, value)): In<(Entity, CvarValue)>,
    interp: Option<ResMut<MdlInterpolation>>,
) {
    let enabled = match value.read::<f32>() {
        Ok(value) => value != 0.,
        Err(e) => {
            error!("Invalid r_lerpmodels: {e}");
            return;
        }
    };

    if let Some(mut interp) = interp {
        let new = MdlInterpolation { enabled, ..*interp };
        interp.set_if_neq(new);
    }
}

/// Special-cased for `hudstyle`, instead of using an alias. Aliases can have arbitrary
/// numbers of args, but we specifically want a cvar alias that can be picked up by the
/// local client cvar replication system so QBJ3 can read/write `hudstyle` from the server.
const CL_HUD_ACCESSORS: CvarAccessors = CvarAccessors {
    get: |registry| registry.cvar_value("cl_hud"),
    set: |registry, value| {
        registry.set_cvar_raw("cl_hud", value)?;
        Ok(())
    },
};

pub fn register_cvars(client: &mut EntityWorldMut) {
    client.cvar(
        "cl_anglespeedkey",
        "1.5",
        "sets the speed that the direction keys change the view angle",
    );
    client.cvar(
        "cl_backspeed",
        Cvar::new("400").archive(),
        "the base speed you move when pressing +back",
    );
    client.cvar(
        "cl_bob",
        "0.02",
        "Controls how much your weapon and view bobs moves when you walk",
    );
    client.cvar("cl_bobcycle", "0.6", "the frequency at which the viewmodel bobs");
    client.cvar("cl_bobup", "0.5", "adjusts how much your viewmodel & weapon bobs up when running");
    client.cvar(
        "_cl_color",
        Cvar::new("0").archive(),
        "the client's colors, as set by the color command - use cl_color instead",
    );
    client.cvar("cl_crossx", "0", "the x offset of the crosshair");
    client.cvar("cl_crossy", "0", "the y offset of the crosshair");
    client.cvar(
        "cl_forwardspeed",
        Cvar::new("400").archive(),
        "the base speed you move when pressing +forward",
    );
    client.cvar("cl_movespeedkey", "2.0", "the speed multiplier when pressing the run key");
    client.cvar(
        "_cl_name",
        Cvar::new("player").archive(),
        "the player's name - use the name command instead",
    );
    client.cvar("cl_nolerp", "0", "disables/enables location/angle interpolation");
    client.cvar(
        "cl_pitchspeed",
        "150",
        "sets the speed of your look when looking up or down with mouse or keyboard",
    );
    client.cvar(
        "cl_rollangle",
        "2.0",
        "the angle that the camera tilts to when the player moves to a side",
    );
    client.cvar("cl_rollspeed", "200", "the speed threshold at which the camera starts to tilt");
    client.cvar("cl_drawhud", "1", "whether to draw the HUD");
    client.cvar("cl_shownet", "0", "toggle the display of current net status");
    client.cvar("cl_sidespeed", "400", "the base speed you move when pressing +left and +right");
    client.cvar("viewsize", "100", "set display size (ignored, but can be used to hide the hud)");
    client.cvar("cl_upspeed", "200", "the base speed you move when pressing +moveup and +movedown");
    // TODO: How is this different from `cl_anglespeedkey`?
    client.cvar(
        "cl_yawspeed",
        "140",
        "sets the speed that the direction keys change the view angle",
    );

    client
        .cvar(
            "cl_hud",
            "3",
            "0: no hud, 1: transparent hud, 2: standard hud, 3: standard hud with ammo",
        )
        .cvar("hudstyle", Cvar::computed(CL_HUD_ACCESSORS), "alias of cl_hud");

    client.cvar("fov", "90", "sets the camera's field of view angle (in degrees)");
    // TODO: What is the difference between this and `cl_skipCrosshair`?
    client.cvar("crosshair", "1", "whether to draw the crosshair");
    // TODO: These are shown in the options menu but not yet used.
    client.cvar("volume", Cvar::new("0.7").archive(), "the sound effect volume");
    client.cvar("bgmvolume", Cvar::new("1").archive(), "the music volume");
    client.cvar(
        "lookspring",
        Cvar::new("0").archive(),
        "whether the view recenters when releasing mlook",
    );
    client.cvar("lookstrafe", Cvar::new("0").archive(), "whether mlook makes the mouse strafe");
    client.cvar(
        "m_pitch",
        Cvar::new("0.022").archive(),
        "sets the mouse vertical sensitivity multiplier",
    );
    client.cvar(
        "m_yaw",
        Cvar::new("0.022").archive(),
        "sets the mouse horizontal sensitivity multiplier",
    );
    client.cvar("sensitivity", Cvar::new("3").archive(), "sets the mouse sensitivity");
    client.cvar(
        "gl_cshiftpercent",
        "100",
        "scales the strength of screen color shifts (damage, powerups, liquids etc), in percent",
    );
    client.cvar(
        "r_skyfog",
        Cvar::new("0.5").archive(),
        "how much of the fog colour to blend into the sky, from 0 to 1",
    );
    client.cvar(
        "r_lightgrids",
        Cvar::new("1").archive(),
        "whether models are lit by the map's light grid, if it has one (0: flat light, 1: on)",
    );
    client.cvar(
        "r_shadows",
        Cvar::new("2").archive(),
        "the kind of shadows models cast (0: none, 1: soft blobs under their feet, 2: soft \
         shadows cast away from the light, or blobs on maps without a light grid)",
    );
    client.cvar(
        "r_shadowalpha",
        Cvar::new("0.8").archive(),
        "how dark model shadows are at their centre, from 0 to 1",
    );
    client.cvar_on_set(
        "r_lerpmodels",
        Cvar::new("1").archive(),
        cmd_lerpmodels,
        "whether to smoothly interpolate between model animation frames (0: off, 1: on)",
    );
    client.cvar("v_idlescale", "0", "Toggles whether the the view remains idle");
    client.cvar("v_ipitch_cycle", "1", "");
    client.cvar("v_ipitch_level", "0.3", "");
    client.cvar("v_iroll_cycle", "0.5", "");
    client.cvar("v_iroll_level", "0.1", "");
    client.cvar("v_iyaw_cycle", "2", "");
    client.cvar("v_iyaw_level", "0.3", "");
    client.cvar(
        "v_kickpitch",
        "0.6",
        "sets the vertical distance the camera moves when the player takes damage",
    );
    client.cvar(
        "v_kickroll",
        "0.6",
        "sets the amount player view roll changes when player takes damage",
    );
    client.cvar(
        "v_kicktime",
        "0.5",
        "sets the duration that the pitch and roll are adjusted when player takes damage",
    );
    client.cvar("con_scrollback", "1024", "the number of lines of console output to keep");
    client.cvar("con_showfps", "0", "if 1, show the frames per second in the top-right corner");
    client.cvar("scr_centertime", "2", "sets the duration that center text remains on the screen");
    client.cvar(
        "vid_scalefactor",
        "1",
        "the number of physical pixels per logical pixel on the current monitor (set by the engine)",
    );
    client.cvar(
        "scr_logical_sbarscale",
        Cvar::new(crate::client::ui::UI_SCALE.to_string()).archive(),
        "the scale of the status bar, in logical pixels per Quake pixel",
    );
    client.cvar(
        "scr_sbarscale",
        Cvar::computed(crate::client::ui::SBAR_SCALE_ACCESSORS),
        "the scale of the status bar, in physical pixels per Quake pixel (as in QuakeSpasm). \
         Setting it sets scr_logical_sbarscale for the current monitor",
    );
    client.cvar(
        "scr_sbaralpha",
        Cvar::new("1").archive(),
        "the opacity of the status bar's background",
    );
}
