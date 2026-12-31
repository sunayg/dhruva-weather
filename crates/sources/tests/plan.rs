// SPDX-License-Identifier: GPL-3.0-or-later

//! Request plans, size estimates and reply checks. No test touches the network.

use sources::{
    Area, Catalogue, Group, ParamSet, PlanError, ReplyError, Request, RunInfo, Server, check_reply,
    estimate_bytes, latest_run, nomads_cycle, plan,
};

const DAY_MS: i64 = 86_400_000;
// 2026-12-22 00:00 UTC
const T_2026_12_22: i64 = 1_797_897_600_000;

fn run() -> RunInfo {
    RunInfo {
        run_ms: T_2026_12_22,
        max_hours: None,
    }
}

fn box10() -> Area {
    Area {
        south: 40.0,
        north: 50.0,
        west: -10.0,
        east: 0.0,
    }
}

fn no_waves() -> ParamSet {
    ParamSet {
        waves: false,
        ..ParamSet::default()
    }
}

fn req(model: &str, area: Area, hours: u32, step_h: u32) -> Request {
    Request {
        model: model.into(),
        area,
        hours,
        step_h,
        params: no_waves(),
    }
}

#[test]
fn nomads_plan_one_fetch_per_step_with_area() {
    let cat = Catalogue::builtin();
    let fetches = plan(&req("gfs", box10(), 120, 3), &cat, run(), None).unwrap();
    assert_eq!(fetches.len(), 41);
    let f = &fetches[1];
    assert!(
        f.url
            .starts_with("https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl?")
    );
    assert!(f.url.contains("dir=%2Fgfs.20261222%2F00%2Fatmos"));
    assert!(f.url.contains("file=gfs.t00z.pgrb2.0p25.f003"));
    assert!(f.url.contains("var_UGRD=on") && f.url.contains("var_VGRD=on"));
    assert!(f.url.contains("var_PRMSL=on") && f.url.contains("var_GUST=on"));
    // The area, and a little over one grid square more on every side.
    assert!(f.url.contains("leftlon=-10.262&") && f.url.contains("rightlon=0.263&"));
    assert!(f.url.contains("toplat=50.263&") && f.url.ends_with("bottomlat=39.737"));
    assert!(
        f.expect_bytes > 5_000 && f.expect_bytes < 30_000,
        "{}",
        f.expect_bytes
    );
    // File names are distinct and safe for a folder.
    let mut names: Vec<_> = fetches.iter().map(|f| f.file.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 41);
    assert!(
        names
            .iter()
            .all(|n| !n.contains('/') && n.ends_with(".grib2"))
    );
}

#[test]
fn nomads_waves_use_the_wave_filter() {
    let cat = Catalogue::builtin();
    let r = Request {
        params: ParamSet::default(),
        ..req("gfs", box10(), 24, 6)
    };
    let fetches = plan(&r, &cat, run(), None).unwrap();
    // 5 steps, atmos and wave each.
    assert_eq!(fetches.len(), 10);
    let wave: Vec<_> = fetches
        .iter()
        .filter(|f| f.url.contains("filter_gfswave.pl"))
        .collect();
    assert_eq!(wave.len(), 5);
    assert!(
        wave[0]
            .url
            .contains("dir=%2Fgfs.20261222%2F00%2Fwave%2Fgridded")
    );
    assert!(
        wave[0]
            .url
            .contains("file=gfswave.t00z.global.0p25.f000.grib2")
    );
    assert!(wave[0].url.contains("var_HTSGW=on"));
}

#[test]
fn bosun_plan_single_url_with_ccsds() {
    let cat = Catalogue::builtin();
    let fetches = plan(&req("ecmwf0p25", box10(), 120, 3), &cat, run(), None).unwrap();
    assert_eq!(fetches.len(), 1);
    assert_eq!(
        fetches[0].url,
        "https://grib.bosun.io/grib?model=ecmwf0p25&latmin=39.737&latmax=50.263&lonmin=-10.262&lonmax=0.263&length=120&encoding=ccsds"
    );
    assert!(fetches[0].expect_bytes > 100_000);
}

