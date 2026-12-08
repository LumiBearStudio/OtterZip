// OtterZip.Interop — managed Archive facade over the native handle.
//
// Mirrors otterzip_core::Archive but with .NET ergonomics:
//   - IDisposable for handle lifecycle
//   - async-friendly ExtractAllAsync wrapping the synchronous native call
//   - IProgress<T> for UI thread marshaling

using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

using OtterZip.Interop.Native;

namespace OtterZip.Interop;

/// <summary>
/// Managed wrapper around a native <c>OtterzipArchive</c> handle.
/// Single-threaded by contract — do not share an instance across threads.
/// </summary>
public sealed class Archive : IDisposable
{
    private IntPtr _handle;
    private readonly string _path;
    private readonly ArchiveFormat _format;

    private Archive(IntPtr handle, string path, ArchiveFormat format)
    {
        _handle = handle;
        _path = path;
        _format = format;
    }

    public string Path => _path;

    public ArchiveFormat Format => _format;

    /// <summary>Open an existing archive in read mode.</summary>
    public static Archive Open(string path) => OpenInternal(path, password: null);

    /// <summary>Open an encrypted archive with the given password.</summary>
    public static Archive OpenWithPassword(string path, string password)
    {
        ArgumentException.ThrowIfNullOrEmpty(password);
        return OpenInternal(path, password);
    }

    /// <summary>
    /// Open a split / spanned archive given every volume path in disk
    /// order (volume 1 → last). The native side concatenates the
    /// volumes into one virtual byte stream so the standard extract
    /// pipeline can read across them — the user-visible archive has
    /// the same Format / IsEncrypted / Entries surface as a single
    /// file.
    ///
    /// Currently wired for ZIP / ZIPX volumes only. 7z spanning falls
    /// through to <see cref="OtterzipException"/> with UnsupportedFormat.
    /// </summary>
    public static Archive OpenMulti(IReadOnlyList<string> volumePaths)
    {
        ArgumentNullException.ThrowIfNull(volumePaths);
        if (volumePaths.Count == 0)
        {
            throw new ArgumentException("at least one volume required", nameof(volumePaths));
        }
        OtterzipLibrary.Initialize();

        var (packed, offsets, lengths) = PackVolumePaths(volumePaths);
        IntPtr handle = CallArchiveOpenMulti(packed, offsets, lengths, volumePaths.Count);

        if (handle == IntPtr.Zero)
        {
            throw new OtterzipException(-1, "otterzip_archive_open_multi returned OK but null handle");
        }
        if (NativeMethods.ArchiveFormat(handle, out uint fmt) != 0)
        {
            NativeMethods.ArchiveClose(handle);
            throw new OtterzipException(-1, "otterzip_archive_format failed");
        }
        return new Archive(handle, volumePaths[0], (ArchiveFormat)fmt);
    }

    /// <summary>
    /// Pack every path into one contiguous UTF-8 buffer and remember
    /// each path's byte offset + length so the native side can rebuild
    /// PathBuf entries without scanning for separators. Honours the
    /// "no null terminator in FFI strings" rule from CLAUDE.md while
    /// keeping the call AOT-friendly (no per-path AllocHGlobal).
    /// </summary>
    private static (byte[] packed, nuint[] offsets, nuint[] lengths) PackVolumePaths(
        IReadOnlyList<string> volumePaths)
    {
        var pathLengths = new nuint[volumePaths.Count];
        var pathOffsets = new nuint[volumePaths.Count];
        int totalBytes = 0;
        var encoded = new byte[volumePaths.Count][];
        for (int i = 0; i < volumePaths.Count; i++)
        {
            string v = volumePaths[i];
            if (string.IsNullOrEmpty(v))
            {
                throw new ArgumentException("volume path is null or empty", nameof(volumePaths));
            }
            encoded[i] = Encoding.UTF8.GetBytes(v);
            pathOffsets[i] = (nuint)totalBytes;
            pathLengths[i] = (nuint)encoded[i].Length;
            totalBytes += encoded[i].Length;
        }
        var packed = new byte[totalBytes];
        int writeCursor = 0;
        for (int i = 0; i < encoded.Length; i++)
        {
            Buffer.BlockCopy(encoded[i], 0, packed, writeCursor, encoded[i].Length);
            writeCursor += encoded[i].Length;
        }
        return (packed, pathOffsets, pathLengths);
    }

