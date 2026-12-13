/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::Rect;
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasFallbackReason {
    PixelReadback,
    Filter,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanvasFallback {
    pub command_index: usize,
    pub reason: CanvasFallbackReason,
    pub bounds: Rect,
    pub area_px: u64,
    pub resource: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanvasDiagnostics {
    pub schema: &'static str,
    pub version: u32,
    pub vector_operation_count: usize,
    pub rasterized_area_px: u64,
    pub fallbacks: Vec<CanvasFallback>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CanvasResource {
    pub resource: String,
    pub png: Vec<u8>,
}
