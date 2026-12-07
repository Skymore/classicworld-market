//! The website grind tracker's reading session: the status bar's level and EXP
//! percentage each frame. (The minimap reader's catalog holds market maps, not
//! hunting grounds, so the map is not read from the screen.)

use serde::Serialize;

use super::status::{read_status, status_version, StatusCache, StatusRead};
use super::Rgba;

#[derive(Default)]
pub struct GrindSession {
    status: StatusCache,
}

#[derive(Debug, Serialize)]
pub struct GrindStep {
    pub status: Option<StatusRead>,
    pub templates: &'static str,
}

impl GrindSession {
    pub fn push(&mut self, frame: &Rgba, _ts_ms: f64) -> GrindStep {
        GrindStep {
            status: read_status(frame, &mut self.status),
            templates: status_version(),
        }
    }
}
