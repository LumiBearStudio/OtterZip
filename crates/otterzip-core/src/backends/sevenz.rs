//! 7z backend (Sprint 3 read path; 2026-05-15 swapped to `sevenz-rust2`).
//!
//! Wraps `sevenz-rust2` 0.21 (active fork of the now-unmaintained
//! `sevenz-rust` 0.6 upstream). Like tar, 7z is best consumed in a single
//! forward pass — the library exposes random access only via
//! `for_each_entries` which streams sequentially. We therefore implement
//! [`ArchiveBackend::extract_all_streaming`] to avoid re-decompressing the
//! whole archive once per entry on `extract_all`.
//!
//! Solid-block constraint (per `performance.md` §4): when `solid=true`,
//! entries within the same block must be decompressed in order. We let
//! `sevenz-rust2` handle that internally — our streaming extractor visits
//! entries in archive order, which is always valid.
//!
//! Types are imported under their old `sevenz-rust` 0.6 names via `use ...
//! as ...` aliases so the rest of the read-side body stays unchanged
//! across the migration (0.16 renamed `SevenZReader` → `ArchiveReader`
//! etc. but the field/method shapes are identical).

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use sevenz_rust2::{
    ArchiveEntry as SevenZArchiveEntry, ArchiveReader as SevenZReader, Password,
};
use zeroize::Zeroizing;

use crate::archive::ExtractWarning;
use crate::backends::{ArchiveBackend, StreamingExtractCtx};
use crate::entry::{Entry, HostOs};
use crate::error::{Result, OtterzipError};
use crate::format::{CompressionMethod, EncryptionMethod};
use crate::options::OverwritePolicy;
use crate::progress::{Progress, ProgressPhase};

pub(crate) struct SevenZBackend {
    path: PathBuf,
    password: Option<Zeroizing<String>>,
    /// Cached metadata snapshot — sevenz-rust's `Archive` already lists
    /// every entry without decompressing data, so this is cheap to build
    /// once and reuse.
    cache: RefCell<Option<Vec<Entry>>>,
}

impl SevenZBackend {
    pub(crate) fn open(path: &Path, password: Option<&Zeroizing<String>>) -> Result<Self> {
        // Verify openability + password up front. Headers themselves can
        // be encrypted in 7z; mismatched password surfaces here.
        let _ = open_reader(path, password)?;
        Ok(Self {
            path: path.to_path_buf(),
            password: password.cloned(),
            cache: RefCell::new(None),
        })
    }

    fn metadata_pass(&self) -> Result<Vec<Entry>> {
        let reader = open_reader(&self.path, self.password.as_ref())?;
        let archive = reader.archive();
        let mut out = Vec::with_capacity(archive.files.len());
        for (i, f) in archive.files.iter().enumerate() {
            out.push(meta_to_entry(f, sevenz_entry_encrypted(archive, i)));
        }
        Ok(out)
    }
}