#[test]
fn area_over_20000_sq_deg_for_72h_refused() {
    let cat = Catalogue::builtin();
    let big = Area {
        south: -50.0,
        north: 50.0,
        west: -100.0,
        east: 100.0,
    }; // 20,000+
    let big = Area {
        south: big.south - 1.0,
        ..big
    };
    let err = plan(&req("ecmwf0p25", big, 72, 3), &cat, run(), None).unwrap_err();
    assert!(matches!(err, PlanError::AreaTooLarge { .. }), "{err:?}");
    // The same area for 48 h is allowed, and NOMADS has no such limit.
    assert!(plan(&req("ecmwf0p25", big, 48, 3), &cat, run(), None).is_ok());
    assert!(plan(&req("gfs", big, 72, 3), &cat, run(), None).is_ok());
}

#[test]
fn slow_link_splits_into_tiles() {
    let cat = Catalogue::builtin();
    let r = req("ecmwf0p25", box10(), 120, 3);
    let fast = plan(&r, &cat, run(), Some(10_000_000.0)).unwrap();
    assert_eq!(fast.len(), 1);
    let tiles = plan(&r, &cat, run(), Some(300.0)).unwrap();
    assert!(tiles.len() >= 6, "{}", tiles.len());
    // Tiles cover the area exactly once and have distinct files.
    let mut names: Vec<_> = tiles.iter().map(|t| t.file.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), tiles.len());
    let total: u64 = tiles.iter().map(|t| t.expect_bytes).sum();
    let one = fast[0].expect_bytes;
    // Each tile repeats its edge points and every message has about 200 bytes of
    // header, so the sum is more than one file: allow 12 messages × 41 steps × 200 B
    // for each extra tile (a 300 bit/s link gives the 100-tile maximum).
    let extra_headers = (tiles.len() as u64 - 1) * 12 * 41 * 200;
    assert!(
        total >= one * 9 / 10 && total <= one * 2 + extra_headers,
        "{total} vs {one}"
    );
    assert!(tiles.iter().all(|t| t.url.contains("model=ecmwf0p25")));
    // No unknown link speed: no splitting.
    assert_eq!(plan(&r, &cat, run(), None).unwrap().len(), 1);
}

#[test]
fn area_crossing_180_gives_lonmin_gt_lonmax_for_bosun_and_two_requests_for_nomads() {
    let cat = Catalogue::builtin();
    let area = Area {
        south: -20.0,
        north: -10.0,
        west: 175.0,
        east: -175.0,
    };
    let b = plan(&req("ecmwf0p25", area, 48, 3), &cat, run(), None).unwrap();
    assert_eq!(b.len(), 1);
    assert!(
        b[0].url.contains("lonmin=174.738&lonmax=-174.738"),
        "{}",
        b[0].url
    );

    let n = plan(&req("gfs", area, 6, 3), &cat, run(), None).unwrap();
    assert_eq!(n.len(), 3 * 2); // 0, 3, 6 h, two pieces each
    assert!(
        n[0].url.contains("leftlon=174.738&") && n[0].url.contains("rightlon=180&"),
        "{}",
        n[0].url
    );
    assert!(
        n[1].url.contains("leftlon=-180&") && n[1].url.contains("rightlon=-174.738&"),
        "{}",
        n[1].url
    );
    assert_ne!(n[0].file, n[1].file);
}

#[test]
fn tiles_across_180_stay_valid() {
    let cat = Catalogue::builtin();
    let area = Area {
        south: -20.0,
        north: -10.0,
        west: 170.0,
        east: -170.0,
    };
    let tiles = plan(&req("ecmwf0p25", area, 120, 3), &cat, run(), Some(300.0)).unwrap();
    assert!(tiles.len() > 1);
    for t in &tiles {
        let lonmin = param(&t.url, "lonmin");
        let lonmax = param(&t.url, "lonmax");
        assert!(
            (-180.0..=180.0).contains(&lonmin) && (-180.0..=180.0).contains(&lonmax),
            "{}",
            t.url
        );
    }
}

