//! `names metadata`: the identifier inventory, the candidate name file and the
//! coverage they measure together. The inventory is written by hand here so a
//! test does not depend on a game installation.

mod common;

use std::path::Path;

use common::lforge;
use serde_json::Value;

const POSITION: u32 = 0x0c92_8991;
const KEY: u32 = 0x6098_a50e;
/// `aqaa` and `elue` are a constructed 32-bit collision.
const COLLISION: u32 = 0x18be_d31f;

fn json(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn inventory(dir: &Path) -> std::path::PathBuf {
    let document = serde_json::json!({
        "schema": "leonida-forge.metadata-identifiers/1",
        "domain": "metadata32",
        "documents": 2,
        "occurrences": 8,
        "distinct": 3,
        "identifiers": [
            { "hash": format!("0x{POSITION:08X}"), "categories": { "field": 5 } },
            { "hash": format!("0x{KEY:08X}"), "categories": { "field": 2 } },
            { "hash": format!("0x{COLLISION:08X}"), "categories": { "enum-member": 1 } },
        ],
    });
    let path = dir.join("inventory.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    path
}

#[test]
fn coverage_separates_a_candidate_from_a_verified_identity() {
    let dir = tempfile::tempdir().unwrap();
    let inventory = inventory(dir.path());
    let names = dir.path().join("names.txt");
    std::fs::write(
        &names,
        "# leonida-forge-schema-names: 1\n# domain: metadata32\n\
         0x0C928991\tPosition\tdictionary\n\
         0x6098A50E\tKey\tadjudicated\tthe value table orders it first\n\
         0x18BED31F\taqaa\tdictionary\n\
         0x18BED31F\telue\texecutable\n",
    )
    .unwrap();
    let summary = json(&lforge(&[
        "debug",
        "names",
        "metadata",
        "coverage",
        "--inventory",
        inventory.to_str().unwrap(),
        "--names",
        names.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(summary["inventory"]["distinct"], 3);
    assert_eq!(summary["statuses"]["unique"]["distinct"], 1);
    assert_eq!(summary["statuses"]["ambiguous"]["distinct"], 1);
    assert_eq!(summary["statuses"]["verified"]["distinct"], 1);
    assert_eq!(summary["statuses"]["unresolved"]["distinct"], 0);
    // Three identifiers named over eight occurrences.
    assert_eq!(summary["statuses"]["unique"]["occurrences"], 5);
    assert_eq!(summary["statuses"]["verified"]["occurrences"], 2);
    assert_eq!(summary["statuses"]["ambiguous"]["occurrences"], 1);
    assert_eq!(summary["coverage"]["byDistinct"], 1.0);
}

#[test]
fn build_keeps_only_the_names_the_inventory_holds() {
    let dir = tempfile::tempdir().unwrap();
    let inventory = inventory(dir.path());
    let dictionary = dir.path().join("dictionary.txt");
    std::fs::write(&dictionary, "Position\nKey\nChevrolet\n").unwrap();
    let output = dir.path().join("schema-names.txt");
    let summary = json(&lforge(&[
        "debug",
        "names",
        "metadata",
        "build",
        "--inventory",
        inventory.to_str().unwrap(),
        "--dictionary",
        dictionary.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--json",
    ]));
    let text = std::fs::read_to_string(&output).unwrap();
    assert!(text.starts_with("# leonida-forge-schema-names: 1\n# domain: metadata32\n"));
    assert!(text.contains("0x0C928991\tPosition\tdictionary"));
    assert!(text.contains("0x6098A50E\tKey\tdictionary"));
    // A text that names nothing in this corpus is never a candidate for it.
    assert!(!text.contains("Chevrolet"));
    assert_eq!(summary["contributions"][0]["source"], "dictionary");
    assert_eq!(summary["contributions"][0]["first"], 2);
    assert_eq!(summary["statuses"]["unresolved"]["distinct"], 1);
}

#[test]
fn an_inventory_of_another_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory.json");
    std::fs::write(&path, br#"{"schema":"other/1","identifiers":[]}"#).unwrap();
    let output = lforge(&[
        "debug",
        "names",
        "metadata",
        "coverage",
        "--inventory",
        path.to_str().unwrap(),
        "--json",
    ]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("this build reads"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_inventory_of_another_domain_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory.json");
    let document = serde_json::json!({
        "schema": "leonida-forge.metadata-identifiers/1",
        "domain": "key32",
        "identifiers": [],
    });
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let output = lforge(&[
        "debug",
        "names",
        "metadata",
        "coverage",
        "--inventory",
        path.to_str().unwrap(),
        "--json",
    ]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("this build reads metadata32"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_name_file_with_a_comment_above_its_declaration_is_still_a_schema_file() {
    let dir = tempfile::tempdir().unwrap();
    let inventory = inventory(dir.path());
    let names = dir.path().join("names.txt");
    // A reader that looks only for the declaration as the first line would
    // take this for an archive name table and apply none of it.
    std::fs::write(
        &names,
        "# written by hand\n\n# leonida-forge-schema-names: 1\n# domain: metadata32\n\
         0x0C928991\tPosition\tdictionary\n",
    )
    .unwrap();
    let summary = json(&lforge(&[
        "debug",
        "names",
        "metadata",
        "coverage",
        "--inventory",
        inventory.to_str().unwrap(),
        "--names",
        names.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(summary["statuses"]["unique"]["distinct"], 1);
}

#[test]
fn a_seed_runs_when_its_source_is_selected_and_is_refused_when_it_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let inventory = inventory(dir.path());
    let seed = dir.path().join("seed.txt");
    std::fs::write(
        &seed,
        "# leonida-forge-schema-names: 1\n# domain: metadata32\n\
         0x0C928991\tPosition\tadjudicated\tthe value table orders it first\n",
    )
    .unwrap();
    let output_file = dir.path().join("schema-names.txt");
    // A seed that no source selects would otherwise be read by nothing.
    let refused = lforge(&[
        "debug",
        "names",
        "metadata",
        "build",
        "--inventory",
        inventory.to_str().unwrap(),
        "--seed",
        seed.to_str().unwrap(),
        "--output",
        output_file.to_str().unwrap(),
        "--json",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("needs 'seeded' in --sources"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let summary = json(&lforge(&[
        "debug",
        "names",
        "metadata",
        "build",
        "--inventory",
        inventory.to_str().unwrap(),
        "--seed",
        seed.to_str().unwrap(),
        "--sources",
        "seeded",
        "--output",
        output_file.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(summary["statuses"]["verified"]["distinct"], 1);
    assert!(
        std::fs::read_to_string(&output_file)
            .unwrap()
            .contains("0x0C928991\tPosition\tadjudicated\tthe value table orders it first")
    );
}