impl ArchiveBackend for SevenZBackend {
    fn entries(&self) -> Result<Box<dyn Iterator<Item = Result<Entry>> + '_>> {
        if self.cache.borrow().is_none() {
            let v = self.metadata_pass()?;
            *self.cache.borrow_mut() = Some(v);
        }
        let snapshot = self.cache.borrow().as_ref().unwrap().clone();
        Ok(Box::new(snapshot.into_iter().map(Ok)))
    }

    fn extract_entry(&self, entry_path: &str, out: &mut dyn std::io::Write) -> Result<u64> {
        // Decode only the block that holds the entry. Inside a solid block
        // the files before it are read through (they share one decoder
        // stream); other blocks, damaged or not, are never touched.
        let pw = match self.password.as_ref() {
            Some(p) => Password::from(p.as_str()),
            None => Password::empty(),
        };
        let mut source = File::open(&self.path)?;
        let archive = sevenz_rust2::Archive::read(&mut source, &pw).map_err(map_sevenz_err)?;
        let index = archive
            .files
            .iter()
            .position(|f| f.name == entry_path)
            .ok_or_else(|| OtterzipError::EntryNotFound(entry_path.to_string()))?;
        let Some(block) = archive.stream_map.file_block_index[index] else {
            return Ok(0); // a file with no data
        };
        let target: *const sevenz_rust2::ArchiveEntry = &archive.files[index];
        let threads = (num_cpus::get_physical() as u32).clamp(1, 8);
        let mut written: u64 = 0;
        let mut found = false;
        sevenz_rust2::BlockDecoder::new(threads, block, &archive, &pw, &mut source)
            .for_each_entries(&mut |entry, body| {
                if std::ptr::eq(entry, target) {
                    found = true;
                    written = io::copy(body, out).map_err(map_sevenz_err_io)?;
                    return Ok(false);
                }
                skip_body(body)?;
                Ok(true)
            })
            .map_err(map_sevenz_err)?;
        if !found {
            return Err(OtterzipError::EntryNotFound(entry_path.to_string()));
        }
        Ok(written)
    }

    fn test_in_one_pass(
        &self,
        next: &mut dyn FnMut(&str) -> bool,
    ) -> Option<Result<Vec<(String, bool)>>> {
        let mut reader = match open_reader(&self.path, self.password.as_ref()) {
            Ok(r) => r,
            Err(e) => return Some(Err(e)),
        };
        let mut results = Vec::new();
        let mut canceled = false;
        let walked = reader.for_each_entries(|entry, body| {
            if entry.is_directory {
                return Ok(true);
            }
            if !next(&entry.name) {
                canceled = true;
                return Ok(false);
            }
            // The CRC is checked as the last byte is read. With a password,
            // a failure goes up as the read's own error (sevenz-rust2 turns
            // it into "bad password"), as a per-entry read would.
            match io::copy(body, &mut io::sink()) {
                Ok(_) => results.push((entry.name.clone(), true)),
                Err(e) if self.password.is_some() => return Err(map_sevenz_err_io(e)),
                Err(_) => results.push((entry.name.clone(), false)),
            }
            Ok(true)
        });
        Some(match walked {
            Err(e) => Err(map_sevenz_err(e)),
            Ok(_) if canceled => Err(OtterzipError::Canceled),
            Ok(_) => Ok(results),
        })
    }

    fn open_entry_stream(&self, entry_path: &str) -> Result<Box<dyn Read + Send + '_>> {
        let mut buf = Vec::new();
        self.extract_entry(entry_path, &mut buf)?;
        Ok(Box::new(io::Cursor::new(buf)))
    }

    fn extract_all_streaming(
        &self,
        ctx: &mut StreamingExtractCtx<'_>,
    ) -> Option<Result<()>> {
        Some(self.extract_all_inner(ctx))
    }
}

