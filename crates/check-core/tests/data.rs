use std::collections::HashMap;

use check_core::modules::MemFiles;
use check_core::{Outcome, Report, check_data};

const SCHEMA: &str = "namespace game

class Spawn(x: Float, y: Float = 0.0)

class Level {
  let name: String
  let spawn: Spawn
  let music: String? = None
  let lives: Int = 3
  var title = \"\"
  init {
    if this.lives < 1 { panic(\"no lives\") }
    this.title = \"Level {this.name}\"
  }
}
";

fn load(path: &str, text: &str) -> Result<String, Report> {
    let files = MemFiles(HashMap::from([(
        "game/game.check".to_string(),
        SCHEMA.to_string(),
    )]));
    check_data(&files, "game/", "level", path, text, "game.Level").map(|(value, _)| value.code())
}

fn loaded(path: &str, text: &str) -> String {
    match load(path, text) {
        Ok(code) => code,
        Err(report) => panic!(
            "{path} didn't load: {:?}",
            (report.diagnostics.iter())
                .map(|d| d.code.to_string())
                .collect::<Vec<_>>()
        ),
    }
}

#[test]
fn a_file_gets_its_class_defaults_and_runs_init() {
    assert_eq!(
        loaded("level.con", "name = \"One\"\nspawn = (x = 1.5)"),
        "game.Level(name = \"One\", spawn = game.Spawn(x = 1.5, y = 0.0), music = None, lives = 3, title = \"Level One\")"
    );
}

#[test]
fn a_whole_number_fills_a_float_field() {
    let con = loaded("level.con", "name = \"One\"\nspawn = (x = 2, y = -1)");
    assert!(con.contains("Spawn(x = 2.0, y = -1.0)"), "{con}");
    let json = loaded(
        "level.json",
        "{\"name\": \"One\", \"spawn\": {\"x\": 2, \"y\": -1}}",
    );
    assert!(json.contains("Spawn(x = 2.0, y = -1.0)"), "{json}");
}

#[test]
fn a_plain_value_fills_an_optional_field_as_some() {
    let con = loaded(
        "level.con",
        "name = \"One\"\nspawn = (x = 0.0)\nmusic = \"calm\"",
    );
    assert!(con.contains("music = Some(\"calm\")"), "{con}");
    let json = loaded(
        "level.json",
        "{\"name\": \"One\", \"spawn\": {\"x\": 0}, \"music\": \"calm\"}",
    );
    assert!(json.contains("music = Some(\"calm\")"), "{json}");
    let null = loaded(
        "level.json",
        "{\"name\": \"One\", \"spawn\": {\"x\": 0}, \"music\": null}",
    );
    assert!(null.contains("music = None"), "{null}");
}

#[test]
fn a_panic_while_loading_comes_back_as_an_error() {
    let report =
        load("level.con", "name = \"One\"\nspawn = (x = 0.0)\nlives = 0").expect_err("init panics");
    assert!(
        matches!(report.outcome, Outcome::Panicked(code) if code.to_string() == "panic_called")
    );
    let text = report.panic_text.expect("the panic's text");
    assert!(text.contains("no lives"), "{text}");
}
