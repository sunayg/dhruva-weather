// SPDX-License-Identifier: GPL-3.0-or-later
//! The area to download "around the active route": the box of the route's
//! points, plus a margin on every side, across 180° where the route does.

use sources::Area;

/// The margin around a route, in degrees (spec 5.5).
pub const ROUTE_MARGIN_DEG: f64 = 2.0;

/// The box around `points` (`(lat, lon)` in degrees) with `margin_deg` on each
/// side. A route that goes over the 180° meridian gives a box with
/// `west > east`. `None` for no points or a point that is not on Earth.
///
/// The box is the short way round: the longitudes are placed on a circle and
/// the biggest gap between two neighbours is left out.
pub fn route_area(points: &[(f64, f64)], margin_deg: f64) -> Option<Area> {
    if points.is_empty() || !margin_deg.is_finite() || margin_deg < 0.0 {
        return None;
    }
    let mut lons = Vec::with_capacity(points.len());
    let (mut south, mut north) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(lat, lon) in points {
        if !(lat.is_finite() && lon.is_finite())
            || !(-90.0..=90.0).contains(&lat)
            || !(-180.0..=180.0).contains(&lon)
        {
            return None;
        }
        south = south.min(lat);
        north = north.max(lat);
        // 180 and -180 are one place.
        lons.push(if lon == 180.0 { -180.0 } else { lon });
    }
    lons.sort_by(f64::total_cmp);
    // The box that leaves out the biggest gap between neighbours on the
    // circle: (west, east unwrapped so that east >= west).
    let last = lons.len() - 1;
    let mut west = lons[0];
    let mut east = lons[last];
    for i in 0..last {
        let width = lons[i] + 360.0 - lons[i + 1];
        if width < east - west {
            west = lons[i + 1];
            east = lons[i] + 360.0;
        }
    }
    west -= margin_deg;
    east += margin_deg;
    let south = (south - margin_deg).max(-90.0);
    let north = (north + margin_deg).min(90.0);
    if east - west >= 360.0 {
        return Some(Area {
            south,
            north,
            west: -180.0,
            east: 180.0,
        });
    }
    if west < -180.0 {
        west += 360.0;
        east += 360.0;
    }
    if east > 180.0 {
        east -= 360.0;
    }
    // A box that only touches the seam stays on one side of it.
    if east == -180.0 {
        east = 180.0;
    }
    Some(Area {
        south,
        north,
        west,
        east,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(lat: f64, lon: f64) -> (f64, f64) {
        (lat, lon)
    }

    #[test]
    fn route_area_plus_2_deg_crosses_180() {
        // A plain route: the box of the points, plus 2° each side.
        let a = route_area(&[p(40.0, -10.0), p(44.0, -6.0), p(42.0, -8.0)], 2.0).unwrap();
        assert_eq!(
            (a.south, a.north, a.west, a.east),
            (38.0, 46.0, -12.0, -4.0)
        );
        assert!(!a.crosses_180());

        // Fiji to Samoa over 180°: the box goes the short way, east to west
        // across the seam, and the margin wraps with it.
        let a = route_area(&[p(-17.0, 178.0), p(-17.5, -179.0), p(-14.0, -172.0)], 2.0).unwrap();
        assert!(a.crosses_180(), "{a:?}");
        assert_eq!((a.south, a.north), (-19.5, -12.0));
        assert_eq!((a.west, a.east), (176.0, -170.0));
        assert_eq!(a.width_deg(), 14.0);

        // A margin that goes over the seam on a route that does not.
        let a = route_area(&[p(10.0, 178.0), p(11.0, 179.0)], 2.0).unwrap();
        assert!(a.crosses_180(), "{a:?}");
        assert_eq!((a.west, a.east), (176.0, -179.0));

        // The west side wraps too.
        let a = route_area(&[p(10.0, -179.0), p(11.0, -178.0)], 2.0).unwrap();
        assert_eq!((a.west, a.east), (179.0, -176.0));
        assert!(a.crosses_180());
    }

    #[test]
    fn route_area_edges() {
        assert_eq!(route_area(&[], 2.0), None);
        assert_eq!(route_area(&[p(95.0, 0.0)], 2.0), None);
        assert_eq!(route_area(&[p(0.0, f64::NAN)], 2.0), None);
        // One point is a box of its margin.
        let a = route_area(&[p(50.0, -4.0)], 2.0).unwrap();
        assert_eq!((a.south, a.north, a.west, a.east), (48.0, 52.0, -6.0, -2.0));
        // The poles stop the margin.
        let a = route_area(&[p(89.0, 0.0), p(88.0, 5.0)], 2.0).unwrap();
        assert_eq!((a.south, a.north), (86.0, 90.0));
        // A route nearly round the world, and a margin that closes the gap,
        // gives the whole world.
        let pts: Vec<_> = (-180..180)
            .step_by(30)
            .map(|l| p(0.0, f64::from(l)))
            .collect();
        let a = route_area(&pts, 16.0).unwrap();
        assert_eq!((a.west, a.east), (-180.0, 180.0));
        // Longitude 180 and -180 are one place.
        let a = route_area(&[p(0.0, 180.0), p(1.0, 179.0)], 0.0).unwrap();
        assert_eq!((a.west, a.east), (179.0, 180.0));
    }
}
