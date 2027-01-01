// SPDX-License-Identifier: GPL-3.0-or-later
//! The weather plugin: downloads forecasts or opens GRIB files and gives the
//! engine its wind, pressure, wave and rain fields.
//!
//! Offers and settings build on the host too, so they have native tests. The
//! plugin itself (the guest exports) only builds for the component target.

pub mod area;
pub mod ask;
pub mod chart;
pub mod datasets;
pub mod download;
pub mod grids;
pub mod offers;
pub mod panel;
pub mod publish;
pub mod settings;
pub mod store;
pub mod view;

#[cfg(test)]
mod testing;

/// A small GRIB encoder from the reader's tests, for building step files.
#[cfg(test)]
#[path = "../../grib/tests/common/mod.rs"]
mod grib_common;

#[cfg(target_arch = "wasm32")]
mod plugin;
