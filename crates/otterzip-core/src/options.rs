//! Extract/Create option types. See `rust-core-api.md` §1.5.

use std::path::PathBuf;

use zeroize::Zeroizing;

use crate::format::{ArchiveFormat, CompressionMethod, EncryptionMethod};

#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OverwritePolicy {
    Never = 0,
    Always = 1,
    IfNewer = 2,
    AskCallback = 3,
    /// Keep both: when the output path already exists, extract to a
    /// non-colliding sibling (`name (2).ext`) instead of overwriting or
    /// skipping. Windows Explorer / Bandizip "keep both" behavior — the
    /// safest *choice* (never loses data), which is why the GUI selects it by
    /// default (`Settings_OverwritePolicy`). The core [`ExtractOptions`]
    /// struct default stays the conservative `Never` so a direct library
    /// caller fails loudly on a collision rather than silently renaming.
    /// Applies to file entries only; directory entries merge as usual.
    Rename = 4,
}

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub destination: PathBuf,
    pub overwrite: OverwritePolicy,
    pub flatten_paths: bool,
    pub preserve_permissions: bool,
    pub preserve_timestamps: bool,
    pub follow_symlinks: bool,
    pub block_path_traversal: bool,
    /// ZIP-bomb defence. Per `domain-model.md` §5: when an entry's
    /// uncompressed-to-compressed ratio strictly exceeds this threshold,
    /// extraction aborts with [`crate::OtterzipError::BackendError`] tagged
    /// `"zip-bomb-suspected"`. `0` disables the check entirely. Default 1000
    /// matches the documented heuristic; legitimate text-heavy archives
    /// rarely exceed ~200:1 so 1000 is a safe headroom.
    pub max_compression_ratio: u32,
    /// Phase 7 — second-line zip-bomb defence. When the cumulative
    /// uncompressed/compressed ratio across all entries exceeds this
    /// threshold, extraction aborts. Per-entry attacks fly under the
    /// `max_compression_ratio` radar by spreading data across many small
    /// entries; this gate watches the aggregate. `0` disables it.
    pub max_total_compression_ratio: u32,
    /// Phase 7 — absolute cap on bytes written during a single
    /// `extract_all` call. Prevents pathological archives from filling
    /// the disk regardless of ratio. `0` disables.
    pub max_total_output_bytes: u64,
    pub entry_filter: Option<Vec<String>>,
    pub password: Option<Zeroizing<String>>,
    /// Phase 7 (PR-7A) — propagate Mark-of-the-Web (Zone.Identifier ADS)
    /// from the source archive to every extracted file. When the archive
    /// itself carries `archive.zip:Zone.Identifier` (e.g. from a browser
    /// download), we duplicate that ADS onto each output file so Windows'
    /// SmartScreen / UAC keep showing the right warnings on subsequent
    /// execution.
    ///
    /// Default: `true` (security-first). Toggle: `Settings_PreserveZoneIdentifier`.
    /// Windows-only; on other platforms the writer is a no-op regardless.
    pub preserve_zone_identifier: bool,
    /// Leave out the macOS metadata Mac-made archives carry: everything under
    /// a `__MACOSX/` folder (the resource-fork shadows Finder's "Compress"
    /// adds to every zip) and `AppleDouble` `._name` files (extended
    /// attributes, common in tarballs made on a Mac). Neither is user content; outside
    /// Archive Utility it only shows up as clutter. Skipped entries count in
    /// `ExtractReport::entries_skipped`. See [`is_macos_metadata`].
    ///
    /// Default: `false` — extract everything (the behaviour before ABI v10).
    pub skip_macos_metadata: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            destination: PathBuf::new(),
            overwrite: OverwritePolicy::Never,
            flatten_paths: false,
            preserve_permissions: true,
            preserve_timestamps: true,
            follow_symlinks: false,
            block_path_traversal: true,
            max_compression_ratio: 1000,
            // Cumulative ratio threshold, matched to the per-entry cap above.
            // 100 was too tight: a single legitimately-compressible entry
            // (logs, CSVs, repeated/sparse data commonly hit 200-500:1, and
            // an all-repeats file can exceed that) tripped the aggregate gate
            // even though the per-entry gate allows 1000:1 — the aggregate
            // being LOWER than the per-entry cap made that headroom
            // unreachable whenever an archive had few entries. The real
            // backstop against decompression bombs is `max_total_output_bytes`
            // (16 GiB absolute); this ratio gate is a secondary heuristic, so
            // 1000 keeps it consistent while still stopping the classic
            // "1 GB unpacks to 4 PB" bombs (ratios in the millions) cold.
            max_total_compression_ratio: 1000,
            // Hard ceiling: 16 GiB. Larger legitimate archives are rare;
            // callers who need more pass the explicit override.
            max_total_output_bytes: 16 * 1024 * 1024 * 1024,
            entry_filter: None,
            password: None,
            preserve_zone_identifier: true,
            skip_macos_metadata: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub format: ArchiveFormat,
    pub compression: CompressionMethod,
    pub compression_level: u8,
    pub encryption: EncryptionMethod,
    pub password: Option<Zeroizing<String>>,
    pub volume_size_bytes: Option<u64>,
    pub solid: bool,
    pub preserve_permissions: bool,
    pub preserve_timestamps: bool,
    pub thread_count: Option<u32>,
    /// Phase 6+ — skip filesystem-noise files when adding a directory tree.
    /// Matches the basenames listed in [`SYSTEM_METADATA_FILES`] and the
    /// folder names in [`SYSTEM_METADATA_FOLDERS`] (case-insensitive on
    /// Windows-style platforms; we apply ASCII case-insensitive everywhere
    /// for predictable cross-platform behavior). AppleDouble shadow files
    /// (`._<name>`) are also dropped via prefix match.
    ///
    /// Default: `true`. The toggle lives in `Settings_ExcludeSystemMetadata`.
    pub exclude_system_metadata: bool,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            format: ArchiveFormat::Zip,
            compression: CompressionMethod::Deflate,
            // Level 3 is the sweet-spot Bandizip uses as its
            // "Fast Drag and Drop" baseline (their public 3 min 22 s
            // wall-clock on the user's 9.5 GB reproducer was measured
            // against that preset). Throughput is ~2× level 5 / ~3×
            // level 9 on real deflate-friendly inputs, while archive
            // size grows only 3–5 % on average corpora (much of the
            // user's input is already-compressed payload that
            // smart-store routes around anyway, so the size delta
            // ends up smaller than the synthetic-fixture worst case).
            compression_level: 3,
            encryption: EncryptionMethod::None,
            password: None,
            volume_size_bytes: None,
            solid: false,
            preserve_permissions: true,
            preserve_timestamps: true,
            thread_count: None,
            exclude_system_metadata: true,
        }
    }
}

