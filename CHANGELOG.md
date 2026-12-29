<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Changelog

## Unreleased

- The saved list shows how old a forecast is, not how long ago it was
  downloaded: a 10 h old one fetched just now said "now".
- **Get forecast** opens for the place on screen, not the last area. From
  "No forecast here" it does so also with an active route.
- Wind starts with colours under the barbs.
- A forecast that has run out says when it ended, with **Update** first.
- A Wi-Fi sign-in page is named as that, not as a damaged file.
- Two saved areas of one model can be told apart, and Delete says it takes
  both.
- **Needs the newest Dhruva**: the plugin is 0.2.0 and uses plugin API
  0.2.0. Update the app and the plugin together.
- Buttons on the chart for what shows and which forecast, each with a short
  list to pick from. No need to open Layers.
- A shorter panel: the area is what the chart shows, or around the route;
  days are 2, 3, 5, 7 or 10; "Wind only" replaces the separate choices.
  Typing a step length is gone: it is 3 h (AIFS 6 h).
- **Update** on a saved forecast. An older forecast goes only when the new
  one is saved, on the chart whole and has all of it.
- Plain words: short model names, "No internet", "ECMWF is not answering",
  "NOAA is busy", "This file is damaged", "Too big: zoom in".
- A server that says nothing is given up on after one time-out.
- A download the app was stopped in can be resumed, and the panel keeps the
  last area and model.
- A NOAA forecast across the date line keeps both sides. Everything but
  waves was lost east of 180°.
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
