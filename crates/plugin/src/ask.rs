// SPDX-License-Identifier: GPL-3.0-or-later
//! What to offer when another plugin asks for a forecast.
//!
//! Worked out from the catalogue alone: no network, nothing of the panel is
//! read or changed. Each offer is a download the panel could start itself,
//! with the panel's length, step and size estimate.

use crate::datasets::DatasetIndex;
use crate::download::{self, GFS_MODEL};
use crate::grids::MAX_FIELD_BYTES;
use crate::offers;
use crate::panel::{self, WIND_ORDER};
use dhruva_plugin_sdk::dhruva::plugin::fields::FieldQuantity as Asked;
use dhruva_plugin_sdk::dhruva::plugin::forecasts::{Offer, Want};
use sources::{Area, Model, ParamSet, Quantity, Server, decoded_size, estimate_bytes};
use std::collections::BTreeSet;

/// The most offers the engine takes in one answer.
const MAX_OFFERS: usize = 8;

const HOUR_MS: i64 = 3_600_000;
/// What the field store takes from one plugin on Android, in bytes: half of
/// its 128 MiB (Linux takes twice this). A plugin cannot read its budget.
const FIELD_BUDGET: u64 = 64 << 20;

/// What one of the quantities asked for is to us.
struct Asking {
    /// What a model must give for it; `None` for what is never shown.
    gives: Option<Quantity>,
    /// For "no …" in `about`.
    word: &'static str,
}

fn asking(q: Asked) -> Asking {
    let (gives, word) = match q {
        Asked::WindMps => (Some(Quantity::Wind), "wind"),
        Asked::GustMps => (Some(Quantity::Gust), "gusts"),
        Asked::PressureMslPa => (Some(Quantity::Pressure), "pressure"),
        Asked::CurrentMps => (Some(Quantity::Current), "currents"),
        Asked::WaveHeightM | Asked::WaveDirMeanFromDeg | Asked::WavePeriodMeanS => {
            (Some(Quantity::Waves), "waves")
        }
        Asked::RainRateKgM2S => (Some(Quantity::Rain), "rain"),
        Asked::WaveDirPeakFromDeg | Asked::WavePeriodPeakS => (None, "wave peaks"),
        Asked::WindWaveHeightM | Asked::WindWaveDirFromDeg | Asked::WindWavePeriodS => {
            (None, "wind waves")
        }
        Asked::SwellHeightM | Asked::SwellDirFromDeg | Asked::SwellPeriodS => (None, "swell"),
        Asked::AirTemperatureK => (None, "air temperature"),
        Asked::SeaTemperatureK => (None, "sea temperature"),
        Asked::CapeJKg => (None, "storm energy"),
        Asked::CloudCoverPct => (None, "cloud"),
    };
    Asking { gives, word }
}

/// One model's offer, before they are put in order.
struct Candidate {
    model: &'static Model,
    days: u32,
    fit: Fit,
    ends_ms: i64,
    /// The words for what is wanted and not given.
    missing: Vec<&'static str>,
    /// How much of what is wanted it gives.
    has: usize,
    wind: bool,
}

/// What one length of a model is downloaded with.
#[derive(Clone, Copy)]
struct Fit {
    step_h: u32,
    params: ParamSet,
    /// The size of the download.
    size_bytes: u64,
}

/// What NOAA is asked for besides the wind, when all of it is too big: only
/// what is wanted.
fn wanted_params(want: &Want) -> ParamSet {
    let wants = |g| want.quantities.iter().any(|q| asking(*q).gives == Some(g));
    ParamSet {
        gust: wants(Quantity::Gust),
        pressure: wants(Quantity::Pressure),
        waves: wants(Quantity::Waves),
        rain: wants(Quantity::Rain),
    }
}

