use super::*;
use serde_json::json;

fn written(entry: &str, params: &str) -> Written {
    Written {
        entry: entry.parse().expect("an entry"),
        params: parse_params(params).expect("params"),
    }
}

#[test]
fn the_same_params_in_any_spelling_write_the_same_manifest() {
    let one = manifest(&written("sma.py:Sma", "fast=20,slow=50"), "3.11");
    let two = manifest(&written("sma.py:Sma", " slow = 50 , fast=20 "), "3.11");
    assert_eq!(one, two);
    assert_eq!(
        one,
        format!(
            "format = 1\nentry = \"sma.py:Sma\"\nengine = \"=={ENGINE_VERSION}\"\npython = \
             \"3.11\"\n\n[params]\nfast = 20\nslow = 50\n"
        )
    );
    assert!(!manifest(&written("sma.py:Sma", ""), "3.11").contains("[params]"));
}

#[test]
fn every_value_a_manifest_holds_reads_back_as_the_bundle_takes_it() {
    let params = r#"n=-7, ratio=0.1, big=1e20, tiny=1e-7, whole=2.0, on=true, name="a \"q\" \\ é	tab", levels=[1, 2.5, "x"], window={size=5, kind="ema"}, "odd key"=1, empty={}"#;
    let text = manifest(&written("sma.py:Sma", params), "3.11");
    let bundle = Bundle::from_files(
        [
            ("sma.py", "class Sma:\n    pass\n"),
            ("quantforge.toml", &text),
        ],
        &BundleLimits::default(),
    )
    .expect("a bundle");
    let read = serde_json::to_value(bundle.manifest().params()).expect("json");
    assert_eq!(
        read,
        json!({
            "n": -7, "ratio": 0.1, "big": 1e20, "tiny": 1e-7, "whole": 2.0, "on": true,
            "name": "a \"q\" \\ é\ttab", "levels": [1, 2.5, "x"],
            "window": {"size": 5, "kind": "ema"}, "odd key": 1, "empty": {}
        })
    );
}

#[test]
fn params_that_are_no_table_are_refused_saying_how_to_write_them() {
    for (text, reason) in [
        ("fast", "fast=20,slow=50"),
        ("fast=20,", "fast=20,slow=50"),
        ("a=1}\nb={", "it closes the table it belongs in"),
        ("name=sma", "fast=20,slow=50"),
        ("a=1,a=2", "fast=20,slow=50"),
    ] {
        let error = parse_params(text).expect_err("refused");
        assert!(error.to_string().contains(reason), "{text}: {error}");
    }
}

#[test]
fn a_value_no_manifest_holds_is_refused_by_the_bundle_check() {
    let root = tempfile::tempdir().expect("a directory");
    let file = root.path().join("sma.py");
    fs::write(&file, "class Sma:\n    pass\n").expect("a file");
    let error = Draft::read(&file, Some("sma.py:Sma"), Some("x=inf")).expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("a manifest's numbers are finite"),
        "{error}"
    );
    let error = Draft::read(&file, Some("sma.py:Sma"), Some("at=1979-05-27")).expect_err("refused");
    assert!(error.to_string().contains("TOML date or time"), "{error}");
}

#[test]
fn a_directory_with_a_manifest_is_bundled_as_it_is_and_takes_no_flags() {
    let root = tempfile::tempdir().expect("a directory");
    fs::write(root.path().join("sma.py"), "class Sma:\n    pass\n").expect("a file");
    let own = "format = 1\nentry = \"sma.py:Sma\"\nengine = \">=0.1.0\"\npython = \"3.12\"\n";
    fs::write(root.path().join(MANIFEST_FILE), own).expect("a manifest");
    let draft = Draft::read(root.path(), None, None).expect("a draft");
    assert_eq!(draft.entry(), "sma.py:Sma");
    let bundle = draft.bundle("3.99").expect("a bundle");
    assert_eq!(bundle.manifest().entry().to_string(), "sma.py:Sma");
    assert_eq!(bundle.manifest().python().to_string(), "3.12");
    let error = Draft::read(root.path(), Some("sma.py:Sma"), None).expect_err("an entry beside it");
    assert!(
        error.to_string().contains("leave out --entry and --params"),
        "{error}"
    );
}

#[test]
fn a_strategy_without_a_manifest_needs_an_entry_that_names_its_file() {
    let root = tempfile::tempdir().expect("a directory");
    let file = root.path().join("sma.py");
    fs::write(&file, "class Sma:\n    pass\n").expect("a file");
    let error = Draft::read(&file, None, None).expect_err("no entry");
    assert!(
        error
            .to_string()
            .starts_with("--entry must name the strategy, as in --entry sma.py:MyStrategy"),
        "{error}"
    );
    let error = Draft::read(&file, Some("other.py:Sma"), None).expect_err("another file");
    assert!(error.to_string().contains("other.py"), "{error}");
    let error = Draft::read(&file, Some("sma:Sma"), None).expect_err("no file");
    assert!(
        error.to_string().starts_with("--entry: invalid entry"),
        "{error}"
    );
    let draft = Draft::read(&file, Some("sma.py:Sma"), Some("fast=2")).expect("a draft");
    assert_eq!(draft.entry(), "sma.py:Sma");
    let bundle = draft.bundle("3.12").expect("a bundle");
    assert_eq!(bundle.manifest().python().to_string(), "3.12");
    assert_eq!(
        bundle.manifest().engine().to_string(),
        format!("=={ENGINE_VERSION}")
    );
}

