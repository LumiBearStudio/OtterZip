//! ZIP times are the maker's local wall clock (MS-DOS date and time, no
//! zone) unless an extended-timestamp or NTFS extra field gives the UTC
//! instant. They used to be read and written as UTC, 9 hours off in Korea,
//! and the zip-rs writers (encrypted ZIP, ZIPX) dated every entry 1980-01-01.
//! See `src/dos_time.rs`.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::TimeZone;
use otterzip_core::format::{CompressionMethod, EncryptionMethod};
use otterzip_core::{Archive, ArchiveFormat, CreateOptions, OpenMode};
use tempfile::tempdir;
use zeroize::Zeroizing;

/// 2026-03-04 10:30:00 on this machine's clock.
fn local_1030() -> SystemTime {
    let t = chrono::Local
        .with_ymd_and_hms(2026, 3, 4, 10, 30, 0)
        .single()
        .unwrap();
    UNIX_EPOCH + Duration::from_secs(t.timestamp() as u64)
}

fn dos_1030() -> zip::DateTime {
    zip::DateTime::from_date_and_time(2026, 3, 4, 10, 30, 0).unwrap()
}

fn only_entry_modified(path: &Path, password: Option<&str>) -> SystemTime {
    let archive = match password {
        Some(pw) => Archive::open_with_password(path, OpenMode::Read, pw.to_string()).unwrap(),
        None => Archive::open(path, OpenMode::Read).unwrap(),
    };
    let entry = archive.entries().unwrap().next().unwrap().unwrap();
    entry.modified.expect("entry has a time")
}

fn assert_within_two_seconds(got: SystemTime, want: SystemTime, what: &str) {
    let gap = if got > want {
        got.duration_since(want)
    } else {
        want.duration_since(got)
    }
    .unwrap();
    assert!(
        gap <= Duration::from_secs(2),
        "{what}: {got:?} is {gap:?} away from {want:?}"
    );
}

/// A zip with one stored entry, its MS-DOS time 2026-03-04 10:30:00, and
/// optionally an extra field.
fn zip_with(path: &Path, extra: Option<(u16, Vec<u8>)>) {
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let mut opts = zip::write::FileOptions::<zip::write::ExtendedFileOptions>::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(dos_1030());
    if let Some((tag, body)) = extra {
        opts.add_extra_data(tag, body.into_boxed_slice(), false)
            .unwrap();
    }
    w.start_file("note.txt", opts).unwrap();
    w.write_all(b"note\n").unwrap();
    w.finish().unwrap();
}

#[test]
fn dos_time_is_read_as_local_wall_clock() {
    let td = tempdir().unwrap();
    let path = td.path().join("dos.zip");
    zip_with(&path, None);
    assert_eq!(only_entry_modified(&path, None), local_1030());
}

#[test]
fn extended_timestamp_field_wins() {
    let td = tempdir().unwrap();
    let path = td.path().join("ut.zip");
    let mut body = vec![0b1]; // flags: modification time present
    body.extend_from_slice(&1_000_000_000u32.to_le_bytes());
    zip_with(&path, Some((0x5455, body)));
    assert_eq!(
        only_entry_modified(&path, None),
        UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    );
}

/// One stored entry written by hand, with `central_extra` in its
/// central-directory record (zip-rs won't write the reserved NTFS tag).
fn hand_made_zip(path: &Path, central_extra: &[u8]) {
    let name = b"note.txt";
    let data = b"note\n";
    let crc = crc32fast::hash(data);
    let (dos_date, dos_time) = (dos_1030().datepart(), dos_1030().timepart());
    let mut out = Vec::new();
    // Local file header.
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    for v in [20u16, 0, 0, dos_time, dos_date] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [crc, data.len() as u32, data.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [name.len() as u16, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    // Central directory.
    let cd_start = out.len() as u32;
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    for v in [20u16, 20, 0, 0, dos_time, dos_date] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [crc, data.len() as u32, data.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [name.len() as u16, central_extra.len() as u16, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0u32, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    } // external attributes, local header offset
    out.extend_from_slice(name);
    out.extend_from_slice(central_extra);
    let cd_size = out.len() as u32 - cd_start;
    // End of central directory.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    for v in [0u16, 0, 1, 1] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [cd_size, cd_start] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    fs::write(path, out).unwrap();
}

#[test]
fn ntfs_field_is_used() {
    let td = tempdir().unwrap();
    let path = td.path().join("ntfs.zip");
    let filetime = (1_000_000_000u64 + 11_644_473_600) * 10_000_000;
    let mut extra = vec![0x0a, 0x00, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0];
    extra.extend_from_slice(&filetime.to_le_bytes());
    extra.extend_from_slice(&[0u8; 16]);
    hand_made_zip(&path, &extra);
    assert_eq!(
        only_entry_modified(&path, None),
        UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    );
}

/// The hand-made zip with no extra field reads as local time too.
#[test]
fn hand_made_zip_without_extra_is_local_time() {
    let td = tempdir().unwrap();
    let path = td.path().join("plain.zip");
    hand_made_zip(&path, &[]);
    assert_eq!(only_entry_modified(&path, None), local_1030());
}

/// A source file modified at 2026-03-04 10:30:00 local time.
fn source(dir: &Path) -> std::path::PathBuf {
    let src = dir.join("note.txt");
    fs::write(&src, b"note\n").unwrap();
    let f = fs::File::options().write(true).open(&src).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(local_1030()))
        .unwrap();
    src
}

fn create(path: &Path, src: &Path, opts: CreateOptions) {
    let mut archive = Archive::create(
        path,
        CreateOptions {
            preserve_timestamps: true,
            ..opts
        },
    )
    .unwrap();
    archive.add_file(src, "note.txt").unwrap();
    archive.commit().unwrap();
}

/// What other tools read: the MS-DOS fields hold the local wall clock.
#[test]
fn created_zip_stores_local_wall_clock() {
    let td = tempdir().unwrap();
    let path = td.path().join("made.zip");
    create(
        &path,
        &source(td.path()),
        CreateOptions {
            format: ArchiveFormat::Zip,
            ..Default::default()
        },
    );

    let mut raw = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
    let dt = raw.by_index_raw(0).unwrap().last_modified().unwrap();
    assert_eq!(
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        (2026, 3, 4, 10, 30, 0)
    );
    assert_eq!(only_entry_modified(&path, None), local_1030());
}

/// zip-rs writes these; it used to get no time and write 1980-01-01.
#[test]
fn encrypted_zip_keeps_the_source_time() {
    let td = tempdir().unwrap();
    let path = td.path().join("locked.zip");
    create(
        &path,
        &source(td.path()),
        CreateOptions {
            format: ArchiveFormat::Zip,
            compression: CompressionMethod::Deflate,
            compression_level: 5,
            encryption: EncryptionMethod::Aes256,
            password: Some(Zeroizing::new("s3cret".to_string())),
            ..Default::default()
        },
    );
    assert_within_two_seconds(
        only_entry_modified(&path, Some("s3cret")),
        local_1030(),
        "AES zip",
    );
}

#[test]
fn zipx_keeps_the_source_time() {
    let td = tempdir().unwrap();
    let path = td.path().join("made.zipx");
    create(
        &path,
        &source(td.path()),
        CreateOptions {
            format: ArchiveFormat::Zipx,
            compression: CompressionMethod::Bzip2,
            ..Default::default()
        },
    );
    assert_within_two_seconds(only_entry_modified(&path, None), local_1030(), "zipx");
}