fn param(url: &str, key: &str) -> f64 {
    let q = url.split('?').nth(1).unwrap();
    q.split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn estimate_10x10_5days_about_half_mb() {
    let cat = Catalogue::builtin();
    let n = estimate_bytes(&req("gfs", box10(), 120, 3), &cat);
    assert!((400_000..=800_000).contains(&n), "{n}");
    // ECMWF over the same box measured 580 KB on the real server.
    let e = estimate_bytes(&req("ecmwf0p25", box10(), 120, 3), &cat);
    assert!((500_000..=900_000).contains(&e), "{e}");
    // Bigger area, bigger estimate; more steps, bigger estimate.
    let bigger = Area {
        south: 30.0,
        north: 50.0,
        west: -20.0,
        east: 0.0,
    };
    assert!(estimate_bytes(&req("gfs", bigger, 120, 3), &cat) > 3 * n);
    assert!(estimate_bytes(&req("gfs", box10(), 120, 1), &cat) > n);
}

#[test]
fn html_200_is_not_grib() {
    let html = b"<html><head><title>Data File Not Found</title></head><body>x</body></html>";
    assert_eq!(
        check_reply(Server::Nomads, 200, html),
        Err(ReplyError::WebPage)
    );
    assert_eq!(
        check_reply(Server::Nomads, 200, b"plain"),
        Err(ReplyError::NotGrib)
    );
    assert_eq!(
        check_reply(Server::Nomads, 200, b""),
        Err(ReplyError::NotGrib)
    );
    assert!(check_reply(Server::Bosun, 200, b"GRIB\0\0\x02").is_ok());
}

#[test]
fn bosun_400_text_shown() {
    let e = check_reply(Server::Bosun, 400, b"  requested area is too large\n").unwrap_err();
    assert_eq!(
        e,
        ReplyError::ServerSaid("requested area is too large".into())
    );
    let long = vec![b'x'; 1000];
    match check_reply(Server::Bosun, 400, &long).unwrap_err() {
        ReplyError::ServerSaid(t) => assert_eq!(t.chars().count(), 300),
        other => panic!("{other:?}"),
    }
}

#[test]
fn refused_names_the_source() {
    assert_eq!(
        check_reply(Server::Nomads, 429, b"").unwrap_err(),
        ReplyError::Refused(Server::Nomads)
    );
    assert_eq!(
        check_reply(Server::Bosun, 403, b"").unwrap_err(),
        ReplyError::Refused(Server::Bosun)
    );
    assert!(
        check_reply(Server::Bosun, 429, b"")
            .unwrap_err()
            .to_string()
            .contains("grib.bosun.io")
    );
    assert_eq!(
        check_reply(Server::Bosun, 503, b"").unwrap_err(),
        ReplyError::Http(503)
    );
}

const MODELS: &str = r#"[
 {"name":"ecmwf0p25","title":"ECMWF IFS 0.25","resolution":0.25,"maxlength":360,
  "lastrun":"2026-12-22T00:00:00Z","processed":"2026-12-22T06:10:00Z","status":"ok"},
 {"name":"dwdicon0p25","title":"ICON","resolution":0.25,"maxlength":180,
  "lastrun":"2026-12-21T12:00:00Z","processed":"2026-12-21T15:10:00Z","status":"outdated"}
]"#;

#[test]
fn latest_run_reads_models() {
    let r = latest_run(MODELS, "ecmwf0p25").unwrap();
    assert_eq!(r.run_ms, T_2026_12_22);
    assert_eq!(r.max_hours, Some(360));
    let wrapped = format!("{{\"models\":{MODELS}}}");
    assert_eq!(latest_run(&wrapped, "ecmwf0p25").unwrap(), r);
    assert!(matches!(
        latest_run(MODELS, "nope"),
        Err(ReplyError::ModelMissing(_))
    ));
    assert!(matches!(
        latest_run("<html>", "ecmwf0p25"),
        Err(ReplyError::BadModelsReply(_))
    ));
}

#[test]
fn outdated_model_refused() {
    assert_eq!(
        latest_run(MODELS, "dwdicon0p25").unwrap_err(),
        ReplyError::ModelOutdated("dwdicon0p25".into())
    );
}

