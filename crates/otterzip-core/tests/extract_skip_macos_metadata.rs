//! `ExtractOptions::skip_macos_metadata` — leave out `__MACOSX/` and
//! AppleDouble `._name` entries, on every extraction path we can build
//! fixtures for here (ZIP, 7z, TAR). Off by default.

use std::fs;
use std::path::{Path, PathBuf};

use otterzip_core::options::is_macos_metadata;
use otterzip_core::{
    Archive, ArchiveFormat, CreateOptions, ExtractOptions, OpenMode, ProgressSink,
};
use tempfile::tempdir;

struct NullSink;
impl ProgressSink for NullSink {
    fn update(&mut self, _: &otterzip_core::Progress) -> bool {
        true
    }
}

/// What a zip made by Finder's "Compress" looks like, plus a stray `._`
/// file outside `__MACOSX` (typical of tarballs made on a Mac).
const ENTRIES: &[&str] = &[
    "photos/a.jpg",
    "photos/readme.txt",
    "photos/._readme.txt",
    "__MACOSX/photos/._a.jpg",
    "__MACOSX/._photos",
];

fn build(dir: &Path, format: ArchiveFormat, ext: &str) -> PathBuf {
    let src = dir.join("payload.bin");
    fs::write(&src, b"payload").unwrap();
    let out = dir.join(format!("mac.{ext}"));
    let opts = CreateOptions {
        format,
        // Keep the writer from dropping the `._` fixtures itself.
        exclude_system_metadata: false,
        ..CreateOptions::default()
    };
    let mut archive = Archive::create(&out, opts).unwrap();
    for entry in ENTRIES {
        archive.add_file(&src, entry).unwrap();
    }
    archive.commit().unwrap();
    out
}

fn extracted_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn extract(archive_path: &Path, dest: &Path, skip: bool) -> u32 {
    let archive = Archive::open(archive_path, OpenMode::Read).unwrap();
    let opts = ExtractOptions {
        destination: dest.to_path_buf(),
        skip_macos_metadata: skip,
        ..ExtractOptions::default()
    };
    archive
        .extract_all::<NullSink>(&opts, None)
        .unwrap()
        .entries_skipped
}

const FORMATS: &[(ArchiveFormat, &str)] = &[
    (ArchiveFormat::Zip, "zip"),
    (ArchiveFormat::SevenZ, "7z"),
    (ArchiveFormat::Tar, "tar"),
];

#[test]
fn skip_on_leaves_out_macosx_and_appledouble_entries() {
    for &(format, ext) in FORMATS {
        let tmp = tempdir().unwrap();
        let archive = build(tmp.path(), format, ext);
        let dest = tmp.path().join("out");

        let skipped = extract(&archive, &dest, true);

        assert_eq!(
            extracted_files(&dest),
            vec!["photos/a.jpg".to_string(), "photos/readme.txt".to_string()],
            "{format:?}"
        );
        assert!(!dest.join("__MACOSX").exists(), "{format:?}");
        assert!(skipped >= 3, "{format:?}: skipped {skipped}");
    }
}

#[test]
fn skip_off_by_default_extracts_everything() {
    assert!(!ExtractOptions::default().skip_macos_metadata);
    for &(format, ext) in FORMATS {
        let tmp = tempdir().unwrap();
        let archive = build(tmp.path(), format, ext);
        let dest = tmp.path().join("out");

        extract(&archive, &dest, false);

        let mut expected: Vec<String> = ENTRIES.iter().map(|s| (*s).to_string()).collect();
        expected.sort();
        assert_eq!(extracted_files(&dest), expected, "{format:?}");
    }
}

#[test]
fn macos_metadata_matcher() {
    for yes in [
        "__MACOSX",
        "__MACOSX/",
        "__MACOSX/photos/._a.jpg",
        "a/__MACOSX/b.txt",
        "a\\__MACOSX\\b.txt",
        "._a.jpg",
        "photos/._a.jpg",
    ] {
        assert!(is_macos_metadata(yes), "{yes}");
    }
    for no in [
        "photos/a.jpg",
        ".hidden",
        "._",
        "photos/._",
        "MACOSX/a.txt",
        "__MACOSX_notes.txt",
        "a/__macosx/b.txt",
        "._dir/real.txt",
    ] {
        assert!(!is_macos_metadata(no), "{no}");
    }
}
