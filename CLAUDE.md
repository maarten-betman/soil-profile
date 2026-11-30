# soil-profile

Soundings in space, in Rust: where they are, which of them lie along a
section line, how their layers connect between neighbours, a Parquet
store for a site, and a local web UI with a map and a cross-section.
The interpretation of a single sounding is not here: that is
[cpt-interp](https://github.com/maarten-betman/cpt-interp), which this
package depends on. The dependency goes one way only.

The purpose it is heading for: the layers of a cross-section as base
polylines with a soil per layer, which is the geometry a case file of
isotache1d and of slipplane2d starts from. That is not built yet (WP2).

The roadmap is in `PLAN.md`. Work through it one work package at a time.

**Status:** this is the code that was split off from the first version
of cpt-interp, working as it did there, with its tests. It has not yet
had the baseline work package the other packages started with: see
WP0 in `PLAN.md` before adding features.

## Commands

```
cargo test --release                              # must pass before and after every change
cargo run --release -- examples/site              # overview of the example site
cargo run --release -- examples/site --near 150040,410000 --radius 60
cargo run --release -- examples/site --section "149940,409985;150150,410030" --section-width 8
cargo run --release -- examples/site --geojson out/site.geojson
cargo run --release -- examples/site --db out/db  # add the soundings to a store
cargo run --release -- --db out/db --parquet-out out/results   # interpreted readings and layers
cargo run --release -- --serve --db out/db        # web UI on http://127.0.0.1:8080
cargo clippy --workspace --all-targets -- -D warnings
```

The first build compiles polars and takes several minutes.

`cpt-interp` is a git dependency on a commit, as slipplane2d has on
isotache1d (`crates/store/Cargo.toml` and `crates/cli/Cargo.toml`, the
same commit in both). To use a newer cpt-interp, change the commit in
both and run the tests.

## Layout

Cargo workspace.

- `crates/core` (`soil-profile`): geometry and correlation, no
  third-party dependencies and no dependency on cpt-interp
  - `src/geo.rs`      `Location` (GEF coordinate system code, x, y),
    `rd_to_wgs84`, `SpatialFilter` (near a point within a radius, the
    nearest N, inside a box), `project_onto_polyline`,
    `section_along_line`
  - `src/correlate.rs` layers of two neighbouring verticals aligned top
    to bottom (`align`) and laid out as bands (`correlate`); `Span`,
    `Params`, `Band`
- `crates/store` (`soil-profile-store`): the Parquet store; polars lives
  here
  - `src/lib.rs`      `Store` (`import`, `list`, `readings`, `load`),
    `write_interpreted` (`points.parquet`, `layers.parquet`),
    `location_of` (the one place where the location type of cpt-interp
    becomes the one of this package)
- `crates/cli` (`soil-profile-cli`, binary `soil-profile`): clap,
  serde_json and tiny_http live here
  - `src/main.rs`     the command line: soundings from files or from
    the store, selection, section line, overview, GeoJSON, Parquet
    export
  - `src/server.rs`   the local web server: the page, the example site,
    `/api/interpret`, `/api/correlate`, `/api/db`, `/api/db/import`
  - `src/ui.html`     the whole page: map (Leaflet), soundings list,
    section line drawing, cross-section with connected layers, the log
    and chart of one sounding, the layer table. Plain JavaScript, no
    build step
  - `vendor/`         Leaflet 1.9.4 (BSD 2-Clause), built into the
    binary; `LEAFLET-LICENSE`
  - `tests/cli.rs`    the example site: overview with positions, a
    query by distance, a section line, the store against the files,
    GeoJSON
- `examples/site/`: five synthetic soundings along a line near RD
  150000, 410000, with layers that dip to the east and a sand lens in
  the middle three; built into the binary as the example of the UI
- `.github/workflows/rust.yml`: tests and clippy

## Units

m, kPa, kN/m3, as cpt-interp. Coordinates are those of the file (metres
in RD); latitude and longitude in degrees, WGS84. Along a section:
chainage in m from the first point of the line; offset in m, positive
to the left of the direction of the line. In `correlate`, positions
are measured downwards from a datum the caller chooses (depth minus
ground level in the UI).

## Conventions that must not change silently

0. **Coordinate systems.** GEF `#XYID` code 31000 is RD New
   (EPSG:28992). Only RD is converted to WGS84, and only inside
   x -7 000 to 300 000, y 289 000 to 629 000; any other location has
   no latitude and longitude and is left off maps and out of GeoJSON.
   The conversion is the polynomial of Schreutelkamp and Strang van
   Hees (2001); a test holds it within 1e-5 degrees (1 m) of PROJ at
   six points. It is for plotting, not for surveying. Distances and
   queries use the file coordinates as they are, and are refused
   between different coordinate systems (`Location::distance`).
1. **Spatial filter.** A sounding without a location never passes an
   active filter. With a point, results are sorted nearest first and
   `nearest` cuts after sorting; a box is inclusive on its edges.
2. **Projection onto a section line.** A point projects at right
   angles onto the nearest leg of the polyline, the first leg when two
   are equally near. Beyond an end of the line it projects onto the
   end point, so its offset there is its distance to that point. A
   point on the line has offset 0 and counts as left. A sounding is
   in the section when its offset is at most the width, inclusive.
3. **Correlation of layers** (`correlate.rs`). Dynamic programming
   over two stacks, top to bottom. Costs (`Params::default`): matching
   two layers `|dIc| + 0.15` per metre of separation in level (zero
   while they overlap), never when `|dIc| > 0.6`; a layer without a
   partner `0.5 + 0.15` per metre of its thickness; joining a layer to
   one that already has a partner the matching cost plus 0.2. A layer
   joined to several partners is divided among them in proportion to
   the partners' thicknesses. Bands tile both stacks from the top of
   the first layer to the base of the last. These weights were chosen
   by reasoning and tried on the example site only.
4. **A correlation is an interpretation.** Whatever shows connected
   layers says so. Nothing is known between two verticals.
5. **Store.** `soundings.parquet` and `readings.parquet`, joined on
   `id`; raw readings only, in kPa and m. The id is the test id of the
   file, else the file name without extension. An import replaces a
   stored sounding with the same id; of two with the same id in one
   import the last wins. Both files are rewritten: written next to the
   old file and renamed over it, readings first. There is no locking
   between processes. The interpretation is never stored; it is
   computed again from the settings of the run.
6. **Section in the UI.** Without a drawn line: the ticked soundings
   ordered along the principal axis of their positions, west to east,
   chainage the sum of the distances between neighbours. With a drawn
   line: convention 2, with the line and the soundings in a local
   metric system on the WGS84 ellipsoid around the first sounding.
   The command line works in grid coordinates; the two differ by about
   0.01 %.
7. **Server.** Listens on 127.0.0.1 only and has no sign-in. The page
   sends one request at a time, with a time-out of 15 s and one retry:
   with several at once, a request sometimes got no answer just after
   the server started. The cause is not found (see `PLAN.md`); do not
   go back to parallel requests without finding it.

## Branches

As cpt-interp: named after the work, lower case with hyphens, one work
package or one fix per branch, no generated names.

## Rules for changes

- Every new feature needs a test against a closed form, a calculation
  by hand or an independent calculation, not only a regression number.
- If a verification test fails, the change is wrong; do not loosen the
  tolerance.
- `crates/core` stays free of third-party dependencies and of
  cpt-interp. What it needs from a sounding it takes as its own plain
  types (`Location`, `Span`).
- No `unwrap()`/`panic!` on user input, in the command line and in the
  server alike: a request with bad input gets status 400 and a message.
- The interpretation of a sounding is not changed here. A correlation,
  a unit weight or a zone belongs in cpt-interp.
- The soundings in `examples/` are synthetic, not site data.
- Files of other programs that carry no licence are not committed.