#[test]
fn gfs_never_from_bosun() {
    let cat = Catalogue::builtin();
    assert_eq!(cat.get("gfs").unwrap().server, Server::Nomads);
    assert!(!cat.get("gfs").unwrap().community);
    for m in cat.models() {
        if m.id != "gfs" {
            assert_eq!(m.server, Server::Bosun, "{}", m.id);
            assert!(m.community, "{}", m.id);
        }
        assert!(!m.id.starts_with("gfs") || m.server == Server::Nomads);
    }
    // A request cannot reach GFS on bosun: no such model, and plans for gfs use NOMADS.
    assert!(cat.get("gfs0p25").is_none());
    let f = plan(&req("gfs", box10(), 6, 3), &cat, run(), None).unwrap();
    assert!(
        f.iter()
            .all(|f| f.url.starts_with("https://nomads.ncep.noaa.gov/"))
    );
}

#[test]
fn catalogue_order_groups_and_licences() {
    let cat = Catalogue::builtin();
    let ids: Vec<_> = cat.models().iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "ecmwf0p25",
            "gfs",
            "dwdicon0p25",
            "ecmwfaifs0p25",
            "arpege0p25",
            "gdps0p15",
            "ecmwf0p1",
            "dwdicon0p125",
            "smoc0p083",
            "rtofs0p25",
            "rtofs0p1"
        ]
    );
    for m in cat.models() {
        let currents = matches!(m.id.as_str(), "smoc0p083" | "rtofs0p25" | "rtofs0p1");
        assert_eq!(
            m.group,
            if currents {
                Group::Currents
            } else {
                Group::Wind
            },
            "{}",
            m.id
        );
        assert!(!m.licence_text.is_empty() && !m.title.is_empty() && !m.steps_h.is_empty());
        if m.community {
            assert!(m.licence_text.contains("via grib.bosun.io"), "{}", m.id);
        }
    }
    assert!(
        cat.get("dwdicon0p25")
            .unwrap()
            .licence_text
            .contains("CC BY 4.0")
    );
    assert!(
        cat.get("gdps0p15")
            .unwrap()
            .licence_text
            .contains("Environment and Climate Change Canada")
    );
    assert!(
        cat.get("smoc0p083")
            .unwrap()
            .licence_text
            .contains("Copernicus Marine Service")
    );
    assert!(
        cat.get("arpege0p25")
            .unwrap()
            .licence_text
            .contains("Licence Ouverte 2.0")
    );
}

#[test]
fn nomads_cycle_is_newest_then_previous() {
    let [a, b] = nomads_cycle(T_2026_12_22 + 7 * 3_600_000 + 1234);
    assert_eq!(a.run_ms, T_2026_12_22 + 6 * 3_600_000);
    assert_eq!(b.run_ms, T_2026_12_22);
    let [a, b] = nomads_cycle(T_2026_12_22 + 2 * 3_600_000);
    assert_eq!(a.run_ms, T_2026_12_22);
    assert_eq!(b.run_ms, T_2026_12_22 - 6 * 3_600_000);
    // Before 1970 does not panic.
    let _ = nomads_cycle(-DAY_MS);
}

#[test]
fn bad_requests_are_named() {
    let cat = Catalogue::builtin();
    assert!(matches!(
        plan(&req("nope", box10(), 24, 3), &cat, run(), None),
        Err(PlanError::UnknownModel(_))
    ));
    assert!(matches!(
        plan(&req("gfs", box10(), 24, 5), &cat, run(), None),
        Err(PlanError::BadStep(5))
    ));
    assert!(matches!(
        plan(&req("gfs", box10(), 9999, 3), &cat, run(), None),
        Err(PlanError::TooLong { .. })
    ));
    let flat = Area {
        south: 50.0,
        north: 40.0,
        west: 0.0,
        east: 10.0,
    };
    assert!(matches!(
        plan(&req("gfs", flat, 24, 3), &cat, run(), None),
        Err(PlanError::BadArea(_))
    ));
    let nan = Area {
        south: f64::NAN,
        north: 40.0,
        west: 0.0,
        east: 10.0,
    };
    assert!(matches!(
        plan(&req("gfs", nan, 24, 3), &cat, run(), None),
        Err(PlanError::BadArea(_))
    ));
    // The server's own maximum length wins when it is lower.
    let short = RunInfo {
        run_ms: T_2026_12_22,
        max_hours: Some(48),
    };
    assert!(matches!(
        plan(&req("ecmwf0p25", box10(), 120, 3), &cat, short, None),
        Err(PlanError::TooLong { .. })
    ));
}