/// How `days` of a model over `area` can be downloaded and then used: the
/// panel's step and parameters; else, from NOAA, only what is wanted; else
/// that at a coarser step. `None`: the planner refuses it, or it is too big
/// to open or for the `room` in the field store.
fn fit(
    model: &Model,
    area: Area,
    days: u32,
    now_ms: i64,
    wanted: ParamSet,
    room: u64,
) -> Option<Fit> {
    let usual = panel::step_of(model);
    let mut tries = vec![(usual, ParamSet::default())];
    // A community server sends all of every step whatever is asked.
    if model.server == Server::Nomads {
        tries.push((usual, wanted));
        let coarser = model.steps_h.iter().filter(|s| **s > usual);
        tries.extend(coarser.map(|s| (*s, wanted)));
    }
    tries.into_iter().find_map(|(step_h, params)| {
        let req = download::make_request(model, area, days, step_h, params);
        if download::plan_refusal(&req, now_ms).is_some() || download::too_big(&req, now_ms) {
            return None;
        }
        let decoded = decoded_size(&req, download::catalogue());
        (decoded.total <= room && decoded.largest_field <= MAX_FIELD_BYTES).then(|| Fit {
            step_h,
            params,
            size_bytes: estimate_bytes(&req, download::catalogue()),
        })
    })
}

/// The bytes the field store holds of what is on the chart: those fields are
/// never dropped to make room for a new forecast.
pub fn held_bytes(
    saved: &[DatasetIndex],
    source: Option<&str>,
    on_chart: &BTreeSet<String>,
) -> u64 {
    saved
        .iter()
        .filter(|d| Some(d.source.as_str()) == source && on_chart.contains(&d.id))
        .flat_map(|d| &d.fields)
        .map(|f| {
            let parts: u64 = if f.quantity.is_vector() { 2 } else { 1 };
            4 * parts * u64::from(f.columns) * u64::from(f.rows) * u64::from(f.steps)
        })
        .sum()
}

/// The shortest length the panel offers that reaches `to_ms`, else the
/// longest that can be downloaded for this area.
fn candidate(
    model: &'static Model,
    area: Area,
    want: &Want,
    now_ms: i64,
    room: u64,
) -> Option<Candidate> {
    let wanted = wanted_params(want);
    let run_ms = model.expected_run_ms(now_ms);
    let mut best = None;
    for days in panel::day_options(model) {
        let Some(fit) = fit(model, area, days, now_ms, wanted, room) else {
            continue;
        };
        let ends_ms = run_ms.saturating_add(i64::from(days) * 24 * HOUR_MS);
        best = Some((days, fit, ends_ms));
        if ends_ms >= want.to_ms {
            break;
        }
    }
    let (days, fit, ends_ms) = best?;
    // One that ends before the trip starts is no use.
    if ends_ms <= want.from_ms {
        return None;
    }
    let mut missing: Vec<&'static str> = Vec::new();
    let (mut has, mut wind) = (0, false);
    for a in want.quantities.iter().map(|q| asking(*q)) {
        match a.gives.filter(|g| model.gives.contains(g)) {
            Some(g) => {
                has += 1;
                wind |= g == Quantity::Wind;
            }
            None if !missing.contains(&a.word) => missing.push(a.word),
            None => {}
        }
    }
    Some(Candidate {
        model,
        days,
        fit,
        ends_ms,
        missing,
        has,
        wind,
    })
}

fn offer(c: &Candidate, area: Area) -> Offer {
    let days = if c.days == 1 { "day" } else { "days" };
    // The words of the panel's model list.
    let detail = (c.model.resolution_deg * 60.0).round();
    let mut about = format!("{detail} nm detail, every {} h", c.fit.step_h);
    for word in &c.missing {
        about.push_str(&format!(", no {word}"));
    }
    Offer {
        title: format!("{} {} {days}", c.model.short, c.days),
        about: about.chars().take(120).collect(),
        ends_ms: c.ends_ms,
        size_bytes: c.fit.size_bytes,
        job: offers::JOB_DOWNLOAD.to_string(),
        // Confirmed: the asker shows the size, and the press is the yes.
        args: panel::download_args(
            c.model,
            Some(area),
            c.days,
            c.fit.step_h,
            c.fit.params,
            true,
        ),
    }
}