    private static IntPtr CallArchiveOpenMulti(byte[] packed, nuint[] offsets, nuint[] lengths, int count)
    {
        IntPtr handle;
        unsafe
        {
            fixed (byte* pbuf = packed)
            fixed (nuint* poff = offsets)
            fixed (nuint* plen = lengths)
            {
                int rc = NativeMethods.ArchiveOpenMulti(
                    pbuf,
                    (nuint)packed.Length,
                    poff,
                    plen,
                    (nuint)count,
                    mode: 0, // OpenMode::Read
                    out handle);
                ThrowIfError(rc);
            }
        }
        return handle;
    }

    private static Archive OpenInternal(string path, string? password)
    {
        ArgumentException.ThrowIfNullOrEmpty(path);
        OtterzipLibrary.Initialize();

        IntPtr handle;
        unsafe
        {
            var pathBytes = Encoding.UTF8.GetBytes(path);
            byte[]? pwBytes = password is null ? null : Encoding.UTF8.GetBytes(password);
            fixed (byte* p = pathBytes)
            fixed (byte* pw = pwBytes)
            {
                int rc = NativeMethods.ArchiveOpen(
                    p,
                    (nuint)pathBytes.Length,
                    mode: 0, // OpenMode::Read
                    passwordUtf8: pw,
                    passwordLen: pwBytes is null ? (nuint)0 : (nuint)pwBytes.Length,
                    out handle);
                ThrowIfError(rc);
            }
        }

        if (handle == IntPtr.Zero)
        {
            throw new OtterzipException(-1, "otterzip_archive_open returned OK but null handle");
        }
        if (NativeMethods.ArchiveFormat(handle, out uint fmt) != 0)
        {
            NativeMethods.ArchiveClose(handle);
            throw new OtterzipException(-1, "otterzip_archive_format failed");
        }
        return new Archive(handle, path, (ArchiveFormat)fmt);
    }

    /// <summary>
    /// Returns true when the archive needs a password to extract any
    /// entry. Used by the host UI to decide whether to surface the
    /// password field in the inline ExtractPanel up-front rather than
    /// catching a WrongPassword exception mid-extract.
    /// </summary>
    public bool IsEncrypted()
    {
        EnsureOpen();
        ThrowIfError(NativeMethods.ArchiveIsEncrypted(_handle, out byte outBool));
        return outBool != 0;
    }

    /// <summary>Detect a file's archive format without opening it.</summary>
    public static ArchiveFormat DetectFormat(string path)
    {
        ArgumentException.ThrowIfNullOrEmpty(path);
        OtterzipLibrary.Initialize();

        unsafe
        {
            var pathBytes = Encoding.UTF8.GetBytes(path);
            fixed (byte* p = pathBytes)
            {
                int rc = NativeMethods.DetectFormat(p, (nuint)pathBytes.Length, out uint fmt);
                ThrowIfError(rc);
                return (ArchiveFormat)fmt;
            }
        }
    }

    /// <summary>Enumerate every entry in this archive.</summary>
    public IReadOnlyList<EntryInfo> ReadEntries()
    {
        EnsureOpen();
        IntPtr iter;
        ThrowIfError(NativeMethods.IteratorNew(_handle, out iter));
        try
        {
            var list = new List<EntryInfo>();
            unsafe
            {
                var view = default(OtterzipEntryView);
                while (true)
                {
                    int rc = NativeMethods.IteratorNext(iter, &view);
                    if (rc == -25 /* IteratorEnd */)
                    {
                        break;
                    }
                    ThrowIfError(rc);

                    var path = NativeMethods.Utf8(view.PathUtf8, view.PathLen) ?? string.Empty;
                    var comment = NativeMethods.Utf8(view.CommentUtf8, view.CommentLen);
                    list.Add(new EntryInfo
                    {
                        Path = path,
                        IsDirectory = view.IsDirectory != 0,
                        IsSymlink = view.IsSymlink != 0,
                        IsEncrypted = view.IsEncrypted != 0,
                        UncompressedSize = view.UncompressedSize,
                        CompressedSize = view.CompressedSize,
                        ModifiedUnixMs = view.ModifiedUnixMs,
                        Comment = comment,
                    });
                }
            }
            return list;
        }
        finally
        {
            NativeMethods.IteratorFree(iter);
        }
    }