impl SevenZBackend {
    fn extract_all_inner(&self, ctx: &mut StreamingExtractCtx<'_>) -> Result<()> {
        // Cheap metadata pass to size the progress totals. sevenz-rust's
        // archive() does not require body decompression so the cost is
        // bounded by header size — typically <1% of full extract time.
        let entries_meta = self.metadata_pass()?;
        let total_bytes: u64 = entries_meta.iter().map(|e| e.uncompressed_size).sum();
        let total_entries = u32::try_from(entries_meta.len()).unwrap_or(u32::MAX);
        // Reuse the already-computed per-entry encryption (metadata_pass reads it
        // from the block coders) so the extract-path pods stay consistent with
        // the listing, keyed by name to avoid depending on callback ordering.
        let enc_by_name: std::collections::HashMap<String, bool> = entries_meta
            .iter()
            .map(|e| (e.path.clone(), e.encryption != EncryptionMethod::None))
            .collect();

        let mut reader = open_reader(&self.path, self.password.as_ref())?;

        // Buffers borrowed across closure invocations — we hand a
        // `RefCell` into sevenz-rust's `for_each_entries` callback so the
        // shared mutable state (report/progress/start) doesn't run afoul
        // of the FnMut requirement plus the read-from-body needs.
        let report_cell: RefCell<&mut crate::archive::ExtractReport> =
            RefCell::new(ctx.report);
        let progress_cell: RefCell<&mut dyn crate::progress::ProgressSink> =
            RefCell::new(ctx.progress);
        let dest_root = ctx.dest_root;
        let opts = ctx.opts;
        let start = ctx.start;
        let motw_payload = ctx.motw_payload;

        let mut idx: u32 = 0;
        let mut canceled = false;
        let mut traversal_err: Option<String> = None;
        // Set when the absolute output-byte cap would be exceeded; surfaced
        // as a typed error after the callback loop (mirrors traversal_err).
        let mut bomb_err: Option<OtterzipError> = None;

        reader
            .for_each_entries(|entry, body| {
                if canceled {
                    return Ok(false);
                }
                let path_str = entry.name.clone();
                let pod = meta_to_entry(
                    entry,
                    enc_by_name.get(&entry.name).copied().unwrap_or(false),
                );

                // Progress tick.
                let bytes_processed = report_cell.borrow().bytes_written;
                let snapshot = Progress {
                    bytes_processed,
                    bytes_total: total_bytes,
                    entries_processed: idx,
                    entries_total: total_entries,
                    current_entry: Some(path_str.clone()),
                    phase: ProgressPhase::Writing,
                    elapsed: start.elapsed(),
                    current_entry_bytes_processed: 0,
                    current_entry_bytes_total: 0,
                };
                if !progress_cell.borrow_mut().update(&snapshot) {
                    canceled = true;
                    return Ok(false);
                }
                idx = idx.saturating_add(1);

                // Bomb gate.
                if let Some(err) =
                    crate::archive::__check_bomb_for_streaming(&pod, opts)
                {
                    return Err(sevenz_rust2::Error::Other(
                        err.to_string().into(),
                    ));
                }

                if pod.is_symlink && !opts.follow_symlinks {
                    let mut r = report_cell.borrow_mut();
                    r.warnings.push(ExtractWarning::SymlinkSkipped {
                        path: path_str,
                        target: String::new(),
                    });
                    r.entries_skipped += 1;
                    let _ = skip_body(body); // a damaged skipped file must not stop the rest
                    return Ok(true);
                }

                if opts.skip_macos_metadata && crate::options::is_macos_metadata(&path_str) {
                    report_cell.borrow_mut().entries_skipped += 1;
                    let _ = skip_body(body); // a damaged skipped file must not stop the rest
                    return Ok(true);
                }

                let out_path =
                    match crate::archive::__resolve_output_path_streaming(
                        dest_root,
                        &path_str,
                        opts,
                        pod.is_directory,
                    ) {
                        Ok(p) => p,
                        Err(orig) => {
                            if opts.block_path_traversal {
                                traversal_err = Some(orig);
                                return Ok(false);
                            }
                            let mut r = report_cell.borrow_mut();
                            r.warnings.push(ExtractWarning::PathTraversalClamped {
                                original: orig,
                                clamped: dest_root.to_path_buf(),
                            });
                            r.entries_skipped += 1;
                            let _ = skip_body(body); // a damaged skipped file must not stop the rest
                            return Ok(true);
                        }
                    };

                if pod.is_directory {
                    std::fs::create_dir_all(&out_path).map_err(map_sevenz_err_io)?;
                    report_cell.borrow_mut().entries_extracted += 1;
                    return Ok(true);
                }

                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent).map_err(map_sevenz_err_io)?;
                }

                let out_path = if out_path.exists() {
                    match opts.overwrite {
                        OverwritePolicy::Never => {
                            return Err(sevenz_rust2::Error::Other(
                                format!(
                                    "destination exists: {}",
                                    out_path.display()
                                )
                                .into(),
                            ));
                        }
                        OverwritePolicy::Always => out_path,
                        OverwritePolicy::Rename => crate::archive::unique_extract_path(&out_path),
                        OverwritePolicy::IfNewer | OverwritePolicy::AskCallback => {
                            report_cell.borrow_mut().entries_skipped += 1;
                            let _ = skip_body(body); // a damaged skipped file must not stop the rest
                            return Ok(true);
                        }
                    }
                } else {
                    out_path
                };

                let file = File::create(&out_path).map_err(map_sevenz_err_io)?;
                let mut writer = BufWriter::new(file);
                // Bounded copy: enforces the absolute output-byte cap so a
                // crafted 7z (solid blocks report compressed_size == 0, which
                // makes the per-entry ratio gate inert) can't extract past the
                // cap. On overflow we stash the typed error and stop the loop.
                let already = report_cell.borrow().bytes_written;
                let written = match crate::archive::__copy_capped(
                    body,
                    &mut writer,
                    &path_str,
                    already,
                    opts,
                ) {
                    Ok(n) => n,
                    Err(e @ OtterzipError::ZipBombSuspected { .. }) => {
                        bomb_err = Some(e);
                        return Ok(false);
                    }
                    Err(e) => {
                        return Err(sevenz_rust2::Error::Other(e.to_string().into()));
                    }
                };
                use std::io::Write as _;
                writer.flush().map_err(map_sevenz_err_io)?;
                crate::archive::__apply_extract_mtime(writer.get_ref(), pod.modified, opts);
                crate::archive::__apply_extract_mode(writer.get_ref(), crate::archive::__unix_mode_of(pod.attributes, pod.host_os), opts);
                // PR-7A: MOTW propagation. Best-effort.
                if let Some(payload) = motw_payload {
                    if let Err(e) = crate::motw::write_zone_identifier(&out_path, payload) {
                        tracing::warn!(
                            target: "otterzip::motw",
                            path = %out_path.display(),
                            error = %e,
                            "MOTW propagation skipped (7z extract)"
                        );
                    }
                }
                let mut r = report_cell.borrow_mut();
                r.bytes_written += written;
                r.entries_extracted += 1;
                Ok(true)
            })
            .map_err(map_sevenz_err)?;

        if let Some(err) = bomb_err {
            return Err(err);
        }
        if let Some(orig) = traversal_err {
            return Err(OtterzipError::PathTraversalBlocked(orig));
        }
        if canceled {
            return Err(OtterzipError::Canceled);
        }
        Ok(())
    }
}

