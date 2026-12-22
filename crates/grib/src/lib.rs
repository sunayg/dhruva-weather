// SPDX-License-Identifier: GPL-3.0-or-later

//! GRIB1 and GRIB2 reader for the Dhruva weather plugin.
//!
//! The reader never panics on any input: every offset and length is checked,
//! and a bad message is reported as a [`MsgError`] while the others still load.

mod error;
pub mod grib2;
mod params;
mod scan;

pub use error::MsgError;
pub use grib2::sections::{DrsDef, Grib2Meta, GridDef, Level, ProductDef, decode_grib2_meta};
pub use grib2::unpack::unpack;
pub use params::{Quantity, quantity};
pub use scan::{RawMessage, scan};