    /// <summary>
    /// Extract every entry under <paramref name="destination"/>. Runs on a
    /// background thread; progress and cancellation are marshaled through
    /// .NET conventions.
    /// </summary>
    public Task<ExtractReport> ExtractAllAsync(
        string destination,
        OverwritePolicy overwrite = OverwritePolicy.Always,
        IProgress<ProgressUpdate>? progress = null,
        bool preserveZoneIdentifier = true,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(destination);
        EnsureOpen();
        Directory.CreateDirectory(destination);

        return Task.Run(
            () => ExtractAllSync(destination, overwrite, progress, preserveZoneIdentifier, cancellationToken),
            cancellationToken);
    }

    private ExtractReport ExtractAllSync(
        string destination,
        OverwritePolicy overwrite,
        IProgress<ProgressUpdate>? progress,
        bool preserveZoneIdentifier,
        CancellationToken cancellationToken)
    {
        unsafe
        {
            var destBytes = Encoding.UTF8.GetBytes(destination);
            fixed (byte* destPtr = destBytes)
            {
                var opts = BuildDefaultExtractOptions(
                    destPtr, destBytes.Length, overwrite, preserveZoneIdentifier);
                return InvokeNativeExtract(&opts, progress, cancellationToken);
            }
        }
    }

    private static unsafe OtterzipExtractOptions BuildDefaultExtractOptions(
        byte* destPtr, int destLen, OverwritePolicy overwrite, bool preserveZoneIdentifier)
    {
        return new OtterzipExtractOptions
        {
            DestinationUtf8 = destPtr,
            DestinationLen = (nuint)destLen,
            OverwritePolicy = (uint)overwrite,
            FlattenPaths = 0,
            PreservePermissions = 1,
            PreserveTimestamps = 1,
            FollowSymlinks = 0,
            BlockPathTraversal = 1,
            PreserveZoneIdentifier = preserveZoneIdentifier ? (byte)1 : (byte)0,
            SkipMacosMetadata = 0, // Windows keeps __MACOSX / ._ entries, as before
            Reserved2 = 0,
            MaxCompressionRatio = 1000,
            // Matched to the per-entry cap. 100 was lower than the per-entry
            // 1000, so a single legitimately-compressible archive (logs, CSVs,
            // repeated data — 200-500:1 is normal) tripped the aggregate gate
            // with no way to proceed. The 16 GiB absolute byte cap below is
            // the real decompression-bomb backstop; this ratio is secondary.
            MaxTotalCompressionRatio = 1000,
            MaxTotalOutputBytes = 16UL * 1024 * 1024 * 1024,
            PasswordUtf8 = null,
            PasswordLen = 0,
            EntryFilterUtf8 = null,
            EntryFilterLen = 0,
        };
    }

    private unsafe ExtractReport InvokeNativeExtract(
        OtterzipExtractOptions* opts,
        IProgress<ProgressUpdate>? progress,
        CancellationToken cancellationToken)
    {
        var bridge = new ProgressBridge(progress, cancellationToken);
        var bridgeHandle = GCHandle.Alloc(bridge);
        try
        {
            OtterzipExtractReport reportNative;
            int rc = NativeMethods.ArchiveExtractAll(
                _handle,
                opts,
                progressCb: &ProgressBridge.UnmanagedTrampoline,
                userData: GCHandle.ToIntPtr(bridgeHandle),
                outReport: &reportNative);

            if (rc == -30 /* OperationCanceled */)
            {
                cancellationToken.ThrowIfCancellationRequested();
                throw new OperationCanceledException("otterzip extraction canceled");
            }
            ThrowIfError(rc);

            return new ExtractReport
            {
                EntriesExtracted = reportNative.EntriesExtracted,
                EntriesSkipped = reportNative.EntriesSkipped,
                BytesWritten = reportNative.BytesWritten,
                WarningsCount = reportNative.WarningsCount,
                ElapsedMs = reportNative.ElapsedMs,
            };
        }
        finally
        {
            bridgeHandle.Free();
        }
    }

