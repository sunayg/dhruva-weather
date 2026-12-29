// SPDX-License-Identifier: GPL-3.0-or-later

//! The model list: data in `catalogue.toml`, read at build time.

use serde::Deserialize;

/// Where a model comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Server {
    /// NOAA NOMADS, `nomads.ncep.noaa.gov`.
    Nomads,
    /// The community server `grib.bosun.io`.
    Bosun,
}

impl Server {
    /// The host name, as listed in the manifest.
    pub fn host(self) -> &'static str {
        match self {
            Server::Nomads => "nomads.ncep.noaa.gov",
            Server::Bosun => "grib.bosun.io",
        }
    }
}

/// Which part of the model picker a model sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Wind,
    Currents,
}

/// Size limits the server enforces.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct AreaLimits {
    /// Largest area in square degrees for a request of 72 hours or more.
    pub max_sq_deg_72h: Option<f64>,
    /// Largest area × (hours + 1), in square degrees × hours (ECMWF 0.1° and SMOC).
    pub max_sq_deg_hours: Option<f64>,
}

/// One model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Model {
    /// The name on the server (`ecmwf0p25`); `gfs` for NOMADS.
    pub id: String,
    pub server: Server,
    pub title: String,
    /// The name the panel and messages use ("ECMWF"), at most 12 characters.
    #[serde(default)]
    pub short: String,
    /// One line for the model list.
    #[serde(default)]
    pub about: String,
    /// The line under the name in the model list, in a sailor's words.
    #[serde(default)]
    pub plain: String,
    pub resolution_deg: f64,
    pub max_hours: u32,
    pub steps_h: Vec<u32>,
    /// GRIB fields per step that a community-server model sends.
    pub fields: u32,
    #[serde(default)]
    pub area_limits: AreaLimits,
    /// What to show next to the model: provider, licence and "via grib.bosun.io".
    pub licence_text: String,
    pub group: Group,
    /// True for models from a community server ("best effort").
    pub community: bool,
}

#[derive(Deserialize)]
struct File {
    model: Vec<Model>,
}

/// The list of models, in picker order.
#[derive(Clone, Debug)]
pub struct Catalogue {
    models: Vec<Model>,
}

const BUILTIN: &str = include_str!("../catalogue.toml");

impl Catalogue {
    /// The list built into the plugin.
    pub fn builtin() -> Catalogue {
        Catalogue::parse(BUILTIN).expect("catalogue.toml is valid")
    }

    /// Reads a catalogue from TOML text.
    pub fn parse(text: &str) -> Result<Catalogue, String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        Ok(Catalogue { models: file.model })
    }

    /// All models, in picker order.
    pub fn models(&self) -> &[Model] {
        &self.models
    }

    /// One model by id.
    pub fn get(&self, id: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.id == id)
    }
}