/// What `want` can be answered with, best first. Empty: nothing.
///
/// `last_model` is the model of the last download; `held` the bytes of the
/// fields on the chart now ([`held_bytes`]).
pub fn offers(
    want: &Want,
    now_ms: i64,
    last_model: Option<&str>,
    network: bool,
    held: u64,
) -> Vec<Offer> {
    if !network || want.to_ms <= now_ms {
        return Vec::new();
    }
    let area = Area {
        south: want.area.south_deg,
        north: want.area.north_deg,
        west: want.area.west_deg,
        east: want.area.east_deg,
    };
    let room = FIELD_BUDGET.saturating_sub(held);
    let mut found: Vec<Candidate> = download::catalogue()
        .models()
        .iter()
        .filter_map(|m| candidate(m, area, want, now_ms, room))
        .filter(|c| c.has > 0)
        .collect();

    // Those with all that is wanted; else those with the wind, if that is
    // wanted; else those with the most.
    let wind_wanted = want.quantities.contains(&Asked::WindMps);
    if found.iter().any(|c| c.missing.is_empty()) {
        found.retain(|c| c.missing.is_empty());
    } else if wind_wanted {
        found.retain(|c| c.wind);
    } else {
        let most = found.iter().map(|c| c.has).max().unwrap_or(0);
        found.retain(|c| c.has == most);
    }

    // The last used, GFS, then the others in the panel's order.
    let rank = |m: &Model| {
        if Some(m.id.as_str()) == last_model {
            0
        } else if m.id == GFS_MODEL {
            1
        } else {
            let place = WIND_ORDER.iter().position(|id| *id == m.id);
            2 + place.unwrap_or(WIND_ORDER.len())
        }
    };
    // A stable sort: currents models stay in the catalogue's order.
    found.sort_by_key(|c| {
        let early = c.ends_ms < want.to_ms;
        let end = if early { -c.ends_ms } else { 0 };
        (early, end, c.missing.len(), rank(c.model))
    });
    found
        .iter()
        .take(MAX_OFFERS)
        .map(|c| offer(c, area))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::{DownloadArgs, parse_args};
    use dhruva_plugin_sdk::dhruva::plugin::fields::Bbox;
    use dhruva_plugin_sdk::prelude::Value;

    const H: i64 = 3_600_000;
    const D: i64 = 24 * H;
    /// 2027-01-01 12:00 UTC.
    const NOW: i64 = 1_798_761_600_000 + 12 * H;
    /// 2027-01-01 00:00 UTC.
    const MIDNIGHT: i64 = NOW - 12 * H;

    const WIND: Asked = Asked::WindMps;
    const WAVES: Asked = Asked::WaveHeightM;
    const CURRENT: Asked = Asked::CurrentMps;

    fn bbox(south_deg: f64, north_deg: f64, west_deg: f64, east_deg: f64) -> Bbox {
        Bbox {
            south_deg,
            north_deg,
            west_deg,
            east_deg,
        }
    }

    /// Newport to Bermuda.
    fn bermuda() -> Bbox {
        bbox(31.0, 43.0, -73.0, -63.0)
    }

    fn want(area: Bbox, ahead_ms: i64, quantities: &[Asked]) -> Want {
        Want {
            area,
            from_ms: NOW,
            to_ms: NOW + ahead_ms,
            quantities: quantities.to_vec(),
        }
    }

    fn ask(w: &Want) -> Vec<Offer> {
        offers(w, NOW, None, true, 0)
    }

    fn titles(o: &[Offer]) -> Vec<&str> {
        o.iter().map(|o| o.title.as_str()).collect()
    }

    fn job_args(o: &Offer) -> DownloadArgs {
        parse_args(&o.args).unwrap()
    }

    #[test]
    fn newport_to_bermuda_a_week_ahead() {
        let w = want(bermuda(), 7 * D, &[WIND]);
        let o = ask(&w);
        // GFS first; seven days from a run hours old do not reach seven days
        // from now, so the next length up.
        assert_eq!(o[0].title, "GFS 10 days");
        assert_eq!(o[0].about, "15 nm detail, every 3 h");
        // The run surely there at 12:00 is 06:00.
        assert_eq!(o[0].ends_ms, MIDNIGHT + 6 * H + 10 * D);
        assert_eq!(o.len(), 8);
        for x in &o {
            assert_eq!(x.job, "download");
            assert!(x.about.chars().count() <= 120, "{}", x.about);
        }
        // Those that end early come last, the latest end first.
        let early: Vec<i64> = o
            .iter()
            .map(|x| x.ends_ms)
            .filter(|e| *e < w.to_ms)
            .collect();
        assert!(early.windows(2).all(|p| p[0] >= p[1]), "{early:?}");
        let first_early = o.iter().position(|x| x.ends_ms < w.to_ms).unwrap();
        assert!(o[first_early..].iter().all(|x| x.ends_ms < w.to_ms));
        assert!(titles(&o).contains(&"ICON 7 days"), "{:?}", titles(&o));
    }

    #[test]
    fn the_shortest_length_that_reaches() {
        // A run at 06:00 plus 3 days ends 4 Jan 06:00.
        let end = MIDNIGHT + 6 * H + 3 * D;
        for (to, title, ends) in [
            (end, "GFS 3 days", end),
            (end + 1, "GFS 5 days", MIDNIGHT + 6 * H + 5 * D),
            (NOW + H, "GFS 2 days", MIDNIGHT + 6 * H + 2 * D),
        ] {
            let o = ask(&want(bermuda(), to - NOW, &[WIND]));
            assert_eq!((o[0].title.as_str(), o[0].ends_ms), (title, ends));
        }
    }

    #[test]
    fn twenty_days_gives_the_longest_of_each_latest_end_first() {
        let w = want(bbox(10.0, 40.0, -60.0, -10.0), 20 * D, &[WIND]);
        let o = ask(&w);
        assert!(o.iter().all(|x| x.ends_ms < w.to_ms));
        assert_eq!(o[0].title, "GFS 10 days");
        assert!(o.windows(2).all(|p| p[0].ends_ms >= p[1].ends_ms));
        // The 6 nm ECMWF is too big for the field store at any length.
        assert_eq!(o.len(), 7, "{:?}", titles(&o));
        assert!(titles(&o).contains(&"ECMWF 10 days"));
    }

    #[test]
    fn the_model_last_used_goes_first_if_it_does_the_whole_want() {
        let w = want(bermuda(), 3 * D, &[WIND]);
        let o = offers(&w, NOW, Some("dwdicon0p25"), true, 0);
        assert_eq!(
            titles(&o)[..3],
            ["ICON 5 days", "GFS 5 days", "ECMWF 5 days"]
        );
        // It ends before the trip does: not first.
        let w = want(bermuda(), 6 * D, &[WIND]);
        let o = offers(&w, NOW, Some("arpege0p25"), true, 0);
        assert_eq!(o[0].title, "GFS 7 days");
        assert_ne!(o[1].title, "ARPEGE 4 days");
        // It has not all that is wanted.
        let w = want(bermuda(), 3 * D, &[WIND, WAVES]);
        let o = offers(&w, NOW, Some("dwdicon0p25"), true, 0);
        assert_eq!(titles(&o), ["GFS 5 days", "ECMWF 5 days"]);
    }

    #[test]
    fn wind_waves_and_currents_offers_the_wind_and_says_what_is_missing() {
        let w = want(bermuda(), 3 * D, &[WIND, WAVES, CURRENT]);
        let o = ask(&w);
        assert_eq!(titles(&o)[..2], ["GFS 5 days", "ECMWF 5 days"]);
        assert_eq!(o[0].about, "15 nm detail, every 3 h, no currents");
        assert_eq!(o[2].about, "15 nm detail, every 3 h, no waves, no currents");
        for x in &o {
            let a = job_args(x);
            assert_ne!(
                download::catalogue().get(&a.model).unwrap().gives,
                [Quantity::Current]
            );
        }
    }

    #[test]
    fn without_wind_those_with_the_most_are_offered() {
        let o = ask(&want(bermuda(), 3 * D, &[CURRENT]));
        assert_eq!(
            titles(&o),
            ["SMOC 5 days", "RTOFS 5 days", "RTOFS fine 5 days"]
        );
        assert_eq!(o[0].about, "5 nm detail, every 3 h");
        let o = ask(&want(bermuda(), 3 * D, &[CURRENT, WAVES, Asked::GustMps]));
        assert_eq!(titles(&o), ["GFS 5 days", "ECMWF 5 days"]);
        assert_eq!(o[0].about, "15 nm detail, every 3 h, no currents");
        // Nothing the plugin shows.
        assert!(ask(&want(bermuda(), 3 * D, &[Asked::CloudCoverPct])).is_empty());
        let o = ask(&want(bermuda(), 3 * D, &[WIND, Asked::SwellHeightM]));
        assert_eq!(o[0].about, "15 nm detail, every 3 h, no swell");
    }

    #[test]
    fn the_job_arguments_are_the_panels() {
        let w = want(bermuda(), 3 * D, &[WIND]);
        let o = ask(&w);
        let a = job_args(&o[0]);
        assert_eq!((a.model.as_str(), a.days, a.step_h), ("gfs", 5, 3));
        assert_eq!(a.params, ParamSet::default());
        assert!(a.confirmed);
        assert_eq!(a.run, None);
        let r = a.area.unwrap();
        assert_eq!(
            (r.south, r.north, r.west, r.east),
            (31.0, 43.0, -73.0, -63.0)
        );
        let req =
            download::make_request(download::catalogue().get("gfs").unwrap(), r, 5, 3, a.params);
        assert_eq!(o[0].size_bytes, estimate_bytes(&req, download::catalogue()));
        // Bosun models get no params, as from the panel.
        assert!(o[1].args.iter().all(|(n, _)| n != "params"));
        assert!(
            o[1].args
                .iter()
                .any(|(n, v)| n == "confirmed" && matches!(v, Value::Bool(true)))
        );
    }

    /// What the field store will hold once the job of `o` has published.
    fn decoded(o: &Offer) -> sources::Decoded {
        let a = job_args(o);
        let m = download::catalogue().get(&a.model).unwrap();
        let params = if m.server == Server::Nomads {
            a.params
        } else {
            ParamSet::default()
        };
        let req = download::make_request(m, a.area.unwrap(), a.days, a.step_h, params);
        decoded_size(&req, download::catalogue())
    }

    fn usable(o: &Offer, held: u64) {
        let d = decoded(o);
        assert!(d.total + held <= FIELD_BUDGET, "{}: {d:?}", o.title);
        assert!(
            d.largest_field <= crate::grids::MAX_FIELD_BYTES,
            "{}",
            o.title
        );
        assert!(
            o.size_bytes <= crate::datasets::MAX_FILE_BYTES,
            "{}",
            o.title
        );
    }

    #[test]
    fn nothing_is_offered_that_the_field_store_cannot_take() {
        for (area, days) in [
            (bbox(10.0, 50.0, -70.0, -10.0), 20),
            (bbox(0.0, 50.0, -75.0, -5.0), 9),
            (bbox(-40.0, 60.0, -170.0, 80.0), 9),
            (bbox(-90.0, 90.0, -180.0, 180.0), 9),
        ] {
            for quantities in [&[WIND][..], &[WIND, WAVES], &[CURRENT]] {
                for o in ask(&want(area, days * D, quantities)) {
                    usable(&o, 0);
                }
            }
        }
    }

    #[test]
    fn noaa_leaves_out_what_was_not_asked_then_takes_coarser_steps() {
        let gfs = |area, quantities: &[Asked]| {
            let o = ask(&want(area, 9 * D, quantities));
            let o = o.into_iter().find(|x| x.title.starts_with("GFS")).unwrap();
            let a = job_args(&o);
            (o, a)
        };
        let wind_only = ParamSet {
            gust: false,
            pressure: false,
            waves: false,
            rain: false,
        };
        // All of it does not fit; the wind alone does.
        let area = bbox(0.0, 42.0, -50.0, -8.0);
        let (o, a) = gfs(area, &[WIND]);
        assert_eq!((o.title.as_str(), a.step_h), ("GFS 10 days", 3));
        assert_eq!(a.params, wind_only);
        // Waves are kept when asked for, and then the steps are coarser.
        let (o, a) = gfs(bbox(-26.0, 26.0, -60.0, -8.0), &[WIND, WAVES]);
        assert_eq!((o.title.as_str(), a.step_h), ("GFS 10 days", 6));
        assert_eq!(
            a.params,
            ParamSet {
                waves: true,
                ..wind_only
            }
        );
        assert_eq!(o.about, "15 nm detail, every 6 h");
        // A small trip keeps the panel's defaults.
        let (_, a) = gfs(bermuda(), &[WIND]);
        assert_eq!(a.params, ParamSet::default());
        // Nor is a shorter length lost when the longer does not fit.
        let (o, _) = gfs(bbox(-40.0, 40.0, -70.0, 10.0), &[WIND, WAVES]);
        assert!(o.ends_ms < NOW + 9 * D);
        usable(&o, 0);
    }

    #[test]
    fn what_is_on_the_chart_takes_room_from_what_can_be_offered() {
        let w = want(bbox(20.0, 44.0, -50.0, -20.0), 9 * D, &[WIND]);
        let held = 40 << 20;
        let o = offers(&w, NOW, None, true, held);
        assert!(!o.is_empty());
        for x in &o {
            usable(x, held);
        }
        assert!(offers(&w, NOW, None, true, FIELD_BUDGET).is_empty());
    }

    /// The count of values a community model's download publishes, against a
    /// recorded reply.
    #[test]
    fn a_community_download_is_counted_as_it_is_published() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/bosun_ecmwf0p25_ccsds_small.grb2"
        ))
        .unwrap();
        let read = grib::read_file_with_limit(&bytes, 1 << 20);
        let (fields, _) = crate::grids::from_grib(&read.fields);
        let per_point: usize = fields
            .iter()
            .map(|f| f.per_grid() / (f.columns * f.rows) as usize)
            .sum();
        assert_eq!(per_point, 8);
        let real: usize = fields.iter().map(|f| 4 * f.values.len()).sum();
        let req = download::make_request(
            download::catalogue().get("ecmwf0p25").unwrap(),
            Area {
                south: 44.0,
                north: 46.0,
                west: -6.0,
                east: -4.0,
            },
            1,
            3,
            ParamSet::default(),
        );
        // The estimate counts 9 steps; the sample has fewer.
        let d = decoded_size(&req, download::catalogue());
        let steps = fields[0].steps() as u64;
        assert!(d.total * steps / 9 >= real as u64, "{d:?} {real}");
    }

    #[test]
    fn a_trip_in_the_past_or_too_far_ahead_gives_nothing() {
        let mut w = want(bermuda(), D, &[WIND]);
        (w.from_ms, w.to_ms) = (NOW - 3 * D, NOW);
        assert!(ask(&w).is_empty());
        (w.from_ms, w.to_ms) = (NOW + 20 * D, NOW + 22 * D);
        assert!(ask(&w).is_empty());
        // Under way: it started in the past.
        (w.from_ms, w.to_ms) = (NOW - 3 * D, NOW + D);
        assert!(!ask(&w).is_empty());
    }

    #[test]
    fn no_network_permission_gives_nothing() {
        assert!(offers(&want(bermuda(), D, &[WIND]), NOW, None, false, 0).is_empty());
    }

    #[test]
    fn odd_areas_do_not_panic() {
        // Across 180°.
        let o = ask(&want(bbox(-20.0, -10.0, 175.0, -175.0), 3 * D, &[WIND]));
        assert_eq!(o[0].title, "GFS 5 days");
        let a = job_args(&o[0]).area.unwrap();
        assert!(a.crosses_180());
        // At the poles, and tiny.
        for area in [
            bbox(89.0, 90.0, -180.0, 180.0),
            bbox(-90.0, -89.99, 0.0, 0.001),
            bbox(50.0, 50.000_001, 179.999_999, -180.0),
        ] {
            let o = ask(&want(area, D, &[WIND]));
            assert!(o.iter().all(|x| x.size_bytes > 0));
        }
        // No width.
        assert!(ask(&want(bbox(0.0, 1.0, 180.0, -180.0), D, &[WIND])).is_empty());
        // The ends of the years the engine allows.
        let mut w = want(bermuda(), D, &[WIND]);
        (w.from_ms, w.to_ms) = (0, i64::MAX);
        let _ = offers(&w, i64::MAX, None, true, 0);
        let _ = offers(&w, i64::MIN, None, true, 0);
        let _ = offers(&w, 0, Some("no such model"), true, u64::MAX);
    }
}
