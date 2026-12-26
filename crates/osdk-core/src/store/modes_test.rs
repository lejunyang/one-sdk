//! Regression tests for equal bytes with different Unix permissions.

use super::*;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn fixture(path: &Path, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"identical").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    path.metadata().unwrap().mode() & 0o7777
}

fn identity(path: &Path) -> (u64, i64, i64) {
    let meta = path.metadata().unwrap();
    (meta.ino(), meta.ctime(), meta.ctime_nsec())
}

#[test]
fn equal_bytes_keep_distinct_permissions_in_both_orders() {
    for link in [
        LinkMode::Auto,
        LinkMode::Hardlink,
        LinkMode::Symlink,
        LinkMode::Copy,
        LinkMode::Reflink,
    ] {
        for (first, second) in [(0o755, 0o644), (0o644, 0o755), (0o640, 0o600)] {
            let temp = tempfile::tempdir().unwrap();
            let cas = Cas::new(temp.path().join("store"));
            let scratch = temp.path().join("scratch");
            let install = |version: &str, bits| {
                fixture(&scratch.join("file"), bits);
                let dir = temp.path().join(version);
                let result = cas
                    .ingest_tree(&scratch, &dir, "demo", version, link)
                    .unwrap();
                let entry = &result.manifest.files[0];
                assert_eq!(entry.mode & 0o7777, bits);
                assert_eq!(
                    entry.hash.as_deref(),
                    Some(blake3::hash(b"identical").to_hex().as_str())
                );
                (dir.join("file"), result.objects_new)
            };
            let (a, count) = install("one", first);
            assert_eq!(count, 1);
            let object = cas.object_path(&hash_file(&a).unwrap());
            let before = identity(&object);
            let (b, count) = install("two", second);
            assert_eq!(count, 0);
            assert_eq!(mode(&a), first, "{link}");
            assert_eq!(mode(&b), second, "{link}");
            assert_eq!(mode(&object), first);
            assert_eq!(
                identity(&object),
                before,
                "must not chmod or relink the object"
            );
            assert!(!same_file::is_same_file(&object, &b).unwrap());
            assert_eq!(fs::read(b).unwrap(), b"identical");
            let (c, _) = install("three", first);
            if matches!(
                link,
                LinkMode::Auto | LinkMode::Hardlink | LinkMode::Symlink
            ) {
                assert!(same_file::is_same_file(&object, &c).unwrap());
            }
            if link == LinkMode::Symlink {
                assert!(c.is_symlink());
                assert_eq!(
                    identity(&object),
                    before,
                    "even a redundant chmod changes ctime"
                );
            }
        }
    }
}

#[test]
fn one_tree_can_contain_matching_bytes_with_different_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let cas = Cas::new(temp.path().join("store"));
    let scratch = temp.path().join("scratch");
    let dest = temp.path().join("dest");
    fixture(&scratch.join("tool"), 0o755);
    fixture(&scratch.join("data"), 0o600);
    let result = cas
        .ingest_tree(&scratch, &dest, "demo", "1", LinkMode::Hardlink)
        .unwrap();
    assert_eq!(result.objects_new, 1);
    assert_eq!(mode(&dest.join("tool")), 0o755);
    assert_eq!(mode(&dest.join("data")), 0o600);
}

#[test]
fn unreadable_sources_do_not_grant_access_or_mutate_existing_objects() {
    let temp = tempfile::tempdir().unwrap();
    let cas = Cas::new(temp.path().join("store"));
    let scratch = temp.path().join("scratch");
    let dest = temp.path().join("dest");
    let source = scratch.join("file");
    fixture(&source, 0o755);
    let (hash, _, _) = cas.ingest(&source).unwrap();
    let object = cas.object_path(&hash);
    let before = identity(&object);
    fixture(&source, 0o000);
    let readable = fs::File::open(&source).is_ok();
    let installed = cas.ingest_tree(&scratch, &dest, "demo", "1", LinkMode::Symlink);
    if readable {
        installed.unwrap();
        assert_eq!(mode(&dest.join("file")), 0o000);
    } else {
        assert!(installed.is_err());
        assert!(!dest.join("file").exists());
    }
    assert_eq!(mode(&object), 0o755);
    assert_eq!(identity(&object), before);
}

