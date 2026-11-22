//! Checks `light_point` (CSQC's `getlight`) against id1's `start.bsp`. Needs the Quake data (see
//! [`common::quake_dir`]), so it's ignored by default.

#[allow(dead_code)]
mod common;

use bevy::prelude::*;
use bevy_trenchbroom::bsp::Bsp;
use common::{MAX_LOAD_FRAMES, build_app, quake_dir};
use seismon::client::light::light_point;

#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn start_map_is_lit_at_the_player_start() {
    let mut app = build_app(quake_dir());
    let handle: Handle<Bsp> = app.world().resource::<AssetServer>().load("maps/start.bsp");
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "start.bsp didn't load");
        app.update();
        if app.world().resource::<Assets<Bsp>>().contains(&handle) {
            break;
        }
    }
    let bsp = &app.world().resource::<Assets<Bsp>>().get(&handle).unwrap().data;
    assert!(bsp.lighting.is_some(), "start.bsp has no lighting data");

    // `info_player_start` in `start.bsp`.
    let start = Vec3::new(544., 288., 32.);
    let light = light_point(bsp, start, |_| 1.);
    assert!(light.x > 0., "{light}");
    // id1's maps are grayscale.
    assert_eq!(light.x, light.y);
    assert_eq!(light.y, light.z);

    // Lightstyles scale the light.
    let dark = light_point(bsp, start, |_| 0.);
    assert_eq!(dark, Vec3::ZERO);
}
