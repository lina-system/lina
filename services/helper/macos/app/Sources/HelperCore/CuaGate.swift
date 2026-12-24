import Foundation
import Darwin

/// What a client may send over `cua.sock`, from the pinned release. A method or tool that an upgrade adds stays off
/// until it is listed. Left off on purpose: capture of a whole display, `kill_app`, settings, recording, the clipboard
/// (it belongs to no app), and the browser tools the target guard does not check (`get_browser_state`, `browser_motion_policy`).
struct CuaAllowList: Sendable {
    /// The daemon has others that hand the connection to a stream of tool calls, which this gate could not check.
    var methods: Set<String> = ["call", "list", "describe", "metadata", "session_begin", "session_end"]
    /// The target guard has checked these, and refused `drag`, `run_script` and `replay_trajectory` with its own reason.
    var inputTools = CuaGate.inputTools.subtracting(["kill_app", "type_text_chars", "clipboard_write"])
    /// Reads of one app, which the call must name.
    var readTools: Set<String> = ["get_window_state", "verify_state", "zoom"]
    /// They name no app.
    var otherTools: Set<String> = [
        "list_apps", "list_windows", "get_screen_size", "get_cursor_position", "check_permissions", "health_report",
        "get_config", "get_guide", "start_session", "end_session", "get_session", "list_sessions",
        "get_agent_cursor_state", "set_agent_cursor_enabled", "set_agent_cursor_motion", "set_agent_cursor_theme",
        "set_agent_cursor_badge",
    ]
    var tools: Set<String> { inputTools.union(readTools).union(otherTools) }
}

/// The public cua socket. Each line is audited before a fresh daemon connection
/// receives it. Replies that can name excluded apps are held and filtered; all others
/// are opaque byte streams, bounded only by inactivity.
public final class CuaGate: @unchecked Sendable {
    static let requestLimit = 4 * 1024 * 1024 // Includes the newline.
    private let path: String
    private let daemonPath: String
    private let audit: AuditLog
    private let lease: CuaInputLease
    private let now: @Sendable () -> TimeInterval
    private struct Identity {
        let holder: String
        let seen: TimeInterval
    }
    private let identities = Locked<[pid_t: Identity]>([:])
    static let inputTools: Set<String> = [
        "click", "double_click", "right_click", "drag", "scroll", "move_cursor", "type_text", "type_text_chars",
        "press_key", "hotkey", "set_value", "invoke_menu", "launch_app", "bring_to_front", "kill_app",
        "run_steps", "run_actions", "run_script", "set_window_frame", "clipboard_write", "browser_prepare", "browser_click", "browser_type",
        "browser_navigate", "browser_pointer", "browser_select", "browser_set_input_files", "browser_dialog",
        "browser_download", "page", "replay_trajectory",
    ]
    /// They hand the connection to a stream of tool calls, which this gate could not check.
    private static let streamMethods: Set<String> = ["packed_mcp_stream", "mcp_envelope_stream"]
    /// Every other field reaches the app past this gate: an inspector port, arguments, files and addresses.
    private static let launchArguments: Set<String> = ["bundle_id", "creates_new_application_instance", "session"]
    /// Replies that can name windows or apps the call did not: both lists, and the input tools, because the driver
    /// reports windows that any app opened during the action. `page` makes no such report and returns the text of a page.
    private static let filteredTools = inputTools.subtracting(["page"]).union(["list_windows", "list_apps"])
    /// How the pinned release begins that report. Compare them on an upgrade: under other words it would pass.
    private static let windowNotes = ["\u{1FA9F} Action opened new window(s):",
                                      "\u{1FA9F} After the previous action returned, it opened new window(s):"]
    private static let noteLeftOut = "[The report of new windows and any text after it were left out.]"
    private static let filteredReplyLimit = 32 * 1024 * 1024 // A batch can end with a picture of its window.
    private static let uncheckedReply = "the driver's reply could not be checked; the call may have taken effect"
    private let targets: CuaTargetGuard
    private let apps: AppLookup
    private let allowed: CuaAllowList
    private let own: CodeIdentity
    private let development: Bool
    private let capacity: Int
    private let readTimeout: TimeInterval
    private let relayTimeout: TimeInterval
    private let inspect: @Sendable (Int32) -> Peer
    private let connect: @Sendable (String) throws -> Int32
    private let queue = DispatchQueue(label: "app.lina-os.helper.cua-gate")
    private let workers = DispatchGroup()
    // Listener and connection membership are owned by queue.
    private var source: DispatchSourceRead?
    private var connections: [Int32: GateConnection] = [:]