/// A real `/models` reply from grib.bosun.io (2026-12-22): `lastrun` is YYYYMMDDHH.
const REAL_MODELS: &str = include_str!("bosun_models_2026-12-22.json");

#[test]
fn real_models_reply_lastrun_is_yyyymmddhh() {
    let r = latest_run(REAL_MODELS, "ecmwf0p25").unwrap();
    // 2026-12-22 00:00 UTC
    assert_eq!(r.run_ms, 1_797_897_600_000);
    assert_eq!(r.max_hours, Some(360));
}

#[test]
fn no_run_at_all_is_outdated() {
    let j = r#"[{"name":"x","lastrun":"0000000000","status":"outdated","maxlength":1}]"#;
    assert!(latest_run(j, "x").is_err());
    let j = r#"[{"name":"x","lastrun":"0000000000","status":"ok","maxlength":1}]"#;
    assert!(latest_run(j, "x").is_err());
}

#[test]
fn every_bosun_model_in_catalogue_is_on_the_server_with_same_max_hours() {
    let cat = Catalogue::builtin();
    for m in cat.models().iter().filter(|m| m.server == Server::Bosun) {
        let r = latest_run(REAL_MODELS, &m.id).unwrap();
        assert_eq!(r.max_hours, Some(m.max_hours), "{}", m.id);
    }
}

// ---- review fixes ----

#[test]
fn every_real_model_has_a_recent_run() {
    // The real reply writes lastrun as YYYYMMDDHH, or YYYYMMDD for RTOFS.
    let value: serde_json::Value = serde_json::from_str(REAL_MODELS).unwrap();
    let names: Vec<String> = value
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"rtofs0p25".to_string()));
    for name in names {
        let r = latest_run(REAL_MODELS, &name).unwrap();
        let age_days = (T_2026_12_22 - r.run_ms).abs() / DAY_MS;
        assert!(age_days <= 30, "{name}: run_ms {}", r.run_ms);
    }
    let r = latest_run(REAL_MODELS, "rtofs0p25").unwrap();
    assert_eq!((r.date_ymd().as_str(), r.hour()), ("20261222", 0));
}

#[test]
fn huge_hours_are_refused_not_looped() {
    let cat = Catalogue::builtin();
    for model in ["gfs", "ecmwf0p25"] {
        let r = req(model, box10(), u32::MAX, 3);
        assert!(matches!(
            plan(&r, &cat, run(), None),
            Err(PlanError::TooLong { .. })
        ));
        // The estimate must come back for any input.
        let _ = estimate_bytes(&r, &cat);
        let _ = estimate_bytes(&req(model, box10(), u32::MAX, 1), &cat);
        let _ = estimate_bytes(&req(model, box10(), u32::MAX - 1, 0), &cat);
        let _ = estimate_bytes(&req(model, box10(), 100, 0), &cat);
    }
    // A zero step is refused, not divided by.
    assert!(matches!(
        plan(&req("gfs", box10(), 24, 0), &cat, run(), None),
        Err(PlanError::BadStep(0))
    ));
}

#[test]
fn estimate_covers_the_real_small_bosun_file() {
    // testdata/bosun_ecmwf0p25_ccsds_small.grb2: 8 x 8 points, 0-6 h, 3 steps, 36
    // messages, 8,518 bytes.
    let cat = Catalogue::builtin();
    let small = Area {
        south: 44.0,
        north: 45.75,
        west: -6.0,
        east: -4.25,
    };
    let e = estimate_bytes(&req("ecmwf0p25", small, 6, 3), &cat);
    assert!((8_518..=40_000).contains(&e), "{e}");
    let f = plan(&req("ecmwf0p25", small, 6, 3), &cat, run(), None).unwrap();
    assert!(f[0].expect_bytes >= 7_000, "{}", f[0].expect_bytes);
}

