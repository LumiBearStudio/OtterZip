//! Unix permissions survive a round trip (create stores the source mode,
//! extract applies the stored mode), the 7z writer honours the compression
//! level, and `MissingVolume` names the missing part.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use otterzip_core::format::{CompressionMethod, EncryptionMethod};
use otterzip_core::{
    Archive, ArchiveFormat, CreateOptions, ExtractOptions, OpenMode, OtterzipError, ProgressSink,
};
use tempfile::tempdir;
use zeroize::Zeroizing;

struct NullSink;
impl ProgressSink for NullSink {
    fn update(&mut self, _: &otterzip_core::Progress) -> bool {
        true
    }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// A folder with a runnable script and a plain text file.
fn make_source(root: &Path) -> std::path::PathBuf {
    let src = root.join("tools");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(src.join("notes.txt"), b"plain\n").unwrap();
    fs::set_permissions(src.join("notes.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    src
}

fn extract(archive: &Path, dest: &Path, password: Option<&str>) {
    let a = match password {
        Some(pw) => Archive::open_with_password(archive, OpenMode::Read, Zeroizing::new(pw.into())),
        None => Archive::open(archive, OpenMode::Read),
    }
    .unwrap();
    let opts = ExtractOptions {
        destination: dest.to_path_buf(),
        ..ExtractOptions::default()
    };
    a.extract_all::<NullSink>(&opts, None).unwrap();
}

fn stored_mode(archive: &Path, name: &str, password: Option<&str>) -> u32 {
    let a = match password {
        Some(pw) => Archive::open_with_password(archive, OpenMode::Read, Zeroizing::new(pw.into())),
        None => Archive::open(archive, OpenMode::Read),
    }
    .unwrap();
    let e = a
        .entries()
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.path.ends_with(name))
        .unwrap();
    // The zip reader lists the mode itself; other readers keep it in the high 16 bits.
    let m = if e.attributes >> 16 != 0 {
        e.attributes >> 16
    } else {
        e.attributes
    };
    m & 0o777
}

fn zip_options(password: Option<&str>) -> CreateOptions {
    CreateOptions {
        format: ArchiveFormat::Zip,
        compression: CompressionMethod::Deflate,
        encryption: if password.is_some() {
            EncryptionMethod::Aes256
        } else {
            EncryptionMethod::None
        },
        password: password.map(|p| Zeroizing::new(p.to_string())),
        ..Default::default()
    }
}

#[test]
fn zip_keeps_the_execute_bit_through_add_file() {
    for password in [None, Some("pw")] {
        let td = tempdir().unwrap();
        let src = make_source(td.path());
        let zip = td.path().join("out.zip");
        let mut w = Archive::create(&zip, zip_options(password)).unwrap();
        w.add_file(src.join("run.sh"), "run.sh").unwrap();
        w.add_file(src.join("notes.txt"), "notes.txt").unwrap();
        w.commit().unwrap();

        assert_eq!(
            stored_mode(&zip, "run.sh", password),
            0o755,
            "password {password:?}"
        );
        assert_eq!(
            stored_mode(&zip, "notes.txt", password),
            0o644,
            "password {password:?}"
        );

        let out = td.path().join("x");
        extract(&zip, &out, password);
        assert_eq!(
            mode(&out.join("run.sh")) & 0o100,
            0o100,
            "script must stay runnable ({password:?})"
        );
        assert_eq!(
            mode(&out.join("notes.txt")) & 0o111,
            0,
            "text file must not become runnable ({password:?})"
        );
    }
}

#[test]
fn zip_keeps_the_execute_bit_through_add_dir_recursive() {
    let td = tempdir().unwrap();
    let src = make_source(td.path());
    let zip = td.path().join("out.zip");
    let mut w = Archive::create(&zip, zip_options(None)).unwrap();
    w.add_dir_recursive::<NullSink>(&src, "tools", None)
        .unwrap();
    w.commit().unwrap();

    assert_eq!(stored_mode(&zip, "run.sh", None), 0o755);
    assert_eq!(stored_mode(&zip, "notes.txt", None), 0o644);

    let out = td.path().join("x");
    extract(&zip, &out, None);
    assert_eq!(mode(&out.join("tools/run.sh")) & 0o100, 0o100);
    assert_eq!(mode(&out.join("tools/notes.txt")) & 0o111, 0);
}

#[test]
fn extract_without_preserve_permissions_leaves_default_modes() {
    let td = tempdir().unwrap();
    let src = make_source(td.path());
    let zip = td.path().join("out.zip");
    let mut w = Archive::create(&zip, zip_options(None)).unwrap();
    w.add_file(src.join("run.sh"), "run.sh").unwrap();
    w.commit().unwrap();

    let out = td.path().join("x");
    let a = Archive::open(&zip, OpenMode::Read).unwrap();
    let opts = ExtractOptions {
        destination: out.clone(),
        preserve_permissions: false,
        ..ExtractOptions::default()
    };
    a.extract_all::<NullSink>(&opts, None).unwrap();
    assert_eq!(mode(&out.join("run.sh")) & 0o111, 0);
}

#[test]
fn tar_gz_restores_the_execute_bit() {
    let td = tempdir().unwrap();
    let src = make_source(td.path());
    let tgz = td.path().join("out.tar.gz");
    let mut w = Archive::create(
        &tgz,
        CreateOptions {
            format: ArchiveFormat::TarGz,
            ..Default::default()
        },
    )
    .unwrap();
    w.add_dir_recursive::<NullSink>(&src, "tools", None)
        .unwrap();
    w.commit().unwrap();

    let out = td.path().join("x");
    extract(&tgz, &out, None);
    assert_eq!(mode(&out.join("tools/run.sh")) & 0o100, 0o100);
    assert_eq!(mode(&out.join("tools/notes.txt")) & 0o111, 0);
}

/// Text that LZMA2 squeezes much harder at a high preset than at preset 1.
fn compressible(root: &Path) -> std::path::PathBuf {
    let p = root.join("data.txt");
    let mut body = String::new();
    let mut x: u64 = 12345;
    for i in 0..60_000 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        body.push_str(&format!(
            "line {i} value {} word{}\n",
            x % 1000,
            (x >> 20) % 50
        ));
    }
    fs::write(&p, body).unwrap();
    p
}

fn sevenz(path: &Path, src: &Path, compression: CompressionMethod, level: u8) -> u64 {
    let mut w = Archive::create(
        path,
        CreateOptions {
            format: ArchiveFormat::SevenZ,
            compression,
            compression_level: level,
            ..Default::default()
        },
    )
    .unwrap();
    w.add_file(src, "data.txt").unwrap();
    w.commit().unwrap();
    fs::metadata(path).unwrap().len()
}

#[test]
fn sevenz_honours_the_compression_level_and_store() {
    let td = tempdir().unwrap();
    let src = compressible(td.path());
    let raw = fs::metadata(&src).unwrap().len();
    let fast = sevenz(
        &td.path().join("fast.7z"),
        &src,
        CompressionMethod::Lzma2,
        1,
    );
    let small = sevenz(
        &td.path().join("small.7z"),
        &src,
        CompressionMethod::Lzma2,
        9,
    );
    let stored = sevenz(
        &td.path().join("store.7z"),
        &src,
        CompressionMethod::Store,
        0,
    );
    println!("raw {raw}  level1 {fast}  level9 {small}  store {stored}");
    assert!(
        small < fast,
        "level 9 ({small}) should beat level 1 ({fast})"
    );
    assert!(
        stored >= raw,
        "store ({stored}) should not compress ({raw})"
    );

    // Everything still reads back.
    for name in ["fast.7z", "small.7z", "store.7z"] {
        let out = td.path().join(format!("x-{name}"));
        extract(&td.path().join(name), &out, None);
        assert_eq!(
            fs::read(out.join("data.txt")).unwrap(),
            fs::read(&src).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn missing_volume_message_names_the_part() {
    let e = OtterzipError::MissingVolume {
        index: 0,
        expected_name: Some("set.part3.rar".into()),
    };
    assert_eq!(e.to_string(), "missing volume 0: set.part3.rar");
    let e = OtterzipError::MissingVolume {
        index: 2,
        expected_name: None,
    };
    assert_eq!(e.to_string(), "missing volume 2");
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
