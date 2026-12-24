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
        let folder = try CopyFolder()
        defer { folder.remove() }
        return try work(try stableCopy(
            of: storePath,
            in: folder.url,
            maxAttempts: maxAttempts,
            retryDelayNanoseconds: retryDelayNanoseconds,
            afterMainCopyHook: afterMainCopyHook
        ))
    }

    /// Keeps the copy while `work` waits, for example for the core, and removes it on every return and error.
    static func holdingReadOnlyCopy<T>(
        of storePath: String,
        work: (Snapshot) async throws -> T
    ) async throws -> T {
        let folder = try CopyFolder()
        defer { folder.remove() }
        return try await work(try stableCopy(
            of: storePath,
            in: folder.url,
            maxAttempts: defaultMaxAttempts,
            retryDelayNanoseconds: defaultRetryDelayNanoseconds,
            afterMainCopyHook: nil
        ))
    }

    private static let folderPrefix = "lina-channel-copy-"
    private static let lockName = ".lina-copy.lock"

    /// The private folder of one copy. It holds a lock while the copy is in use, and the system drops that lock when the
    /// process ends, however it ends. So a folder whose lock is free belongs to nobody any more.
    private struct CopyFolder {
        let url: URL
        private let lock: Int32

        init() throws {
            let files = FileManager.default
            let id = UUID().uuidString
            // Only a folder that is already locked gets the name removeLeftovers looks for.
            let staged = files.temporaryDirectory.appendingPathComponent("lina-channel-new-\(id)")
            url = files.temporaryDirectory.appendingPathComponent(folderPrefix + id)
            try files.createDirectory(
                at: staged,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            lock = open(staged.path + "/" + lockName, O_CREAT | O_EXCL | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0o600)
            guard lock >= 0, flock(lock, LOCK_EX | LOCK_NB) == 0, rename(staged.path, url.path) == 0 else {
                if lock >= 0 { close(lock) }
                try? files.removeItem(at: staged)
                throw ChannelReadError.storeUnreadable
            }
        }

        func remove() {
            try? StoreSnapshotCopy.remove(url)
            close(lock)
        }
    }

    /// The lock file goes last, so the next start can finish a removal that was cut short.
    private static func remove(_ folder: URL) throws {
        let files = FileManager.default
        for name in try files.contentsOfDirectory(atPath: folder.path) where name != lockName {
            try files.removeItem(at: folder.appendingPathComponent(name))
        }
        try files.removeItem(at: folder)
    }

    /// Removes the copies of processes that ended during a read, and returns how many it could not remove. A copy that
    /// this or another running Helper uses is locked and stays. A folder without a lock file stays as well: a Helper
    /// from before the lock may still use it.
    static func removeLeftovers() -> Int {
        let files = FileManager.default
        var failed = 0
        for name in (try? files.contentsOfDirectory(atPath: files.temporaryDirectory.path)) ?? []
        where name.hasPrefix(folderPrefix) && UUID(uuidString: String(name.dropFirst(folderPrefix.count))) != nil {
            let folder = files.temporaryDirectory.appendingPathComponent(name)
            guard let lock = lockIfAbandoned(folder) else { continue }
            defer { close(lock) }
            do { try remove(folder) } catch where files.fileExists(atPath: folder.path) { failed += 1 } catch {
                // Its owner or another start had just removed it.
            }
        }
        return failed
    }

    private static func lockIfAbandoned(_ folder: URL) -> Int32? {
        let directory = open(folder.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard directory >= 0 else { return nil }
        defer { close(directory) }
        var info = stat()
        guard fstat(directory, &info) == 0, info.st_uid == getuid() else { return nil }
        let lock = openat(directory, lockName, O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard lock >= 0 else { return nil }
        guard fstat(lock, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == getuid(),
              info.st_nlink == 1, flock(lock, LOCK_EX | LOCK_NB) == 0 else {
            close(lock)
            return nil
        }
        return lock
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
