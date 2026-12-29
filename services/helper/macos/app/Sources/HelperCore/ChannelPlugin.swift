import Foundation
import Darwin

/// Version 1 of the collector contract in `crates/lina-channels/README.md`. The core starts `lina-helperctl channel-plugin`
/// for each pass and owns the cursor. The command only relays: the signed app holds Full Disk Access and reads the store.
enum ChannelPlugin {
    static let actionName = "channels.pull"
    static let actionTimeout: TimeInterval = 60
    /// The core refuses a longer line. This counts the newline too.
    static let maxLineBytes = 1024 * 1024

    struct ReadRequest: Codable, Equatable {
        let type: String
        let version: Int
        let source: String
        var cursor: String?
        var excludedRooms: [String]

        enum CodingKeys: String, CodingKey {
            case type, version, source, cursor
            case excludedRooms = "excluded_rooms"
        }

        /// Fails without `excluded_rooms`: a room the owner left out must not be read because a list was lost.
        static func parse(_ line: Data) throws -> Self {
            guard let request = try? JSONDecoder().decode(Self.self, from: line),
                  request.type == "read", request.version == 1, !request.source.isEmpty else {
                throw HelperError(.badRequest, "expected a version 1 read request")
            }
            return request
        }
    }

    struct Header: Encodable {
        let type = "batch"
        let version = 1
        let source: String
    }

    struct Author: Encodable {
        let id: String
    }

    struct Attachment: Encodable {
        let name: String
        let kind: String?
        let size: Int64?
    }

    struct Message: Encodable {
        let type = "message"
        let room: String
        let roomName: String?
        let nativeID: String
        let author: Author
        /// Microseconds since the Unix epoch.
        let timestampUs: Int64
        /// Orders the versions of one message. An unsent message is a version with an empty body.
        let editedUs: Int64?
        var body: String
        let attachments: [Attachment]

        enum CodingKeys: String, CodingKey {
            case type, room, author, body, attachments
            case roomName = "room_name", nativeID = "native_id"
            case timestampUs = "timestamp_us", editedUs = "edited_us"
        }

        /// Nil when it cannot fit a line even with a shorter body.
        func line() throws -> Data? {
            let whole = try ChannelPlugin.line(self)
            guard whole.count > maxLineBytes else { return whole }
            // The JSON of a character can be longer than the character, so only encoding tells what fits.
            var best: Data?
            var low = 0, high = min(body.utf8.count, maxLineBytes)
            while low <= high {
                let middle = (low + high) / 2
                var cut = body.utf8.index(body.startIndex, offsetBy: middle)
                while cut.samePosition(in: body.unicodeScalars) == nil { cut = body.utf8.index(before: cut) }
                var short = self
                short.body = String(body[..<cut]) + "... [truncated]"
                let line = try ChannelPlugin.line(short)
                if line.count <= maxLineBytes {
                    best = line
                    low = middle + 1
                } else {
                    high = middle - 1
                }
            }
            return best
        }
    }

    enum Status: Equatable {
        case ok(cursor: String)
        case partial(code: String, cursor: String)
        case failed(code: String)
    }

    private struct StatusLine: Encodable {
        let type = "status"
        let status: String
        var code: String?
        var cursor: String?
    }

    static func line<T: Encodable>(_ value: T) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(value) + Data([10])
    }

    static func batch(source: String, messages: Data = Data(), status: Status) throws -> Data {
        let last = switch status {
        case .ok(let cursor): StatusLine(status: "ok", cursor: cursor)
        case .partial(let code, let cursor): StatusLine(status: "partial", code: code, cursor: cursor)
        case .failed(let code): StatusLine(status: "failed", code: code)
        }
        return try line(Header(source: source)) + messages + line(last)
    }

    /// The codes the core knows. It reads any other as `other`.
    static func failureCode(_ code: ErrorCode) -> String {
        switch code {
        case .notAllowed, .permissionMissing: return "grant_refused"
        case .badRequest: return code.rawValue
        default: return "unavailable"
        }
    }

    // MARK: - In the signed app

    /// Takes the request line as one string, so the audit log keeps a single digest of it and no room.
    static func action(messages config: MessagesStoreConfig) -> Action {
        Action(timeout: actionTimeout) { context in
            try ActionArguments.keys(context, ["request"])
            let request = try ReadRequest.parse(
                Data(ActionArguments.string(context.args["request"], name: "request").utf8))
            do {
                let pull = try MessagesPull.read(
                    config: config, cursor: request.cursor, excludedRooms: request.excludedRooms,
                    check: context.checkDeadline)
                let batch = try batch(source: request.source, messages: pull.lines, status: pull.status)
                return ["batch": .string(String(decoding: batch, as: UTF8.self))]
            } catch ChannelReadError.grantRefused {
                throw HelperError(.permissionMissing, "full_disk_access")
            } catch is ChannelReadError {
                throw HelperError(.targetNotFound, "the Messages store is missing or cannot be read")
            }
        }
    }

    // MARK: - In the command

    static func run(environment: [String: String]) -> Int32 {
        do {
            let line = try readRequestLine()
            let request = try ReadRequest.parse(line)
            let (output, succeeded) = try relay(line, source: request.source, environment: environment)
            try FileHandle.standardOutput.write(contentsOf: output)
            return succeeded ? 0 : 1
        } catch {
            // Without a source there is no batch to answer with. The core drops standard error.
            let failure = (error as? HelperError) ?? HelperError(.internalError, "CLI I/O failed")
            if let data = try? Response.failure(failure).line() { try? FileHandle.standardError.write(contentsOf: data) }
            return 1
        }
    }

    private static func relay(
        _ line: Data, source: String, environment: [String: String]
    ) throws -> (output: Data, succeeded: Bool) {
        let failure: HelperError
        do {
            let request = Request(
                action: actionName, args: ["request": .string(String(decoding: line, as: UTF8.self))],
                caller: "channel-plugin", parentPID: getppid())
            let response = try Transport.exchange(request, path: try Configuration(environment: environment).socketPath)
            if let batch = response.result?["batch"]?.string { return (Data(batch.utf8), true) }
            failure = response.error ?? HelperError(.internalError, "the helper returned no batch")
        } catch let error as HelperError {
            failure = error
        }
        return (try batch(source: source, status: .failed(code: failureCode(failure.code))), false)
    }

    private static func readRequestLine() throws -> Data {
        var frame = LineFrame(maximumBytes: maxLineBytes)
        var bytes = [UInt8](repeating: 0, count: 64 * 1024)
        while true {
            // FileHandle would wait for a full buffer or the end of the input, and the core may keep it open.
            let count = read(STDIN_FILENO, &bytes, bytes.count)
            if count < 0, errno == EINTR { continue }
            guard count > 0 else { break }
            if let line = try frame.append(Data(bytes.prefix(count))) { return line }
        }
        throw HelperError(.badRequest, "standard input ended before a newline")
    }
}
