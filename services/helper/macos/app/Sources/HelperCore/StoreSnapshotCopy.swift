import Foundation
import Darwin

/// Copies a SQLite store and its `-wal` / `-shm` siblings into a private temporary directory so
/// channel readers open only the copy and never write to an app's own files.
/// Retries if the source store or its WAL sidecars change mid-copy (for example during a live
/// write or WAL checkpoint/reset).
public enum StoreSnapshotCopy {
    public static let defaultMaxAttempts = 4
    private static let defaultRetryDelayNanoseconds: UInt64 = 10_000_000
    // Bytes 0..<32 of the main SQLite file include the change counter (24..<28) and page count
    // (28..<32), or the salt and leading encrypted header bytes for SQLCipher stores.
    private static let mainHeaderFingerprintBytes = 32
    // Bytes 0..<32 of a SQLite WAL file cover the full WAL header including checkpoint sequence
    // (12..<16) and salt-1/salt-2 (16..<24).
    private static let walHeaderFingerprintBytes = 32
    // Bytes 0..<48 of a SQLite SHM file cover the first WAL-index header copy.
    private static let shmHeaderFingerprintBytes = 48

    public struct Snapshot: Sendable {
        public let directory: URL
        public let mainFile: URL
        public let walFile: URL?
        public let shmFile: URL?
    }

    private struct FileFingerprint: Equatable {
        let device: dev_t
        let inode: ino_t
        let size: off_t
        let mtimeSec: Int
        let mtimeNsec: Int
        let headerBytes: Data
    }

    private struct StoreFingerprint: Equatable {
        let main: FileFingerprint
        let wal: FileFingerprint?
        let shm: FileFingerprint?
    }

    public static func withReadOnlyCopy<T>(
        of storePath: String,
        maxAttempts: Int = defaultMaxAttempts,
        work: (Snapshot) throws -> T
    ) throws -> T {
        try withReadOnlyCopy(
            of: storePath,
            maxAttempts: maxAttempts,
            retryDelayNanoseconds: defaultRetryDelayNanoseconds,
            afterMainCopyHook: nil,
            work: work
        )
    }

    internal static func withReadOnlyCopy<T>(
        of storePath: String,
        maxAttempts: Int = defaultMaxAttempts,
        retryDelayNanoseconds: UInt64 = defaultRetryDelayNanoseconds,
        afterMainCopyHook: ((Int) throws -> Void)? = nil,
        work: (Snapshot) throws -> T
    ) throws -> T {
        let tempDir = try makePrivateDirectory()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        return try work(try stableCopy(
            of: storePath,
            in: tempDir,
            maxAttempts: maxAttempts,
            retryDelayNanoseconds: retryDelayNanoseconds,
            afterMainCopyHook: afterMainCopyHook
        ))
    }

    /// Keeps the copy while `work` waits, for example for the core, and removes it on every way out.
    static func holdingReadOnlyCopy<T>(
        of storePath: String,
        work: (Snapshot) async throws -> T
    ) async throws -> T {
        let tempDir = try makePrivateDirectory()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        return try await work(try stableCopy(
            of: storePath,
            in: tempDir,
            maxAttempts: defaultMaxAttempts,
            retryDelayNanoseconds: defaultRetryDelayNanoseconds,
            afterMainCopyHook: nil
        ))
    }

