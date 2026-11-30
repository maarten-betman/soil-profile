//! The command line program on the example site.

use std::path::PathBuf;
use std::process::{Command, Output};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_soil-profile"))
}

fn site() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/site")
        .to_string_lossy()
        .into_owned()
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("soil-profile-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Rows of the overview that start with a sounding of the example site.
fn rows(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .filter(|l| l.starts_with("CPT-"))
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect()
}

#[test]
fn folder_gives_an_overview_with_positions() {
    let text = stdout(&bin().arg(site()).output().unwrap());
    let rows = rows(&text);
    assert_eq!(rows.len(), 5);
    // CPT-03 is at RD 150042, 410003, which is 51.678803 N, 5.315519 E
    // (PROJ gives 51.67880, 5.31552).
    let r = &rows[2];
    assert_eq!(
        (r[0].as_str(), r[1].as_str(), r[2].as_str()),
        ("CPT-03", "150042.0", "410003.0")
    );
    assert!((r[3].parse::<f64>().unwrap() - 51.67880).abs() < 1e-5);
    assert!((r[4].parse::<f64>().unwrap() - 5.31552).abs() < 1e-5);
}

#[test]
fn near_sorts_by_distance_and_keeps_the_radius() {
    let text = stdout(
        &bin()
            .args([&site(), "--near", "150040,410000", "--radius", "60"])
            .output()
            .unwrap(),
    );
    let rows = rows(&text);
    let names: Vec<&str> = rows.iter().map(|r| r[0].as_str()).collect();
    assert_eq!(names, ["CPT-03", "CPT-02", "CPT-04"]);
    // CPT-03 lies 2 m east and 3 m north of the point: sqrt(13) = 3.6 m.
    assert_eq!(rows[0][9], "3.6");
}

#[test]
fn section_line_through_two_soundings_puts_them_on_it() {
    // From CPT-01 to CPT-05: both at offset 0, sqrt(191^2 + 48^2) = 196.9 m apart.
    let text = stdout(
        &bin()
            .args([
                &site(),
                "--section",
                "149950,409982;150141,410030",
                "--section-width",
                "1",
            ])
            .output()
            .unwrap(),
    );
    let rows = rows(&text);
    assert_eq!(
        rows.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(),
        ["CPT-01", "CPT-05"]
    );
    assert_eq!((rows[0][9].as_str(), rows[0][10].as_str()), ("0.0", "0.0"));
    assert_eq!(
        (rows[1][9].as_str(), rows[1][10].as_str()),
        ("196.9", "0.0")
    );
}

#[test]
fn database_gives_the_same_overview_as_the_files() {
    let dir = scratch("db");
    let db = dir.join("db").to_string_lossy().into_owned();
    let import = stdout(&bin().args([&site(), "--db", &db]).output().unwrap());
    assert!(
        import.contains("5 added, 0 replaced, 5 soundings in total"),
        "{import}"
    );
    let again = stdout(&bin().args([&site(), "--db", &db]).output().unwrap());
    assert!(
        again.contains("0 added, 5 replaced, 5 soundings in total"),
        "{again}"
    );
    let from_files = stdout(&bin().arg(site()).output().unwrap());
    let from_db = stdout(&bin().args(["--db", &db]).output().unwrap());
    assert_eq!(rows(&from_files), rows(&from_db));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn geojson_has_a_point_per_sounding_and_the_section_line() {
    let dir = scratch("geojson");
    let file = dir.join("site.geojson");
    stdout(
        &bin()
            .args([
                &site(),
                "--section",
                "149940,409985;150150,410030",
                "--geojson",
                file.to_str().unwrap(),
            ])
            .output()
            .unwrap(),
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let features = json["features"].as_array().unwrap();
    let kinds: Vec<&str> = features
        .iter()
        .map(|f| f["geometry"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["Point", "Point", "Point", "Point", "Point", "LineString"]
    );
    assert_eq!(features[0]["properties"]["id"], "CPT-01");
    assert!(
        features[0]["properties"]["layers"]
            .as_array()
            .unwrap()
            .len()
            >= 5
    );
    let _ = std::fs::remove_dir_all(dir);
}