/// Basenames that count as OS noise. Matched case-insensitively (ASCII).
pub const SYSTEM_METADATA_FILES: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "ehthumbs.db",
    "ehthumbs_vista.db",
    "desktop.ini",
];

/// Folder names that count as OS noise. Matched case-insensitively (ASCII)
/// against any path component, so `parent/$Recycle.Bin/foo.txt` is excluded.
pub const SYSTEM_METADATA_FOLDERS: &[&str] = &[
    "$RECYCLE.BIN",
    "$Recycle.Bin",
    "System Volume Information",
    ".Spotlight-V100",
    ".Trashes",
    ".AppleDouble",
    ".fseventsd",
    ".TemporaryItems",
];

/// Returns `true` for an archive entry that is macOS metadata, not user content.
///
/// That is any path inside a `__MACOSX` folder, or an `AppleDouble` shadow
/// file (`._<name>`). `entry_path` is the in-archive path (`/` or `\`
/// separated). Used by [`ExtractOptions::skip_macos_metadata`].
#[must_use]
pub fn is_macos_metadata(entry_path: &str) -> bool {
    let mut last = "";
    for component in entry_path.split(['/', '\\']).filter(|c| !c.is_empty()) {
        if component == "__MACOSX" {
            return true;
        }
        last = component;
    }
    last.len() > 2 && last.starts_with("._")
}

/// Returns `true` if the given path's basename / any component matches the
/// OS-noise lists above, or if the basename is an AppleDouble shadow
/// (`._<rest>`).
pub fn is_system_metadata(path: &std::path::Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with("._") {
            return true;
        }
        if SYSTEM_METADATA_FILES
            .iter()
            .any(|f| name.eq_ignore_ascii_case(f))
        {
            return true;
        }
    }
    for comp in path.components() {
        if let std::path::Component::Normal(s) = comp {
            if let Some(s) = s.to_str() {
                if SYSTEM_METADATA_FOLDERS
                    .iter()
                    .any(|f| s.eq_ignore_ascii_case(f))
                {
                    return true;
                }
            }
        }
    }
    false
}