    private static func makePrivateDirectory() throws -> URL {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lina-channel-copy-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(
            at: tempDir,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
        return tempDir
    }

    private static func stableCopy(
        of storePath: String,
        in tempDir: URL,
        maxAttempts: Int,
        retryDelayNanoseconds: UInt64,
        afterMainCopyHook: ((Int) throws -> Void)?
    ) throws -> Snapshot {
        let attempts = max(1, maxAttempts)
        let baseName = (storePath as NSString).lastPathComponent
        let destMain = tempDir.appendingPathComponent(baseName)
        let walSource = storePath + "-wal"
        let destWal = tempDir.appendingPathComponent(baseName + "-wal")
        let shmSource = storePath + "-shm"
        let destShm = tempDir.appendingPathComponent(baseName + "-shm")

        var stableSnapshot: Snapshot?
        for attempt in 1...attempts {
            try? FileManager.default.removeItem(at: destMain)
            try? FileManager.default.removeItem(at: destWal)
            try? FileManager.default.removeItem(at: destShm)

            let before = try captureStoreFingerprint(
                mainPath: storePath,
                walPath: walSource,
                shmPath: shmSource
            )

            guard let copiedMain = try copyFileReadOnly(
                from: storePath,
                to: destMain,
                required: true,
                headerLength: mainHeaderFingerprintBytes
            ) else {
                throw ChannelReadError.storeMissing
            }

            if let afterMainCopyHook {
                try afterMainCopyHook(attempt)
            }

            let copiedWal = try copyFileReadOnly(
                from: walSource,
                to: destWal,
                required: false,
                headerLength: walHeaderFingerprintBytes
            )
            let copiedShm = try copyFileReadOnly(
                from: shmSource,
                to: destShm,
                required: false,
                headerLength: shmHeaderFingerprintBytes
            )

            let after = try captureStoreFingerprint(
                mainPath: storePath,
                walPath: walSource,
                shmPath: shmSource
            )

            let copied = StoreFingerprint(main: copiedMain, wal: copiedWal, shm: copiedShm)
            if before == copied && copied == after {
                stableSnapshot = Snapshot(
                    directory: tempDir,
                    mainFile: destMain,
                    walFile: copiedWal != nil ? destWal : nil,
                    shmFile: copiedShm != nil ? destShm : nil
                )
                break
            }

            if attempt < attempts && retryDelayNanoseconds > 0 {
                var req = timespec(
                    tv_sec: Int(retryDelayNanoseconds / 1_000_000_000),
                    tv_nsec: Int(retryDelayNanoseconds % 1_000_000_000)
                )
                nanosleep(&req, nil)
            }
        }

        guard let snapshot = stableSnapshot else {
            throw ChannelReadError.storeUnreadable
        }
        return snapshot
    }

    private static func captureStoreFingerprint(
        mainPath: String,
        walPath: String,
        shmPath: String
    ) throws -> StoreFingerprint {
        guard let main = try captureFileFingerprint(
            at: mainPath,
            required: true,
            headerLength: mainHeaderFingerprintBytes
        ) else {
            throw ChannelReadError.storeMissing
        }
        let wal = try captureFileFingerprint(
            at: walPath,
            required: false,
            headerLength: walHeaderFingerprintBytes
        )
        let shm = try captureFileFingerprint(
            at: shmPath,
            required: false,
            headerLength: shmHeaderFingerprintBytes
        )
        return StoreFingerprint(main: main, wal: wal, shm: shm)
    }

    private static func captureFileFingerprint(
        at path: String,
        required: Bool,
        headerLength: Int
    ) throws -> FileFingerprint? {
        let fd = open(path, O_RDONLY | O_CLOEXEC)
        if fd < 0 {
            let err = errno
            if err == EACCES || err == EPERM {
                throw ChannelReadError.grantRefused
            }
            if err == ENOENT {
                if required {
                    throw ChannelReadError.storeMissing
                }
                return nil
            }
            throw ChannelReadError.storeUnreadable
        }
        defer { close(fd) }
        return try captureFingerprint(fd: fd, headerLength: headerLength)
    }

    private static func captureFingerprint(fd: Int32, headerLength: Int) throws -> FileFingerprint {
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG else {
            throw ChannelReadError.storeUnreadable
        }

        let toRead = min(headerLength, max(0, Int(info.st_size)))
        var header = Data()
        if toRead > 0 {
            var buf = [UInt8](repeating: 0, count: toRead)
            var offset = 0
            while offset < toRead {
                let n = buf.withUnsafeMutableBytes { ptr in
                    pread(fd, ptr.baseAddress!.advanced(by: offset), toRead - offset, off_t(offset))
                }
                if n < 0 {
                    if errno == EINTR { continue }
                    throw ChannelReadError.storeUnreadable
                }
                if n == 0 { break }
                offset += n
            }
            header = Data(buf.prefix(offset))
        }

        return FileFingerprint(
            device: info.st_dev,
            inode: info.st_ino,
            size: info.st_size,
            mtimeSec: info.st_mtimespec.tv_sec,
            mtimeNsec: info.st_mtimespec.tv_nsec,
            headerBytes: header
        )
    }

    private static func copyFileReadOnly(
        from source: String,
        to destination: URL,
        required: Bool,
        headerLength: Int
    ) throws -> FileFingerprint? {
        let srcFD = open(source, O_RDONLY | O_CLOEXEC)
        if srcFD < 0 {
            let err = errno
            if err == EACCES || err == EPERM {
                throw ChannelReadError.grantRefused
            }
            if err == ENOENT {
                if required {
                    throw ChannelReadError.storeMissing
                }
                return nil
            }
            throw ChannelReadError.storeUnreadable
        }
        defer { close(srcFD) }

        let fingerprint = try captureFingerprint(fd: srcFD, headerLength: headerLength)

        let dstFD = open(destination.path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o600)
        guard dstFD >= 0 else {
            throw ChannelReadError.storeUnreadable
        }
        defer { close(dstFD) }

        var buffer = [UInt8](repeating: 0, count: 65_536)
        while true {
            let readCount = buffer.withUnsafeMutableBytes { ptr in
                read(srcFD, ptr.baseAddress, ptr.count)
            }
            if readCount < 0 {
                if errno == EINTR { continue }
                throw ChannelReadError.storeUnreadable
            }
            if readCount == 0 { break }
            var written = 0
            while written < readCount {
                let n = buffer.withUnsafeBytes { ptr in
                    write(dstFD, ptr.baseAddress!.advanced(by: written), readCount - written)
                }
                if n < 0 {
                    if errno == EINTR { continue }
                    throw ChannelReadError.storeUnreadable
                }
                written += n
            }
        }
        return fingerprint
    }
}
