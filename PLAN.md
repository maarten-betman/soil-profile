# Implementation plan

Work packages for `soil-profile`. `CLAUDE.md` holds the conventions.

## Current state

Split off from the first version of cpt-interp, working as it did
there (20 Rust tests):

- Locations from the soundings, RD New to WGS84
- Queries: near a point within a radius, the nearest N, inside a box
- A section line as a polyline: the soundings within a width projected
  onto it, with chainage and offset
- Layers of neighbouring soundings connected (dynamic programming),
  with layers that join and layers that pinch out
- A Parquet store of raw soundings (polars), import with replace,
  selection before the readings are read; interpreted readings and
  layers as Parquet
- GeoJSON of the soundings with their layers, and of the section line
- A local web UI: map, soundings list, section line drawn on the map,
  cross-section with connected layers, log, chart and layer table of
  one sounding, the store

Known gaps, in order of weight:

- **It does not yet produce what it is for.** There is no output that
  isotache1d or slipplane2d can read: no layer base polylines, no
  soils. See WP2.
- **Only soundings interpreted by cpt-interp can be a vertical.** No
  boreholes, no layers given by hand.
- **The correlation has been tried on one synthetic site.** Its
  weights are guesses.
- **The server stall** (convention 7) has a workaround, not a cause.
- No real GEF file and no real site has been through it.
- The command line is one flat list of options, without `check`, and
  several refusals are plain strings rather than a typed error.
- The UI is one file of 900 lines without tests of its own; it was
  checked by driving it in a headless browser, and those scripts are
  not in the repository.
- The map background comes from the public OpenStreetMap tile servers,
  which are for light use.

## Open decisions

For the owner. The recommendation is in use until answered.

1. **Name.** Answered: `soil-profile`, the name of the repository the
   owner made; crates `soil-profile`, `soil-profile-store`,
   `soil-profile-cli`, binary `soil-profile`.
2. **Does the web UI stay here?** It is the largest part and the least
   like the other packages. Recommended: yes for now, in the command
   line crate, and out into a crate of its own (`crates/ui`) in WP4.
3. **Licence.** MIT, as the others.
4. **Store.** Parquet through polars is a heavy dependency for what is
   two small tables. It stays because the owner asked for it; DuckDB
   or plain Arrow would be lighter. Not recommended to change now.

## WP0 Baseline and guard rails

What the other packages did first and this one inherited half-done.

- An error type in `crates/core` (`Error::InvalidInput`), and `Result`
  from `section_along_line`, `correlate` and the filter for input that
  makes no sense (a line of one point, a negative width, a layer with
  its base above its top, NaN)
- `crates/core/tests/validation.rs`, one test per rule
- The command line as subcommands (`overview`, `section`, `import`,
  `export`, `serve`, `check`), `check` refusing what a run refuses
- One entry per refused argument in the CLI tests
- The browser checks as a script in the repository (Playwright), run
  by hand and named in `CLAUDE.md`; they are not part of `cargo test`
- Find the cause of the server stall or replace the HTTP library

Tests: as listed; the existing 20 keep passing.

## WP1 A vertical is not only a CPT

A plain type for a vertical in `crates/core`: location, ground level,
layers with top, base, a soil name and optional values. Sources: a
sounding through cpt-interp (its WP6 file or the crate), a borehole
description, a table typed by hand (TOML). The section and the
correlation work on this type only. Soil names replace zone numbers
as what is matched, with Ic as one optional value.

Tests: a section from mixed sources; the cpt-interp route gives what
it gives today.

## WP2 Layers of a section as geometry

The reason for the package. From a section line and its correlated
verticals:

- layer boundaries as polylines in (chainage, level), one base
  polyline per layer from the first vertical to the last, with layers
  that pinch out ending at zero thickness;
- a soil per layer, with the parameters cpt-interp could estimate and
  a clear mark on those it could not (the compression parameters and
  the strength ratios);
- written as the `[[soil]]` and `[[layer]]` tables of an isotache1d
  case file and as the geometry of a slipplane2d case file. Both
  formats are in those repositories (`docs/guide/case-file.md`); read
  them before writing, and hold the output with a test that runs
  `isotache check` and `slipplane check` on it where those programs
  are at hand.

The result is a starting point for the engineer to edit, not a model.

Tests: polylines against a hand-made section of three verticals; the
written files accepted by both programs.

## WP3 Correlation worth trusting

- The weights of `Params` as input
- Markers the user sets: "this layer in A is that layer in B", which
  the alignment must honour
- Real sections with a published geological interpretation to compare
  with; state per section where the automatic result differs
- An alternative that matches by level only, as a baseline

## WP4 The UI as its own part

- `crates/ui` with the server and the page; the command line crate
  without tiny_http
- `--host` to listen on another address, and a Dockerfile, for a
  shared instance behind a sign-in (the server has none of its own)
- The page in more than one file, still without a build step
- A tile source that may be used for more than light use

## WP5 Store

- GeoParquet metadata on the soundings table, so that QGIS reads it
  as a layer
- A lock file, so that two imports cannot interleave
- Other coordinate systems than RD for the map (Belgian Lambert,
  UTM), or PROJ behind a feature

## Order and dependencies

WP0 first. WP1 before WP2. WP2 needs cpt-interp WP6 (what a sounding
hands over) and is the first thing here that the other two packages
can use. WP3 needs real sections from the owner. WP4 and WP5 are
independent.
