//! Solid 7z: single-entry reads, `test`, and skipped entries during
//! `extract_all` must not misalign the files that follow in the block.

use std::fs;
use std::path::Path;

use otterzip_core::format::CompressionMethod;
use otterzip_core::{Archive, ArchiveFormat, CreateOptions, ExtractOptions, OpenMode, ProgressSink};
use tempfile::tempdir;

struct NullSink;
impl ProgressSink for NullSink {
    fn update(&mut self, _: &otterzip_core::Progress) -> bool {
        true
    }
}

/// A solid 7z: every file is a slice of one decoder stream.
fn solid_7z(root: &Path, with_metadata: bool) -> (std::path::PathBuf, std::path::PathBuf) {
    let src = root.join("logs");
    fs::create_dir_all(&src).unwrap();
    for i in 0..50 {
        fs::write(
            src.join(format!("log{i:02}.txt")),
            format!("log {i}\n{}", "same header\n".repeat(20)),
        )
        .unwrap();
        if with_metadata && i % 10 == 0 {
            fs::write(src.join(format!("._log{i:02}.txt")), vec![b'm'; 300]).unwrap();
        }
    }
    let path = root.join("solid.7z");
    let mut w = Archive::create(
        &path,
        CreateOptions {
            format: ArchiveFormat::SevenZ,
            compression: CompressionMethod::Lzma2,
            compression_level: 5,
            solid: true,
            exclude_system_metadata: false,
            ..Default::default()
        },
    )
    .unwrap();
    w.add_dir_recursive::<NullSink>(&src, "logs", None).unwrap();
    w.commit().unwrap();
    (path, src)
}

#[test]
fn solid_sevenz_single_entries_read_back_whole() {
    let td = tempdir().unwrap();
    let (path, src) = solid_7z(td.path(), false);
    let a = Archive::open(&path, OpenMode::Read).unwrap();
    for i in [0, 1, 25, 49] {
        let name = format!("log{i:02}.txt");
        let mut got = Vec::new();
        std::io::copy(
            &mut a.read_entry(&format!("logs/{name}")).unwrap(),
            &mut got,
        )
        .unwrap();
        assert_eq!(got, fs::read(src.join(&name)).unwrap(), "{name}");
    }
    let report = a.test::<NullSink>(None).unwrap();
    assert_eq!((report.entries_tested, report.entries_corrupted), (50, 0));
}

#[test]
fn solid_sevenz_skipping_mac_metadata_keeps_the_rest_intact() {
    let td = tempdir().unwrap();
    let (path, src) = solid_7z(td.path(), true);
    let out = td.path().join("x");
    let a = Archive::open(&path, OpenMode::Read).unwrap();
    let opts = ExtractOptions {
        destination: out.clone(),
        skip_macos_metadata: true,
        ..ExtractOptions::default()
    };
    a.extract_all::<NullSink>(&opts, None).unwrap();
    for i in 0..50 {
        let name = format!("log{i:02}.txt");
        assert_eq!(
            fs::read(out.join("logs").join(&name)).unwrap(),
            fs::read(src.join(&name)).unwrap(),
            "{name}"
        );
    }
    assert!(!out.join("logs/._log00.txt").exists());
}
