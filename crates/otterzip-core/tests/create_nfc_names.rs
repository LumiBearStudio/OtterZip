//! Entry names are written precomposed (Unicode NFC), even when the name on
//! disk or the name the caller passes is decomposed (NFD), as macOS file
//! names often are. Windows tools show NFD Hangul as loose jamo.

use std::fs;
use std::path::{Path, PathBuf};

use otterzip_core::format::ArchiveFormat;
use otterzip_core::options::CreateOptions;
use otterzip_core::{Archive, OpenMode};

/// "한글" precomposed: two code points.
const NFC: &str = "\u{D55C}\u{AE00}";
/// "한글" decomposed into jamo: six code points.
const NFD: &str = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}";

fn temp_dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("otterzip-nfc-{}-{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn entry_names(archive_path: &Path) -> Vec<String> {
    let archive = Archive::open(archive_path, OpenMode::Read).unwrap();
    let mut names: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| !e.is_directory)
        .map(|e| e.path)
        .collect();
    names.sort();
    names
}

fn create(path: &Path, format: ArchiveFormat) -> Archive {
    let opts = CreateOptions {
        format,
        ..CreateOptions::default()
    };
    Archive::create(path, opts).unwrap()
}

#[test]
fn add_file_stores_a_decomposed_entry_name_precomposed() {
    let dir = temp_dir("add-file");
    let src = dir.join("src.txt");
    fs::write(&src, "x").unwrap();

    for (format, ext) in [
        (ArchiveFormat::Zip, "zip"),
        (ArchiveFormat::SevenZ, "7z"),
        (ArchiveFormat::Tar, "tar"),
    ] {
        let out = dir.join(format!("out.{ext}"));
        let mut archive = create(&out, format);
        archive.add_file(&src, &format!("{NFD}/{NFD}.txt")).unwrap();
        archive.commit().unwrap();

        assert_eq!(
            entry_names(&out),
            vec![format!("{NFC}/{NFC}.txt")],
            "{format:?}"
        );
    }
}

#[test]
fn add_dir_recursive_stores_decomposed_disk_names_precomposed() {
    let dir = temp_dir("add-dir");
    let root = dir.join("src").join(NFD);
    fs::create_dir_all(root.join(NFD)).unwrap();
    fs::write(root.join(format!("{NFD}.txt")), "a").unwrap();
    fs::write(root.join(NFD).join("plain.txt"), "b").unwrap();

    for (format, ext) in [
        (ArchiveFormat::Zip, "zip"),
        (ArchiveFormat::SevenZ, "7z"),
        (ArchiveFormat::Tar, "tar"),
    ] {
        let out = dir.join(format!("out.{ext}"));
        let mut archive = create(&out, format);
        archive
            .add_dir_recursive::<fn(&otterzip_core::Progress) -> bool>(&root, NFD, None)
            .unwrap();
        archive.commit().unwrap();

        let mut expected = vec![format!("{NFC}/{NFC}.txt"), format!("{NFC}/{NFC}/plain.txt")];
        expected.sort();
        assert_eq!(entry_names(&out), expected, "{format:?}");
    }
}

#[test]
fn ascii_and_precomposed_names_are_unchanged() {
    let dir = temp_dir("unchanged");
    let src = dir.join("src.txt");
    fs::write(&src, "x").unwrap();
    let out = dir.join("out.zip");
    let mut archive = create(&out, ArchiveFormat::Zip);
    archive.add_file(&src, "docs/readme.txt").unwrap();
    archive.add_file(&src, &format!("{NFC}.txt")).unwrap();
    archive.commit().unwrap();

    let mut expected = vec!["docs/readme.txt".to_string(), format!("{NFC}.txt")];
    expected.sort();
    assert_eq!(entry_names(&out), expected);
}
