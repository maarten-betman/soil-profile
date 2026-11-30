# soil-profile

Soundings in space: an overview of a site, queries by distance, a
section line with the soundings projected onto it, layers connected
between neighbouring soundings, a Parquet store, GeoJSON, and a local
web UI with a map and a cross-section.

The soundings are read and interpreted by
[cpt-interp](https://github.com/maarten-betman/cpt-interp).

**State:** split off from the first version of cpt-interp and working
as it did there. It does not yet write geometry for isotache1d or
slipplane2d, which is what it is meant for. See `PLAN.md`.

## Use

```
cargo build --release          # the first build takes several minutes (polars)
soil-profile examples/site                                   # overview
soil-profile examples/site --near 150040,410000 --radius 60  # nearest first
soil-profile examples/site --bbox 149980,409990,150100,410010
soil-profile examples/site --section "149940,409985;150150,410030" --section-width 8
soil-profile examples/site --geojson site.geojson
soil-profile examples/site --db cptdb                        # add to the store
soil-profile --db cptdb --parquet-out results                # points.parquet, layers.parquet
soil-profile --serve --db cptdb                              # http://127.0.0.1:8080
```

The interpretation settings of cpt-interp (`--gwl`, `--nkt`,
`--area-ratio`, `--min-thickness`, `--zones`, `--method`) are accepted
too.

## Section line

A polyline in the coordinates of the files, with bends if you like.
Every sounding within `--section-width` of it is projected at right
angles onto the nearest leg and listed along the line with its chainage
and its offset, L or R of the direction of the line. Beyond an end of
the line a sounding projects onto the end point.

## Store

`--db` names a folder with two Parquet tables, read and written with
polars:

| File | One row per | Columns |
|---|---|---|
| `soundings.parquet` | sounding | id, file, crs_code, x, y, lat, lon, ground_level, pre_excavation, groundwater_depth, n_readings, depth_end, skipped_rows |
| `readings.parquet` | reading | id, depth_m, qc_kpa, fs_kpa, u2_kpa |

With input files they are imported, and a sounding with an id that is
already stored replaces it. Without input files the store is the input.
Only raw readings are stored; `--parquet-out` writes the interpretation
of a run. An import rewrites both files and there is no locking, so one
writer at a time.

## Web UI

`--serve` opens a page on localhost: the soundings on a map, a list, a
cross-section and the log of one sounding. Draw a section line on the
map and the cross-section follows it. Layers of neighbouring soundings
are connected automatically, which is an interpretation: nothing was
measured between them. The background map needs internet.

The server listens on localhost only and has no sign-in.

## Limitations

- Only RD New coordinates are converted to latitude and longitude.
- The correlation of layers was tried on a synthetic site only.
- No output yet for isotache1d or slipplane2d.

## Third-party

The web UI embeds Leaflet 1.9.4 (BSD 2-Clause,
`crates/cli/vendor/LEAFLET-LICENSE`). Map data and tiles: OpenStreetMap
contributors.

## Licence

MIT.
