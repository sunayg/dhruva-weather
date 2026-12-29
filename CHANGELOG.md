<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Changelog

## Unreleased

- An area smaller than one forecast grid square works. It gave "No usable
  fields", or made NOAA send the whole world.
- A request that gets no answer is tried twice more before the download
  stops, and the message says why: timed out, cannot connect or cut off.
- What an older cut-short download left is deleted when a new one starts.

## 0.1.0

First release.

- Download forecasts from NOAA and grib.bosun.io, or open a GRIB file.
- Wind, gusts, pressure, waves, rain and currents on the chart.
- Saved forecasts, kept on the device, with a size limit.
- Signed packages, attached to each release.