    init(runtime: RuntimeDirectory, audit: AuditLog, lease: CuaInputLease = CuaInputLease(), windows: WindowOwners = .system,
         apps: AppLookup = .system, locked: @escaping @Sendable () -> Bool = ScreenDependencies.screenIsLocked,
         allowed: CuaAllowList = CuaAllowList(),
         own: CodeIdentity = PeerAuthorization.ownIdentity(),
         development: Bool = false, capacity: Int = 16, readTimeout: TimeInterval = 10,
         relayTimeout: TimeInterval = 120,
         now: @escaping @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         inspect: @escaping @Sendable (Int32) -> Peer = PeerAuthorization.inspect(socket:),
         connect: @escaping @Sendable (String) throws -> Int32 = Transport.connect(path:)) throws {
        path = try runtime.socket("cua.sock"); daemonPath = try runtime.socket("cua-daemon.sock")
        self.audit = audit; self.apps = apps; self.allowed = allowed; self.own = own; self.development = development
        self.lease = lease; self.now = now; targets = CuaTargetGuard(owners: windows, apps: apps, locked: locked)
        self.capacity = capacity; self.readTimeout = readTimeout; self.relayTimeout = relayTimeout
        self.inspect = inspect; self.connect = connect
    }

    func start() throws {
        try queue.sync {
            guard source == nil else { throw HelperError(.busy, "cua gate already started") }
            let directory = (path as NSString).deletingLastPathComponent
            try PrivateFiles.directory(directory)
            let lockFD = open(directory + "/cua-gate.lock", O_CREAT | O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0o600)
            guard lockFD >= 0 else { throw HelperError(.internalError, "cannot open cua gate lock") }
            var info = stat()
            guard fstat(lockFD, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
                  info.st_uid == getuid(), info.st_nlink == 1, flock(lockFD, LOCK_EX | LOCK_NB) == 0 else {
                close(lockFD); throw HelperError(.busy, "cua gate lock unavailable")
            }
            let fd = socket(AF_UNIX, SOCK_STREAM, 0)
            guard fd >= 0 else { close(lockFD); throw HelperError(.internalError, "cannot create cua gate listener") }
            var bound = false
            do {
                try Transport.prepare(fd)
                try Self.removeStaleSocket(path)
                let result = try Transport.withAddress(path) { bind(fd, $0, $1) }
                guard result == 0 else { throw HelperError(.internalError, "cannot bind cua gate (errno \(errno))") }
                bound = true
                guard chmod(path, 0o600) == 0, listen(fd, 16) == 0 else {
                    throw HelperError(.internalError, "cannot listen on cua gate")
                }
                let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
                source.setEventHandler { [weak self] in self?.acceptClients(fd) }
                let path = path
                source.setCancelHandler { close(fd); unlink(path); close(lockFD) }
                self.source = source; source.resume()
            } catch {
                close(fd); if bound { unlink(path) }; close(lockFD)
                throw error
            }
        }
    }

    /// Called only while the supervisor holds helper.lock, including startup under
    /// observe. Like HelperServer, never remove a non-socket or another user's file.
    static func removeStaleSocket(_ path: String) throws {
        var info = stat()
        if lstat(path, &info) == 0 {
            guard info.st_mode & S_IFMT == S_IFSOCK, info.st_uid == getuid() else {
                throw HelperError(.internalError, "unsafe existing cua socket path")
            }
            guard unlink(path) == 0 else { throw HelperError(.internalError, "cannot remove stale cua socket") }
        } else if errno != ENOENT { throw HelperError(.internalError, "cannot inspect cua socket path") }
    }

    func stop() {
        queue.sync {
            source?.cancel(); source = nil
            for connection in connections.values { connection.cancel() }
        }
        queue.sync {} // Release listener and lock before a replacement can start.
        workers.wait() // No old request may reach a replacement daemon.
    }
    deinit { source?.cancel() }

    private func acceptClients(_ listener: Int32) {
        for _ in 0..<32 {
            let fd = accept(listener, nil, nil)
            if fd < 0 { if errno == EINTR { continue }; return }
            do { try Transport.prepare(fd) } catch { close(fd); continue }
            guard connections.count < capacity else {
                let peer = inspect(fd)
                var message = "busy"
                do { try audit.recordCuaRequest(nil, peer: peer, error: message) }
                catch { message = "audit unavailable" }
                // A single nonblocking write; overload never creates extra workers.
                let line = Self.errorLine(message)
                line.withUnsafeBytes { _ = send(fd, $0.baseAddress, $0.count, 0) }
                close(fd); continue
            }
            let connection = GateConnection(fd)
            connections[fd] = connection; workers.enter()
            DispatchQueue.global().async { self.serve(connection) }
        }
    }

    /// Socketpair entry point for exercising the same handler without bind().
    /// Takes ownership of fd, just like an accepted connection.
    func handle(_ fd: Int32) {
        let connection = GateConnection(fd)
        queue.sync { connections[fd] = connection; workers.enter() }
        serve(connection)
    }

    private func serve(_ connection: GateConnection) {
        let client = connection.client
        defer {
            queue.sync { connections.removeValue(forKey: client); connection.finish() }
            workers.leave()
        }
        let peer = inspect(client)
        guard PeerAuthorization.allowsCua(uid: peer.uid, helperUID: getuid(), own: own,
                                          peer: peer.identity, development: development) else {
            refuse("peer identity refused", request: nil, peer: peer, client: client); return
        }
        var pending = Data()
        while !connection.cancelled {
            var request: [String: JSONValue]?
            var line: Data
            do {
                line = try readRequest(client, pending: &pending)
                guard String(data: line, encoding: .utf8) != nil, !line.contains(0),
                      let object = try? JSONDecoder().decode([String: JSONValue].self, from: line) else {
                    throw HelperError(.badRequest, "expected a JSON object")
                }
                try Self.checkSpelling(line)
                request = object
                if let adapted = Self.adaptForDriver(object) {
                    request = adapted
                    line = try WireJSON.encode(adapted)
                }
            } catch {
                let message = (error as? HelperError)?.detail ?? "invalid request"
                refuse(message, request: request, peer: peer, client: client); return
            }
            if let method = request?["method"]?.string, Self.streamMethods.contains(method) {
                refuse("stream methods are not supported", request: Self.withoutContent(request), peer: peer, client: client); return
            }
            let identity = leaseIdentity(request, peer: peer)
            if request?["method"]?.string == "call", let name = request?["name"]?.string, Self.inputTools.contains(name) {
                if let held = lease.refusal(identity: identity) {
                    refuse(held.detail, request: request, peer: peer, client: client,
                           auditError: "lease held by \(held.holder)", exitCode: 75)
                    return
                }
                do { try targets.check(name, request?["args"]?.object ?? [:]) }
                catch {
                    let refusal = error as? CuaTargetRefusal ?? .unknownTarget
                    refuse(refusal.message, request: Self.withoutContent(request), peer: peer, client: client,
                           auditError: refusal.auditError, exitCode: CuaTargetRefusal.exitCode)
                    return
                }
            }
            do { try authorize(request ?? [:]) }
            catch {
                refuse((error as? HelperError)?.detail ?? "request refused", request: Self.withoutContent(request), peer: peer, client: client)
                return
            }
            do { try audit.recordCuaRequest(request, peer: peer) }
            catch { try? Transport.write(Self.errorLine("audit unavailable"), to: client); return }
            // From here on there must never be a second audit entry, including for
            // a failed daemon connection or interrupted/partially delivered reply.
            do {
                guard !connection.cancelled else { return }
                let daemon = try connect(daemonPath)
                guard connection.attach(daemon) else { return }
                var filter: ((Data) -> Data)?
                if request?["method"]?.string == "call", let name = request?["name"]?.string, Self.filteredTools.contains(name) {
                    filter = { [apps] in Self.withoutExcludedApps($0, tool: name, apps: apps) }
                }
                do {
                    try Transport.write(line, to: daemon, timeout: readTimeout)
                    try relay(daemon, to: client, pending: &pending, filter: filter)
                } catch { connection.detach(); return }
                connection.detach()
            } catch {
                try? Transport.write(Self.errorLine("daemon unavailable"), to: client); return
            }
            // Reached only when the daemon closes its side. cua-driver keeps it open after a reply, so a second
            // request on this connection waits until the relay gives up.
            if pending.isEmpty {
                var byte: UInt8 = 0
                let count = recv(client, &byte, 1, MSG_PEEK)
                if count <= 0 { return }
            }
        }
    }

    /// What the target guard leaves open: the listed methods and tools, the app to start, and the app to read.
    private func authorize(_ request: [String: JSONValue]) throws {
        guard let method = request["method"]?.string, allowed.methods.contains(method) else {
            throw HelperError(.notAllowed, "method is not allowed")
        }
        guard method == "call" else { return }
        guard let name = request["name"]?.string, allowed.tools.contains(name) else {
            throw HelperError(.notAllowed, "tool is not allowed")
        }
        let args = request["args"]?.object ?? [:]
        if name == "launch_app" {
            guard Set(args.keys).isSubset(of: Self.launchArguments) else {
                throw HelperError(.notAllowed, "launch_app takes only bundle_id, creates_new_application_instance and session")
            }
            // The driver also takes an app's display name, which can match more than one app.
            try ExcludedApps.check(ActionArguments.bundleID(args["bundle_id"]))
        }
        if allowed.readTools.contains(name) { try authorizeRead(args) }
    }

    /// Checks every process and window the call names, both at the top level and in `target`.
    private func authorizeRead(_ args: [String: JSONValue]) throws {
        var places = [args], named = false
        if let target = args["target"], target != .null {
            guard let object = target.object else { throw HelperError(.badRequest, "target must be an object") }
            places.append(object)
        }
        for place in places {
            if let pid = place["pid"], pid != .null {
                try apps.check(pid: pid_t(ActionArguments.integer(pid, name: "pid", range: 1...Int(Int32.max))))
                named = true
            }
            if let window = place["window_id"], window != .null {
                try apps.check(window: UInt32(ActionArguments.integer(window, name: "window_id", range: 1...Int(UInt32.max))))
                named = true
            }
        }
        guard named else { throw HelperError(.badRequest, "name the target app by pid or window_id") }
    }

    /// MCP opens a fresh gate connection for each call. Remember explicit session
    /// labels by the authenticated proxy PID, not its parent or the socket fd.
    private func leaseIdentity(_ request: [String: JSONValue]?, peer: Peer) -> String? {
        identities.withLock { identities in
            let time = now()
            identities = identities.filter { time - $0.value.seen <= 600 }
            if let session = request?["args"]?.object?["session"]?.string, !session.isEmpty {
                if let pid = peer.pid {
                    if identities[pid] == nil, identities.count >= 256,
                       let oldest = identities.min(by: { $0.value.seen < $1.value.seen })?.key {
                        identities.removeValue(forKey: oldest)
                    }
                    identities[pid] = Identity(holder: session, seen: time)
                }
                return session
            }
            return peer.pid.flatMap { identities[$0]?.holder }
        }
    }

    /// Compatibility with clients written for cua-driver 0.21 (Hermes' computer_use):
    /// - 0.38's `get_window_state` returns only `tree_markdown` unless `tree_format` is given; 0.21 always
    ///   returned the structured `elements` array with per-element `element_token`, which those clients read.
    ///   A request without `tree_format` gets `"both"`.
    /// - 0.38 identifies elements by `element_token` and rejects `element_index` as an unknown argument. When both
    ///   are present the token is authoritative, so the index is dropped.
    /// - Since 0.84 a `session_begin` with `args` turns the connection into a stream of tool calls. Without them
    ///   the session starts as it does in older releases.
    /// Returns nil when the request needs no change (it is then forwarded byte for byte).
    static func adaptForDriver(_ request: [String: JSONValue]) -> [String: JSONValue]? {
        if request["method"]?.string == "session_begin", request["args"] != nil {
            return request.filter { $0.key != "args" }
        }
        guard request["method"]?.string == "call", let name = request["name"]?.string,
              var args = request["args"]?.object else { return nil }
        var changed = false
        if name == "get_window_state", args["tree_format"] == nil {
            args["tree_format"] = .string("both"); changed = true
        }
        if args["element_token"]?.string != nil, args["element_index"] != nil {
            args.removeValue(forKey: "element_index"); changed = true
        }
        guard changed else { return nil }
        var adapted = request
        adapted["args"] = .object(args)
        return adapted
    }

    /// Refuses what the decoder hides and the daemon may read in another way: of a repeated key each keeps
    /// one value, and an id written as `1.0` is a number here but missing there.
    private static func checkSpelling(_ line: Data) throws {
        let bytes = [UInt8](line)
        func skipSpace(from start: Int) -> Int {
            bytes[start...].firstIndex { ![32, 9, 10, 13].contains($0) } ?? bytes.count
        }
        var objects: [Set<String>] = [], index = 0
        while index < bytes.count {
            switch bytes[index] {
            case UInt8(ascii: "{"): objects.append([])
            case UInt8(ascii: "}"): objects.removeLast()
            case UInt8(ascii: "\""):
                let start = index
                index += 1
                while bytes[index] != UInt8(ascii: "\"") { index += bytes[index] == UInt8(ascii: "\\") ? 2 : 1 }
                let colon = skipSpace(from: index + 1)
                guard colon < bytes.count, bytes[colon] == UInt8(ascii: ":") else { break } // A value, not a key.
                let key = try JSONDecoder().decode(String.self, from: Data(bytes[start...index]))
                guard objects[objects.count - 1].insert(key).inserted else {
                    throw HelperError(.badRequest, "a JSON key is repeated")
                }
                if key == "pid" || key == "window_id" {
                    let number = bytes[skipSpace(from: colon + 1)...].prefix { Array("+-.0123456789eE".utf8).contains($0) }
                    guard !number.contains(where: { [UInt8(ascii: "."), UInt8(ascii: "e"), UInt8(ascii: "E")].contains($0) }) else {
                        throw HelperError(.badRequest, "pid and window_id must be whole numbers")
                    }
                }
            default: break
            }
            index += 1
        }
    }

    /// For the audit entry of a refusal. Its redaction keeps the length and hash of each string, and the hash of a
    /// short typed text can be guessed.
    private static func withoutContent(_ request: [String: JSONValue]?) -> [String: JSONValue]? {
        let ids = (request?["args"]?.object ?? [:]).filter {
            guard case .number = $0.value else { return false }
            return $0.key == "pid" || $0.key == "window_id"
        }
        return request?.merging(["args": .object(ids)]) { _, trimmed in trimmed }
    }

    private func readRequest(_ client: Int32, pending: inout Data) throws -> Data {
        let deadline = ProcessInfo.processInfo.systemUptime + readTimeout
        var buffer = [UInt8](repeating: 0, count: 16 * 1024)
        var scanned = 0
        while true {
            if let end = pending.dropFirst(scanned).firstIndex(of: 10) {
                let length = pending.distance(from: pending.startIndex, to: end) + 1
                guard length <= Self.requestLimit else { throw HelperError(.badRequest, "request exceeds 4 MiB") }
                let line = Data(pending.prefix(length)); pending = Data(pending.dropFirst(length))
                return line
            }
            guard pending.count < Self.requestLimit else { throw HelperError(.badRequest, "request exceeds 4 MiB") }
            scanned = pending.count
            do { try Transport.wait(client, events: Int16(POLLIN), deadline: deadline) }
            catch { throw HelperError(.timeout, "request timeout") }
            let count = recv(client, &buffer, min(buffer.count, Self.requestLimit - pending.count), 0)
            if count < 0 && (errno == EINTR || errno == EAGAIN) { continue }
            guard count > 0 else { throw HelperError(.badRequest, "connection ended before newline") }
            pending.append(contentsOf: buffer.prefix(count))
        }
    }

    /// Only one 64 KiB reply chunk is retained, except for a reply to filter, which is held up to
    /// its newline and its own limit. The next request buffer is bounded at 4 MiB; excess pipelining
    /// receives ordinary kernel socket backpressure.
    /// Reset the deadline on reply progress, never on unrelated client traffic.
    private func relay(_ daemon: Int32, to client: Int32, pending: inout Data, filter: ((Data) -> Data)?) throws {
        var deadline = ProcessInfo.processInfo.systemUptime + relayTimeout
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        var output = Data(), offset = 0, held = Data()
        while true {
            let remaining = deadline - ProcessInfo.processInfo.systemUptime
            guard remaining > 0 else { throw HelperError(.timeout, "daemon inactivity timeout") }
            var items = [pollfd(fd: output.isEmpty ? daemon : -1, events: Int16(POLLIN), revents: 0),
                         pollfd(fd: client, events: (pending.count < Self.requestLimit ? Int16(POLLIN) : 0) |
                            (output.isEmpty ? 0 : Int16(POLLOUT)), revents: 0)]
            let n = poll(&items, 2, Int32(min(remaining * 1000 + 1, Double(Int32.max))))
            if n < 0 && errno == EINTR { continue }
            guard n > 0 else { throw HelperError(.timeout, "daemon inactivity timeout") }
            guard items.allSatisfy({ $0.revents & Int16(POLLNVAL | POLLERR) == 0 }) else {
                throw HelperError(.internalError, "relay socket failed")
            }
            if items[1].revents & Int16(POLLHUP) != 0 { throw HelperError(.badRequest, "client closed") }
            if items[1].revents & Int16(POLLIN) != 0, pending.count < Self.requestLimit {
                let count = recv(client, &buffer, min(buffer.count, Self.requestLimit - pending.count), 0)
                if count == 0 { throw HelperError(.badRequest, "client closed") }
                if count < 0 && errno != EINTR && errno != EAGAIN { throw HelperError(.internalError, "client read failed") }
                if count > 0 { pending.append(contentsOf: buffer.prefix(count)) }
            }
            if !output.isEmpty, items[1].revents & Int16(POLLOUT) != 0 {
                let count = output.withUnsafeBytes { send(client, $0.baseAddress!.advanced(by: offset), $0.count - offset, 0) }
                if count < 0 && (errno == EINTR || errno == EAGAIN) { continue }
                guard count > 0 else { throw HelperError(.internalError, "client write failed") }
                offset += count; deadline = ProcessInfo.processInfo.systemUptime + relayTimeout
                if offset == output.count { output.removeAll(keepingCapacity: true); offset = 0 }
            }
            if output.isEmpty, items[0].revents & Int16(POLLIN | POLLHUP) != 0 {
                let count = recv(daemon, &buffer, buffer.count, 0)
                if count < 0 && (errno == EINTR || errno == EAGAIN) { continue }
                guard count >= 0 else { throw HelperError(.internalError, "daemon read failed") }
                if count == 0 {
                    if !held.isEmpty { try Transport.write(Self.errorLine(Self.uncheckedReply), to: client) }
                    return
                }
                deadline = ProcessInfo.processInfo.systemUptime + relayTimeout
                guard let filter else { output.append(contentsOf: buffer.prefix(count)); continue }
                // The daemon answers one request with one line and keeps the connection open after it.
                guard let end = buffer.prefix(count).firstIndex(of: 10) else {
                    held.append(contentsOf: buffer.prefix(count))
                    guard held.count <= Self.filteredReplyLimit else {
                        try Transport.write(Self.errorLine(Self.uncheckedReply), to: client)
                        throw HelperError(.internalError, "daemon reply is too large to check")
                    }
                    continue
                }
                held.append(contentsOf: buffer[...end])
                output = filter(held); held = Data()
            }
        }
    }

    /// Takes out what a reply says about apps that a call may not target. An unreadable reply is not passed on.
    private static func withoutExcludedApps(_ reply: Data, tool: String, apps: AppLookup) -> Data {
        let unreadable = errorLine(uncheckedReply)
        guard var response = try? JSONDecoder().decode([String: JSONValue].self, from: reply) else { return unreadable }
        guard let value = response["result"], value != .null else { return reply }
        guard var result = value.object else { return unreadable }
        if let key = ["list_windows": "windows", "list_apps": "apps"][tool] {
            if var structured = result["structuredContent"]?.object, case .array(let rows) = structured[key] {
                let kept = rows.filter { mayReport($0, apps: apps) }
                structured[key] = .array(kept)
                result["structuredContent"] = .object(structured)
                result["content"] = .array([.object(["type": .string("text"), "text": .string(listing(kept, tool: tool))])])
            } else if result["isError"] != .bool(true) { return unreadable }
        } else {
            // The last read of a batch: the content of a window the guard has checked, and never the report.
            let observation = ["run_steps", "run_actions"].contains(tool) ? result["structuredContent"]?.object?["observation"] : nil
            result = result.mapValues { withoutWindowNote($0, apps: apps) }
            if let observation, var structured = result["structuredContent"]?.object {
                structured["observation"] = observation
                result["structuredContent"] = .object(structured)
            }
        }
        response["result"] = .object(result)
        return (try? WireJSON.encode(response)) ?? unreadable
    }

    /// The driver reports windows that opened during an action, in rows and in a sentence, and a batch repeats both for each
    /// step. The sentence names apps and titles freely. Titles can hold anything, so its end cannot be found: the rest of
    /// the string goes with it, also what the driver adds after it, such as the lines of later steps in the text of a batch.
    /// Its `structuredContent.steps` keeps those.
    private static func withoutWindowNote(_ value: JSONValue, apps: AppLookup) -> JSONValue {
        switch value {
        case .string(let text):
            guard let start = windowNotes.compactMap({ text.range(of: $0)?.lowerBound }).min() else { return value }
            let kept = text[..<start].trimmingCharacters(in: .whitespacesAndNewlines)
            return .string(kept.isEmpty ? noteLeftOut : kept + "\n\n" + noteLeftOut)
        case .array(let items): return .array(items.map { withoutWindowNote($0, apps: apps) })
        case .object(var fields):
            for key in ["new_windows", "earlier_new_windows"] {
                guard case .array(let rows) = fields[key] else { continue }
                let kept = rows.filter { mayReport($0, apps: apps) }
                // The driver leaves out an empty list.
                fields[key] = kept.isEmpty ? nil : .array(kept)
            }
            return .object(fields.mapValues { withoutWindowNote($0, apps: apps) })
        default: return value
        }
    }

    /// Whether a call could target the app of this row. An app that is not running has pid 0.
    private static func mayReport(_ row: JSONValue, apps: AppLookup) -> Bool {
        guard let row = row.object else { return false }
        let bundleID = row["bundle_id"]?.string, pid = row["pid"] ?? .number(0)
        do {
            if bundleID != nil || pid == .number(0) { try ExcludedApps.check(bundleID) }
            if pid != .number(0) {
                try apps.check(pid: pid_t(ActionArguments.integer(pid, name: "pid", range: 1...Int(Int32.max))))
            }
            return true
        } catch { return false }
    }

    /// The text of a list in the driver's own form, for clients that read only the text.
    private static func listing(_ rows: [JSONValue], tool: String) -> String {
        func shown(_ value: JSONValue?) -> String {
            switch value {
            case .string(let text): return text
            case .number(let number): return Int(exactly: number).map(String.init) ?? "?"
            default: return "?"
            }
        }
        let rows = rows.compactMap(\.object)
        if tool == "list_apps" {
            let running = rows.filter { $0["running"] == .bool(true) }
            let lines = running.map { "- \(shown($0["name"])) (pid \(shown($0["pid"]))) [\(shown($0["bundle_id"]))]" }
            let count = "Found \(rows.count) app(s): \(running.count) running, \(rows.count - running.count) installed-not-running."
            return ([count] + lines).joined(separator: "\n")
        }
        let lines = rows.map { row -> String in
            let title = row["title"] == .string("") ? "(no title)" : "\"\(shown(row["title"]))\""
            // The driver sets `kind` only on the indicator that macOS shows while a window is shared.
            let offScreen = row["is_on_screen"] == .bool(false) ? " [off-screen]" : ""
            let indicator = row["kind"] == nil ? "" : " [window-sharing indicator]"
            return "- \(shown(row["app_name"])) (pid \(shown(row["pid"]))) \(title) [window_id: \(shown(row["window_id"]))]\(offScreen)\(indicator)"
        }
        return (["Found \(rows.count) window(s)."] + lines).joined(separator: "\n")
    }

    private func refuse(_ error: String, request: [String: JSONValue]?, peer: Peer, client: Int32,
                        auditError: String? = nil, exitCode: Int? = nil) {
        var message = error
        do { try audit.recordCuaRequest(request, peer: peer, error: auditError ?? error) }
        catch { message = "audit unavailable" }
        try? Transport.write(Self.errorLine(message, exitCode: exitCode), to: client)
    }
    private static func errorLine(_ error: String, exitCode: Int? = nil) -> Data {
        var response: [String: JSONValue] = ["ok": .bool(false), "error": .string(error)]
        if let exitCode { response["exit_code"] = .number(Double(exitCode)) }
        return (try? WireJSON.encode(response)) ?? Data()
    }
}

/// Cancellation shuts sockets down but only the worker closes them. The lock
/// prevents stop() from touching a descriptor after close/reuse by another thread.
private final class GateConnection: @unchecked Sendable {
    let client: Int32
    private let lock = NSLock()
    private var daemon: Int32?
    private var stopped = false
    var cancelled: Bool { lock.lock(); defer { lock.unlock() }; return stopped }
    init(_ client: Int32) { self.client = client }
    func attach(_ fd: Int32) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard !stopped else { close(fd); return false }
        daemon = fd; return true
    }
    func detach() {
        lock.lock(); defer { lock.unlock() }
        if let daemon { close(daemon) }; daemon = nil
    }
    func cancel() {
        lock.lock(); defer { lock.unlock() }
        stopped = true; shutdown(client, SHUT_RDWR)
        if let daemon { shutdown(daemon, SHUT_RDWR) }
    }
    func finish() {
        lock.lock(); defer { lock.unlock() }
        stopped = true
        if let daemon { close(daemon) }; daemon = nil
        close(client)
    }
}