#[test]
fn gust_and_rain_ask_for_the_surface_level_once() {
    let cat = Catalogue::builtin();
    let f = plan(&req("gfs", box10(), 6, 3), &cat, run(), None).unwrap();
    assert_eq!(
        f[0].url.matches("lev_surface=on").count(),
        1,
        "{}",
        f[0].url
    );
    let rain_only = Request {
        params: ParamSet {
            gust: false,
            rain: true,
            ..no_waves()
        },
        ..req("gfs", box10(), 6, 3)
    };
    let f = plan(&rain_only, &cat, run(), None).unwrap();
    assert_eq!(f[0].url.matches("lev_surface=on").count(), 1);
}

#[test]
fn zero_size_areas_are_refused() {
    let cat = Catalogue::builtin();
    let areas = [
        Area {
            south: 40.0,
            north: 50.0,
            west: 180.0,
            east: -180.0,
        },
        Area {
            south: 40.0,
            north: 50.0,
            west: 5.0,
            east: 5.0,
        },
        Area {
            south: 45.0,
            north: 45.0,
            west: 0.0,
            east: 10.0,
        },
    ];
    for a in areas {
        for model in ["gfs", "ecmwf0p25"] {
            let r = plan(&req(model, a, 24, 3), &cat, run(), None);
            assert!(matches!(r, Err(PlanError::BadArea(_))), "{a:?} {r:?}");
        }
    }
}

#[test]
fn a_run_is_read_from_the_dataset_name_text() {
    let r = RunInfo::from_ymdh("2026122212").unwrap();
    assert_eq!((r.date_ymd().as_str(), r.hour()), ("20261222", 12));
    assert_eq!(r.run_ms, 1_797_811_200_000 + 86_400_000 + 12 * 3_600_000);
    for bad in [
        "",
        "2026122",
        "20261222123",
        "2026133100",
        "2026022900",
        "2026122224",
        "20x6122212",
    ] {
        assert_eq!(RunInfo::from_ymdh(bad), None, "{bad:?}");
    }
    // Leap day.
    assert!(RunInfo::from_ymdh("2028022900").is_some());
}

fn sides(url: &str) -> (f64, f64, f64, f64) {
    if url.contains("grib.bosun.io") {
        (
            param(url, "latmin"),
            param(url, "latmax"),
            param(url, "lonmin"),
            param(url, "lonmax"),
        )
    } else {
        (
            param(url, "bottomlat"),
            param(url, "toplat"),
            param(url, "leftlon"),
            param(url, "rightlon"),
        )
    }
}

/// A harbour-sized area lies inside one forecast grid square. grib.bosun.io
/// answers it with a single point (which cannot be drawn) and NOAA with the
/// whole world: the request must reach a grid line on both sides of the area.
#[test]
fn an_area_smaller_than_a_grid_square_still_gets_two_rows_and_columns() {
    let cat = Catalogue::builtin();
    let harbour = Area {
        south: 18.90,
        north: 18.98,
        west: 72.80,
        east: 72.86,
    };
    for m in cat.models() {
        let mut r = req(&m.id, harbour, 24, m.steps_h[0]);
        r.params.waves = true;
        for f in plan(&r, &cat, run(), None).unwrap() {
            let (s, n, w, e) = sides(&f.url);
            // Two grid lines are inside, wherever the grid starts.
            assert!(n - s > 2.0 * m.resolution_deg, "{}: {}", m.id, f.url);
            assert!(e - w > 2.0 * m.resolution_deg, "{}: {}", m.id, f.url);
            // And the area is covered to its edges.
            assert!(s <= 18.90 - m.resolution_deg && n >= 18.98 + m.resolution_deg);
            assert!(w <= 72.80 - m.resolution_deg && e >= 72.86 + m.resolution_deg);
        }
    }
}