    /// <summary>
    /// Verifies every entry's CRC32 and returns the number of corrupted
    /// entries (0 = archive is healthy). Phase 6+ "Verify after compress"
    /// setting calls this synchronously after a successful create.
    ///
    /// Backed by FFI <c>otterzip_archive_test</c> (ABI v5+).
    /// </summary>
    public Task<TestReport> TestAsync(CancellationToken cancellationToken = default)
    {
        EnsureOpen();
        return Task.Run(() =>
        {
            cancellationToken.ThrowIfCancellationRequested();
            return TestSync();
        }, cancellationToken);
    }

    private unsafe TestReport TestSync()
    {
        OtterzipTestReport reportNative;
        int rc = NativeMethods.ArchiveTest(
            _handle,
            progressCb: null,
            userData: IntPtr.Zero,
            outReport: &reportNative);
        ThrowIfError(rc);
        return new TestReport
        {
            EntriesTested = reportNative.EntriesTested,
            EntriesCorrupted = reportNative.EntriesCorrupted,
            ElapsedMs = reportNative.ElapsedMs,
        };
    }

    public void Dispose()
    {
        if (_handle != IntPtr.Zero)
        {
            NativeMethods.ArchiveClose(_handle);
            _handle = IntPtr.Zero;
        }
    }

    private void EnsureOpen()
    {
        ObjectDisposedException.ThrowIf(_handle == IntPtr.Zero, this);
    }

    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    private static void ThrowIfError(int rc)
    {
        if (rc != 0)
        {
            throw new OtterzipException(rc, NativeMethods.LastErrorMessage() ?? $"FFI error rc={rc}");
        }
    }

    /// <summary>
    /// Bridge holding an <see cref="IProgress{T}"/> + <see cref="CancellationToken"/>
    /// across the unmanaged callback boundary. AOT requires the trampoline to be
    /// a static <c>UnmanagedCallersOnly</c> method; we recover the bridge via
    /// <see cref="GCHandle"/>.
    /// Internal so the same bridge can be reused by
    /// <see cref="ArchiveBuilder"/> for the ABI v7 compress-progress path.
    /// </summary>
    internal sealed class ProgressBridge
    {
        private readonly IProgress<ProgressUpdate>? _progress;
        private readonly CancellationToken _cancellationToken;

        public ProgressBridge(IProgress<ProgressUpdate>? progress, CancellationToken token)
        {
            _progress = progress;
            _cancellationToken = token;
        }

        public int OnProgress(in OtterzipProgressView view)
        {
            if (_cancellationToken.IsCancellationRequested)
            {
                return -1;
            }
            if (_progress is not null)
            {
                string? entry;
                unsafe
                {
                    entry = NativeMethods.Utf8(view.CurrentEntryUtf8, view.CurrentEntryLen);
                }
                _progress.Report(new ProgressUpdate
                {
                    BytesProcessed = view.BytesProcessed,
                    BytesTotal = view.BytesTotal,
                    EntriesProcessed = view.EntriesProcessed,
                    EntriesTotal = view.EntriesTotal,
                    CurrentEntry = entry,
                    Phase = (ProgressPhase)view.Phase,
                    ElapsedMs = view.ElapsedMs,
                    CurrentEntryBytesProcessed = view.CurrentEntryBytesProcessed,
                    CurrentEntryBytesTotal = view.CurrentEntryBytesTotal,
                });
            }
            return 0;
        }

        [UnmanagedCallersOnly(CallConvs = new[] { typeof(System.Runtime.CompilerServices.CallConvCdecl) })]
        public static unsafe int UnmanagedTrampoline(OtterzipProgressView* progress, IntPtr userData)
        {
            try
            {
                if (userData == IntPtr.Zero || progress == null)
                {
                    return 0;
                }
                var handle = GCHandle.FromIntPtr(userData);
                if (handle.Target is ProgressBridge bridge)
                {
                    return bridge.OnProgress(*progress);
                }
                return 0;
            }
            catch
            {
                // Never let a managed exception propagate into native code.
                return -1;
            }
        }
    }
}

/// <summary>Lightweight, copy-on-read snapshot of a single archive entry.</summary>
public sealed class EntryInfo
{
    public required string Path { get; init; }
    public bool IsDirectory { get; init; }
    public bool IsSymlink { get; init; }
    public bool IsEncrypted { get; init; }
    public ulong UncompressedSize { get; init; }
    public ulong CompressedSize { get; init; }
    public long ModifiedUnixMs { get; init; }
    public string? Comment { get; init; }
}