fn open_reader(path: &Path, password: Option<&Zeroizing<String>>) -> Result<SevenZReader<File>> {
    let pw = match password {
        Some(p) => Password::from(p.as_str()),
        None => Password::empty(),
    };
    SevenZReader::open(path, pw).map_err(map_sevenz_err)
}

/// 7z method id for AES-256-SHA-256 (the only encryption 7z defines).
const AES256_SHA256_METHOD_ID: &[u8] = &[0x06, 0xF1, 0x07, 0x01];

/// Whether file `index`'s compression block carries an AES-256 coder. 7z stores
/// encryption as a coder in the folder/block method chain, not on the file
/// entry, so it can only be read via the archive's `stream_map` → `blocks`.
/// Entries with no stream (directories, empty files) map to `None` → false.
fn sevenz_entry_encrypted(archive: &sevenz_rust2::Archive, index: usize) -> bool {
    archive
        .stream_map
        .file_block_index
        .get(index)
        .and_then(|b| *b)
        .and_then(|bi| archive.blocks.get(bi))
        .is_some_and(|block| {
            block
                .coders
                .iter()
                .any(|c| c.encoder_method_id() == AES256_SHA256_METHOD_ID)
        })
}

fn meta_to_entry(entry: &SevenZArchiveEntry, encrypted: bool) -> Entry {
    let modified = unix_seconds_from_filetime(entry.last_modified_date.into())
        .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s)));
    Entry {
        path: entry.name.clone(),
        is_directory: entry.is_directory,
        is_symlink: false, // 7z does not encode POSIX symlinks in metadata.
        uncompressed_size: entry.size,
        compressed_size: entry.compressed_size,
        compression: CompressionMethod::Lzma2,
        encryption: if encrypted {
            EncryptionMethod::Aes256
        } else {
            EncryptionMethod::None
        },
        crc32: if entry.has_crc {
            Some(entry.crc as u32)
        } else {
            None
        },
        modified,
        accessed: None,
        created: None,
        // Windows attributes; with the 0x8000 flag the high 16 bits hold a Unix st_mode.
        attributes: if entry.has_windows_attributes { entry.windows_attributes } else { 0 },
        comment: None,
        host_os: HostOs::Unknown,
    }
}

/// Read an entry's data we don't want to the end. In a solid block every
/// entry is a slice of one decoder stream, and sevenz-rust2 doesn't skip what
/// a callback leaves unread: the next entry would start in the middle of this
/// one and come out wrong (or fail its CRC).
fn skip_body(body: &mut dyn std::io::Read) -> std::result::Result<(), sevenz_rust2::Error> {
    io::copy(body, &mut io::sink()).map(|_| ()).map_err(map_sevenz_err_io)
}

/// 7z stores timestamps as Windows FILETIME (100-ns ticks since 1601-01-01).
/// We convert to Unix epoch seconds; values before 1970 are clamped to 0.
fn unix_seconds_from_filetime(ft: u64) -> Option<u64> {
    // 1601-01-01 → 1970-01-01 = 11_644_473_600 seconds.
    const FT_TO_UNIX_DELTA_SECS: u64 = 11_644_473_600;
    const FT_TICKS_PER_SEC: u64 = 10_000_000;
    let secs = ft / FT_TICKS_PER_SEC;
    secs.checked_sub(FT_TO_UNIX_DELTA_SECS)
}

fn map_sevenz_err(e: sevenz_rust2::Error) -> OtterzipError {
    use sevenz_rust2::Error as E;
    match e {
        E::Io(io, _) => OtterzipError::Io(io),
        E::PasswordRequired | E::ChecksumVerificationFailed => OtterzipError::WrongPassword,
        E::MaybeBadPassword(_) => OtterzipError::WrongPassword,
        other => OtterzipError::BackendError(other.to_string()),
    }
}

fn map_sevenz_err_io(e: io::Error) -> sevenz_rust2::Error {
    sevenz_rust2::Error::Other(e.to_string().into())
}