/// What a bundle holds, each file's path with its text.
fn held(bundle: &Bundle) -> Vec<(String, String)> {
    bundle
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_string(),
                String::from_utf8_lossy(file.contents()).into_owned(),
            )
        })
        .collect()
}

// A strategy is read once. What a run is handed later is what was checked
// and named then, whatever has become of the path: a directory replaced
// while a live run's confirmation waits is not the strategy that runs.
#[test]
fn a_directory_changed_after_it_was_read_is_bundled_as_it_was_read() {
    let root = tempfile::tempdir().expect("a directory");
    fs::write(root.path().join("sma.py"), "class Sma:\n    pass\n").expect("a file");
    let own = "format = 1\nentry = \"sma.py:Sma\"\nengine = \">=0.1.0\"\npython = \"3.12\"\n";
    fs::write(root.path().join(MANIFEST_FILE), own).expect("a manifest");
    let draft = Draft::read(root.path(), None, None).expect("a draft");
    // The bundle is the one the directory makes as it stands.
    let read = draft.bundle("3.12").expect("a bundle");
    let stood = Bundle::from_dir(root.path(), &BundleLimits::default()).expect("the directory");
    assert_eq!(read.code_hash().to_string(), stood.code_hash().to_string());

    // Another strategy takes the directory's place: another file, other
    // code under the old name, and a manifest that names the new class.
    fs::write(
        root.path().join("sma.py"),
        "class Sma:\n    changed = True\n",
    )
    .expect("a file");
    fs::write(root.path().join("other.py"), "class Other:\n    pass\n").expect("a file");
    fs::write(
        root.path().join(MANIFEST_FILE),
        own.replace("sma.py:Sma", "other.py:Other"),
    )
    .expect("a manifest");
    let later = draft.bundle("3.12").expect("a bundle");
    assert_eq!(draft.entry(), "sma.py:Sma");
    assert_eq!(later.manifest().entry().to_string(), "sma.py:Sma");
    assert_eq!(later.code_hash().to_string(), read.code_hash().to_string());
    assert_eq!(
        held(&later),
        [
            (MANIFEST_FILE.to_string(), own.to_string()),
            ("sma.py".to_string(), "class Sma:\n    pass\n".to_string()),
        ]
    );
    // Read now, the directory is another bundle: the draft did not look.
    let now = Bundle::from_dir(root.path(), &BundleLimits::default()).expect("the directory");
    assert_ne!(now.code_hash().to_string(), read.code_hash().to_string());
}

#[test]
fn a_strategy_named_by_the_flags_is_bundled_as_it_was_read_whatever_becomes_of_its_path() {
    let root = tempfile::tempdir().expect("a directory");
    let dir = root.path().join("strategy");
    fs::create_dir(&dir).expect("a directory");
    fs::write(dir.join("sma.py"), "class Sma:\n    pass\n").expect("a file");
    fs::write(dir.join("helper.py"), "WINDOW = 3\n").expect("a file");
    let of_the_dir = Draft::read(&dir, Some("sma.py:Sma"), Some("fast=2")).expect("a draft");
    let of_the_file =
        Draft::read(&dir.join("sma.py"), Some("sma.py:Sma"), Some("fast=2")).expect("a draft");
    // As the directory and the flags make it, with the manifest written
    // for the runtime's Python.
    let flags = written("sma.py:Sma", "fast=2");
    let stood = Bundle::from_dir_with(
        &dir,
        [(MANIFEST_FILE, manifest(&flags, "3.12"))],
        &BundleLimits::default(),
    )
    .expect("the directory");
    let read = of_the_dir.bundle("3.12").expect("a bundle");
    assert_eq!(read.code_hash().to_string(), stood.code_hash().to_string());

    // The path is gone altogether: each draft still makes its bundle, of
    // the files it read, and for whichever Python runs it.
    fs::remove_dir_all(&dir).expect("removed");
    let later = of_the_dir.bundle("3.12").expect("a bundle");
    assert_eq!(later.code_hash().to_string(), read.code_hash().to_string());
    assert_eq!(
        held(&later)
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["helper.py", MANIFEST_FILE, "sma.py"]
    );
    let other_python = of_the_dir.bundle("3.13").expect("a bundle");
    assert_eq!(other_python.manifest().python().to_string(), "3.13");
    assert_ne!(
        other_python.code_hash().to_string(),
        read.code_hash().to_string()
    );
    let alone = of_the_file.bundle("3.12").expect("a bundle");
    assert_eq!(
        held(&alone)
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [MANIFEST_FILE, "sma.py"]
    );
    assert_eq!(
        (of_the_dir.entry(), of_the_file.entry()),
        ("sma.py:Sma", "sma.py:Sma")
    );
}
