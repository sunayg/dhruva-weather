<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Dhruva weather plugin

GRIB weather for [Dhruva](https://github.com/sunayg/dhruva-nav): download
forecasts from NOAA and grib.bosun.io, or open any GRIB file, and see wind,
gusts, pressure, waves, rain and currents on the chart.

Design: `docs/superpowers/specs/2026-12-22-weather-plugin-design.md` in
dhruva-nav. Licence: GPL-3.0-or-later.

The GRIB1/GRIB2 reader is the `dhruva-grib` library in dhruva-nav
(`libs/dhruva-grib`).

- `crates/sources`: forecast sources, request plans, size estimates.
- `crates/plugin`: the plugin itself (a WebAssembly component). `plugin.toml` is its manifest. `scripts/build-plugin.sh` builds it; the kit tests need that first.
- `scripts/pack.sh` packs and signs a release; `scripts/test-pack.sh` checks it. A tag `vX.Y.Z` runs `.github/workflows/release.yml`. User guide: `docs/user-guide.md`.
