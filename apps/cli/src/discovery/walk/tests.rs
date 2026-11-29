use std::sync::atomic::AtomicBool;

use super::*;

fn touch(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, b"x").unwrap();
    path
}

#[test]
fn discovers_every_file_recursively_in_sorted_order() {
    let temp = tempfile::tempdir().unwrap();
    touch(temp.path(), "b.rpf");
    touch(temp.path(), "a.zip");
    touch(temp.path(), "nested/c.rpf");
    touch(temp.path(), "nested/deeper/d.rpf");
    touch(temp.path(), "notes.txt");
    let (files, truncated) = discover_roots(temp.path(), 8, 100, &AtomicBool::new(false)).unwrap();
    assert!(!truncated);
    let names: Vec<String> = files
        .iter()
        .map(|path| {
            path.strip_prefix(temp.path())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    // A file with no archive extension is a source too: the extension is not a
    // filter, so nothing is dropped from the inventory.
    assert_eq!(
        names,
        [
            "a.zip",
            "b.rpf",
            "nested/c.rpf",
            "nested/deeper/d.rpf",
            "notes.txt"
        ]
    );
}

#[test]
fn a_limit_is_reported_not_silently_applied() {
    let temp = tempfile::tempdir().unwrap();
    for index in 0..3 {
        touch(temp.path(), &format!("{index}.rpf"));
    }
    let (files, truncated) = discover_roots(temp.path(), 8, 2, &AtomicBool::new(false)).unwrap();
    assert_eq!(files.len(), 2);
    assert!(truncated);
}

#[test]
fn a_directory_depth_limit_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    touch(temp.path(), "a/b/c/d.rpf");
    let (files, truncated) = discover_roots(temp.path(), 1, 100, &AtomicBool::new(false)).unwrap();
    assert!(files.is_empty());
    assert!(truncated);
}

#[test]
fn a_file_root_is_returned_as_it_is() {
    let temp = tempfile::tempdir().unwrap();
    let path = touch(temp.path(), "one.rpf");
    let (files, truncated) = discover_roots(&path, 8, 100, &AtomicBool::new(false)).unwrap();
    assert_eq!(files, vec![path]);
    assert!(!truncated);
}