#[test]
fn simultaneous_first_publications_keep_one_complete_winner() {
    use std::sync::Barrier;

    let temp = tempfile::tempdir().unwrap();
    let cas = Cas::new(temp.path().join("store"));
    let bytes = vec![b'a'; 128 * 1024];
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let object = cas.object_path(&hash);
    fs::create_dir_all(object.parent().unwrap()).unwrap();
    let inputs = [(0o755, false), (0o600, false), (0o644, true), (0o640, true)];
    let ready = Barrier::new(inputs.len());
    let results = std::thread::scope(|scope| {
        let handles = inputs
            .iter()
            .map(|&(bits, preserve)| {
                let src = temp.path().join(bits.to_string());
                fs::write(&src, &bytes).unwrap();
                fs::set_permissions(&src, fs::Permissions::from_mode(bits)).unwrap();
                let ready = &ready;
                let object = &object;
                let hash = &hash;
                scope.spawn(move || {
                    // Enter the publication step only after every writer has
                    // observed a miss. Scheduling cannot turn this into a hit.
                    let missing = !object.exists();
                    ready.wait();
                    assert!(missing);
                    let won = unix::publish(&src, object, hash, preserve).unwrap();
                    assert_eq!(&hash_file(object).unwrap(), hash);
                    if preserve {
                        assert_eq!(&hash_file(&src).unwrap(), hash);
                        assert_eq!(mode(&src), bits);
                    }
                    (won, bits, object.metadata().unwrap().ino())
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.0).count(), 1);
    assert_eq!(mode(&object), results.iter().find(|r| r.0).unwrap().1);
    assert!(results
        .iter()
        .all(|r| r.2 == object.metadata().unwrap().ino()));
    assert_eq!(fs::read_dir(object.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn conflicting_mode_replaces_a_stale_symlink_without_touching_its_target() {
    let temp = tempfile::tempdir().unwrap();
    let cas = Cas::new(temp.path().join("store"));
    let scratch = temp.path().join("scratch");
    let install = temp.path().join("install");
    let outside = temp.path().join("outside");
    fixture(&outside, 0o600);
    let before = identity(&outside);
    fixture(&scratch.join("tool"), 0o755);
    cas.ingest(&scratch.join("tool")).unwrap();
    fixture(&scratch.join("tool"), 0o640);
    fs::create_dir_all(&install).unwrap();
    std::os::unix::fs::symlink(&outside, install.join("tool")).unwrap();
    cas.ingest_tree(&scratch, &install, "demo", "1", LinkMode::Symlink)
        .unwrap();
    assert_eq!(mode(&install.join("tool")), 0o640);
    assert_eq!(mode(&outside), 0o600);
    assert_eq!(identity(&outside), before);
}

#[test]
fn copy_never_writes_through_an_unremovable_destination() {
    for symlink in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let cas = Cas::new(temp.path().join("store"));
        let scratch = temp.path().join("scratch");
        let install = temp.path().join("install");
        let outside = temp.path().join("outside");
        fs::write(&outside, b"unrelated").unwrap();
        fixture(&scratch.join("tool"), 0o755);
        fs::create_dir(&install).unwrap();
        let target = install.join("tool");
        if symlink {
            std::os::unix::fs::symlink(&outside, &target).unwrap();
        } else {
            fs::hard_link(&outside, &target).unwrap();
        }
        let permissions = mode(&outside);
        fs::set_permissions(&install, fs::Permissions::from_mode(0o555)).unwrap();
        let result = cas.ingest_tree(&scratch, &install, "demo", "1", LinkMode::Copy);
        fs::set_permissions(&install, fs::Permissions::from_mode(0o755)).unwrap();
        // A privileged user might replace the directory entry successfully.
        // In both cases the original inode must stay intact.
        assert_eq!(fs::read(&outside).unwrap(), b"unrelated");
        assert_eq!(mode(&outside), permissions);
        if same_file::is_same_file(&outside, &target).unwrap() {
            assert!(result.is_err());
        }
        fixture(&scratch.join("tool"), 0o755);
        cas.ingest_tree(&scratch, &install, "demo", "1", LinkMode::Copy)
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"identical");
        assert_eq!(fs::read(&outside).unwrap(), b"unrelated");
    }
}

#[test]
fn repair_preserves_the_executable_bits_seen_by_existing_symlinks() {
    for (old, new) in [(0o755, 0o644), (0o644, 0o755)] {
        let temp = tempfile::tempdir().unwrap();
        let cas = Cas::new(temp.path().join("store"));
        let scratch = temp.path().join("scratch");
        let initial = temp.path().join("initial");
        let install = temp.path().join("install");
        fixture(&scratch.join("tool"), old);
        cas.ingest_tree(&scratch, &initial, "demo", "1", LinkMode::Symlink)
            .unwrap();
        let first = initial.join("tool");
        let object = fs::read_link(&first).unwrap();
        let sibling = temp.path().join("hardlink");
        fs::hard_link(&object, &sibling).unwrap();
        fs::write(&object, b"damaged").unwrap();
        fixture(&scratch.join("tool"), new);
        let report = cas
            .ingest_tree(&scratch, &install, "demo", "2", LinkMode::Symlink)
            .unwrap();
        assert_eq!(report.objects_new, 1);
        assert_eq!(fs::read(&sibling).unwrap(), b"damaged");
        assert_eq!(fs::read(&first).unwrap(), b"identical");
        assert_eq!(mode(&first), old);
        assert_eq!(mode(&install.join("tool")), new);
        assert!(!same_file::is_same_file(&first, install.join("tool")).unwrap());
    }
}

#[test]
fn repair_does_not_publish_private_bytes_with_more_read_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let cas = Cas::new(temp.path().join("store"));
    let src = temp.path().join("source");
    fixture(&src, 0o640);
    let (hash, _, _) = cas.ingest(&src).unwrap();
    let object = cas.object_path(&hash);
    fs::write(&object, b"damaged").unwrap();
    fixture(&src, 0o600);
    assert!(cas.ingest_preserve(&src).is_err());
    assert_eq!(fs::read(&object).unwrap(), b"damaged");
    assert_eq!(mode(&src), 0o600);
    assert_eq!(fs::read(&src).unwrap(), b"identical");
}
