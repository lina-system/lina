import Foundation
import Darwin

/// Copies a SQLite store and its `-wal` / `-shm` siblings into a private temporary directory so
/// channel readers open only the copy and never write to an app's own files.
public enum StoreSnapshotCopy {
    public struct Snapshot: Sendable {
        public let directory: URL
        public let mainFile: URL
        public let walFile: URL?
        public let shmFile: URL?
    }

    public static func withReadOnlyCopy<T>(
        of storePath: String,
        work: (Snapshot) throws -> T
    ) throws -> T {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lina-channel-copy-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(
            at: tempDir,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
        defer {
            try? FileManager.default.removeItem(at: tempDir)
        }

        let baseName = (storePath as NSString).lastPathComponent
        let destMain = tempDir.appendingPathComponent(baseName)
        try copyFileReadOnly(from: storePath, to: destMain, required: true)

        let walSource = storePath + "-wal"
        let destWal = tempDir.appendingPathComponent(baseName + "-wal")
        let copiedWal = try copyFileReadOnly(from: walSource, to: destWal, required: false)

        let shmSource = storePath + "-shm"
        let destShm = tempDir.appendingPathComponent(baseName + "-shm")
        let copiedShm = try copyFileReadOnly(from: shmSource, to: destShm, required: false)

        let snapshot = Snapshot(
            directory: tempDir,
            mainFile: destMain,
            walFile: copiedWal ? destWal : nil,
            shmFile: copiedShm ? destShm : nil
        )
        return try work(snapshot)
    }

    @discardableResult
    private static func copyFileReadOnly(from source: String, to destination: URL, required: Bool) throws -> Bool {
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
                return false
            }
            throw ChannelReadError.storeUnreadable
        }
        defer { close(srcFD) }

        var info = stat()
        guard fstat(srcFD, &info) == 0, info.st_mode & S_IFMT == S_IFREG else {
            throw ChannelReadError.storeUnreadable
        }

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
        return true
    }
}
