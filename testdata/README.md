<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Test data

Each fixture, where it came from, and its licence.

| File | Source | Licence |
|---|---|---|
| `nomads_gfs_f024_10x10.grb2` | NOAA NOMADS GFS 0.25° filter, run 2026-12-21 00z, forecast hour 24, 10°×10° box (40–50°N, 10°W–0°). Five GRIB2 messages with simple packing (template 5.0): PRMSL, UGRD and VGRD at 10 m, and APCP for 18–24 h and 0–24 h. 12 KB. | NOAA, US government data (public domain) |

## How `nomads_gfs_f024_10x10.grb2` was fetched

One request, no repeats:

```
https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl
  ?dir=%2Fgfs.YYYYMMDD%2F00%2Fatmos&file=gfs.t00z.pgrb2.0p25.f024
  &var_UGRD=on&var_VGRD=on&var_PRMSL=on&var_APCP=on
  &lev_10_m_above_ground=on&lev_mean_sea_level=on&lev_surface=on
  &subregion=&leftlon=-10&rightlon=0&toplat=50&bottomlat=40
```

with `YYYYMMDD` = 20261221. The reply starts with `GRIB`.