#[test]
fn a_small_area_at_the_180_meridian_or_a_pole_stays_on_the_map() {
    let cat = Catalogue::builtin();
    let at = |south, north, west, east| Area {
        south,
        north,
        west,
        east,
    };
    for (area, pieces) in [
        (at(-17.0, -16.95, 179.95, 180.0), 1),
        (at(-17.0, -16.95, -180.0, -179.95), 1),
        (at(-17.0, -16.95, 179.98, -179.98), 2),
        (at(-17.0, -16.95, 180.0, -179.95), 2),
        (at(89.95, 90.0, 10.0, 10.05), 1),
        (at(-60.0, 60.0, -180.0, 180.0), 1),
        // Nearly all the way round: the two sides must not pass each other.
        (at(0.0, 1.0, 0.1, 0.0), 2),
    ] {
        let fetches = plan(&req("gfs", area, 3, 3), &cat, run(), None).unwrap();
        assert_eq!(fetches.len(), 2 * pieces, "{area:?}");
        for f in &fetches {
            let (s, n, w, e) = sides(&f.url);
            assert!(
                (-90.0..=90.0).contains(&s) && (-90.0..=90.0).contains(&n),
                "{}",
                f.url
            );
            assert!((-180.0..=180.0).contains(&w), "{}", f.url);
            assert!((-180.0..=180.0).contains(&e), "{}", f.url);
            // At least one grid square: the edge itself is a grid line.
            assert!(n - s >= 0.25 && e - w >= 0.25, "{}", f.url);
        }
    }
}

#[test]
fn a_web_page_is_a_web_page_whatever_its_status() {
    let page = b"\xef\xbb\xbf\n <!DOCTYPE HTML><html><head><title>Sign in</title></head></html>";
    for status in [200, 401, 403, 407, 511] {
        assert_eq!(
            check_reply(Server::Nomads, status, page),
            Err(ReplyError::WebPage),
            "{status}"
        );
    }
    // 511 is a sign-in page even when its body is lost.
    assert_eq!(
        check_reply(Server::Bosun, 511, b""),
        Err(ReplyError::WebPage)
    );
    // Too many requests and a server fault keep their own words.
    assert_eq!(
        check_reply(Server::Nomads, 429, page),
        Err(ReplyError::Refused(Server::Nomads))
    );
    assert_eq!(
        check_reply(Server::Nomads, 500, page),
        Err(ReplyError::Http(500))
    );
}

/// The line a sailor picks a model by, and it must not lie about the days.
#[test]
fn every_model_has_a_plain_line_that_agrees_with_its_days() {
    for m in Catalogue::builtin().models() {
        assert!(!m.plain.is_empty(), "{}", m.id);
        let days = format!("{} days", m.max_hours / 24);
        assert!(m.plain.contains(&days), "{}: {} ({days})", m.id, m.plain);
    }
}

#[test]
fn the_plain_lines_read_alike() {
    let cat = Catalogue::builtin();
    let plain = |id: &str| cat.get(id).unwrap().plain.clone();
    for (id, want) in [
        ("gfs", "Good first choice. 16 days, 15 nm detail"),
        ("ecmwf0p25", "European. 15 days, 15 nm detail"),
        ("dwdicon0p25", "German. 7 days, 15 nm detail"),
        (
            "ecmwfaifs0p25",
            "European, made by AI. 15 days, 15 nm detail",
        ),
        ("arpege0p25", "French. 4 days, 15 nm detail"),
        ("gdps0p15", "Canadian. 10 days, 9 nm detail"),
        (
            "ecmwf0p1",
            "European. 15 days, 6 nm detail, bigger download",
        ),
        (
            "dwdicon0p125",
            "German. 7 days, 8 nm detail, bigger download",
        ),
        ("smoc0p083", "Currents and tides. 9 days, 5 nm detail"),
        ("rtofs0p25", "Currents. 8 days, 15 nm detail"),
        ("rtofs0p1", "Currents. 8 days, 6 nm detail, bigger download"),
    ] {
        assert_eq!(plain(id), want, "{id}");
    }
    assert_eq!(cat.models().len(), 11);
}
