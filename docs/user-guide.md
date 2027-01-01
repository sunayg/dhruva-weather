<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Weather plugin: user guide

Wind, gusts, pressure, waves, rain and currents on the Dhruva chart. Open
source, GPL-3.0-or-later.

> **Not for primary navigation.** Forecasts are models, not observations.
> They can be wrong or late. Carry official forecasts and keep a proper
> watch.

## Install

1. Get `org.dhruva.weather-<version>.dhruvaplugin` from the
   [releases page](https://github.com/sunayg/dhruva-weather/releases).
2. In Dhruva: **Settings → Plugins → Install a plugin**, pick the file.
3. Check the permissions on the install screen, then **Install**.

The package is signed by the Dhruva project. The install screen says so.

## The panel

Open **Menu → Weather**, or tap the model button on the chart. With
nothing saved it is the form for getting a forecast:

- **Area**: what the chart shows (move or zoom the chart to choose it).
  With an active route you can pick **Along route** instead.
- **Model**: the row says which one is picked. Tap it for the list, with a
  line on each: whose it is, how many days and how fine. **More models**
  shows the finer and the less used ones.
- **Days ahead**.
- **Wind only** (GFS) makes it smaller, for a slow link.
- **Open file**: use a GRIB file you already have. It works
  offline.
- **Get GFS, 3 MB** (the model and the size): it asks again above 10 MB.
  The button is grey, with the reason under it, when it can't work: "Set
  area", or "Too big: zoom in" (a download is kept up to 48 MB).
  Everything that starts a job is grey ("Wait, or cancel first") while one
  runs.

Once a forecast is saved the panel lists what you have, one row for each
model, the one on the chart ticked. A row says how old the forecast is
(counted from when it was made, not from the download), when it ends, and
"2 areas" when there are several. Tap a row to show that model.

- **Update** gets the newest run of that model for the same area, days and
  contents. The old one is deleted only when the new one is saved and on
  the chart whole, and has all the old one had. If the download fails or is
  stopped, the old one stays. The same happens when you get a forecast that
  covers an older one of the same model.
- **Get another** opens the form again.
- **Delete** asks first, and removes all saved forecasts of that model.

A forecast that has run out stays in the list, with "Forecast ended" and the time.

When something goes wrong the panel says so in a few words: "No
internet", "NOAA is not answering", "NOAA is busy. Try again in a few
minutes", "NOAA has a fault. Try later, or another model" or "The file
from NOAA is damaged".

"Can't reach NOAA" or "NOAA sent a web page, not a forecast" often means
the Wi-Fi wants a sign-in first, as in many marinas. Open a web browser,
sign in, then try again.

If the app is closed or stopped during a download, the panel comes back
with the same area and model and a **Resume** button. Resume fetches only
what is missing.

Close the panel while a download runs and a small chip on the chart keeps
the progress, with **Cancel**. When it ends it says the result ("GFS
06Z ready", "Stopped: 12 of 41 steps") or, in a few words, why it failed
("No connection to NOAA"). Tap it for the whole reason in the panel.

A file with more than the plugin shows lists the rest as "Not shown:
air temperature, humidity, other (3)".

## From another plugin

Another plugin, such as one that plans a route, may need a forecast. It can
then list what Weather can get: the model, how many days, and the size. It
is downloaded only when you press there, as a download of your own: the same
progress chip and Cancel, and it shows on the chart.

## On the chart

With a forecast saved, two buttons sit on the chart.

- **What shows** (for example "Wind" or "Waves"): pick wind, gusts, waves,
  rain, pressure or currents. The list shows the value in the middle of
  the chart. Wind shows as colours with barbs; pick **Barbs** for barbs
  alone. **Add pressure lines** draws them on top. **Layers** has one switch for
  all of Weather.
- **The model** (for example "GFS, 6 h"): the model and how old its run
  is, with the age shown only after 24 hours. It opens the panel above.
  With several areas of one model, the age is that of the oldest one still
  drawn, and **Update** refreshes that one first.

Where the chart is outside every saved forecast, a third button says "No
forecast here. Get one". It opens for what is on screen, also while you follow
a route; "Along route" is still there to pick.

## Sources

| Source | Models | Licence line |
|---|---|---|
| NOAA (the default) | GFS 0.25°, GFS-Wave 0.25° | NOAA |
| grib.bosun.io, a community server, best effort | ECMWF IFS 0.25°, 0.1° | ECMWF IFS, CC BY 4.0 |
| | ECMWF AIFS 0.25° | ECMWF AIFS, CC BY 4.0 |
| | DWD ICON 0.25°, 0.125° | DWD ICON, CC BY 4.0 |
| | ECCC GDPS 0.15° | Contains information licensed under the Data Server End-use Licence of Environment and Climate Change Canada |
| | Météo-France ARPEGE 0.25° | Météo-France, Licence Ouverte 2.0 |
| | NOAA RTOFS 0.25°, 0.1° (currents) | NOAA |
| | Copernicus SMOC 1/12° (currents) | Generated using E.U. Copernicus Marine Service Information |

GFS always comes from NOAA. If grib.bosun.io is down or refuses a
request, the panel offers **Use NOAA GFS**.

## Privacy

- **grib.bosun.io sees the area you ask for**, with the model and the
  days, and your address, as any web server does. NOAA sees the same.
- The plugin never asks for the boat's position. The area comes from the
  active route or from the area you pick.
- Nothing is sent when you open a file.

## Updates

New versions are new files on the releases page. Install the new file
over the old one.
