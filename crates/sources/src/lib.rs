// SPDX-License-Identifier: GPL-3.0-or-later

//! Forecast sources, request plans and size estimates for the Dhruva weather plugin.
//!
//! Nothing here touches the network: the plugin makes the requests, this crate says
//! which ones, how big they are and whether the replies are usable.

mod catalogue;
mod plan;
mod reply;
mod size;

pub use catalogue::{AreaLimits, Catalogue, Group, Model, Quantity, Server};
pub use plan::{Area, Fetch, ParamSet, PlanError, Request, RunInfo, nomads_cycle, plan};
pub use reply::{ReplyError, check_reply, is_web_page, latest_run};
pub use size::{Decoded, decoded_size, estimate_bytes};
