<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Changelog

## Unreleased

- **Open file** no longer calls a very large file damaged, such as world-wide
  wind for many days. It says "Too much in this file" and to try a smaller
  area or fewer days. If part of it opens, it says the rest was left out for
  that reason. A download says the same.
- Another plugin, such as one that plans a route, can now offer a Weather
  download where it needs one. Nothing is downloaded until you press.
- A download that puts nothing on the chart, or no wind, now ends as not
  done, with "Saved, not on chart".
- "Up to date" also puts the saved forecast back on the chart if it had gone.
- Get forecast stays open until the forecast is on its way. With no internet
  it says so in the form and keeps what was chosen. If the form is still open
  after a download, another forecast can be got at once.
- Delete works again for a model saved for two or more areas. It said "Can't
  start".
- Shorter, clearer words in the model list, the panel, the job messages and
  the permission reasons. For example "Open file", "Forecast ended", "No
  forecast here. Get one" and "Still saving. Try again."
- Has its own icon in Dhruva: wind lines. Needs a Dhruva
  with dhruva-nav 4909dec or later; test builds before it say that the
  plugin file is not valid.
- Clearer words: "Along route" for "Around route", "air temperature" and
  "storm energy" in "Not shown", and a plainer line for GFS.
- **Get forecast** opens for the place on screen, not the last area. From
  "No forecast here" it does so also with an active route.
- Wind starts with colours under the barbs.
- One Weather panel: a row for each model you have, with **Update**, **Get
  another** and **Delete** under them. The "Which forecast" panel is gone,
  and the model button on the chart opens this one.
- A forecast that has run out stays in the list, with when it ended.
- Picking a model: a line on each says whose it is, how many days and how
  fine. The less used ones are behind **More models**.
- The button to get a forecast names the model and the size.
- A Wi-Fi sign-in page is named as that, not as a damaged file.
- A model saved for two areas says so, and Delete says it takes both.
- **Needs the newest Dhruva**: the plugin is 0.2.0 and uses plugin API
  0.2.0. Update the app and the plugin together.
- Buttons on the chart for what shows and which model. No need to open
  Layers.
- A shorter panel: the area is what the chart shows, or around the route;
  days are 2, 3, 5, 7 or 10; "Wind only" replaces the separate choices.
  Typing a step length is gone: it is 3 h (AIFS 6 h).
- **Update** for a saved forecast. An older forecast goes only when the new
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
