use hashbrown::HashMap;
use serde::Serialize;

/// Client-side debug tracing.

#[derive(Serialize)]
pub struct TraceEntity {
    pub msg_origins: [[f32; 3]; 2],
    pub msg_angles_deg: [[f32; 3]; 2],
    pub origin: [f32; 3],
}

#[derive(Serialize)]
pub struct TraceFrame {
    pub msg_times_ms: [i64; 2],
    pub time_ms: i64,
    pub lerp_factor: Option<f32>,
    pub entities: HashMap<u32, TraceEntity>,
}
