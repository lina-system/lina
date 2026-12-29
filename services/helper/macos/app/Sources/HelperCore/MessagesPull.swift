import Foundation
import SQLite3

/// Reads one batch of Messages for the core, which keeps the cursor and hands it back on the next pass.
///
/// New messages are found by row ID. An edit or an unsend changes a row that was already read, so those are found by the time
/// of the change. A change can reach this Mac after a later one, for example when it was asleep. So the cursor does not hold
/// the newest change alone, but every change handed in lately, and a late one is told apart from a repeated one.
enum MessagesPull {
    /// A change that arrives later than this after it was made is missed.
    static let lateChangeDays: Int64 = 7
    /// Keeps the cursor small, as it travels in the 64 KiB request to the app.
    static let maxHandedIn = 256

    /// Below the core's 64 MiB and 10,000 messages, and quick to write to the socket.
    struct Limits {
        var bytes = 8 * 1024 * 1024
        var messages = 5_000
    }

    struct Change: Codable, Hashable, Comparable {
        /// Nanoseconds since 2001, as in the store.
        let at: Int64
        let row: Int64

        init(at: Int64, row: Int64) { self.at = at; self.row = row }
        init(from decoder: Decoder) throws {
            var list = try decoder.unkeyedContainer()
            at = try list.decode(Int64.self)
            row = try list.decode(Int64.self)
        }
        func encode(to encoder: Encoder) throws {
            var list = encoder.unkeyedContainer()
            try list.encode(at)
            try list.encode(row)
        }
        static func < (one: Self, other: Self) -> Bool { (one.at, one.row) < (other.at, other.row) }
    }

    struct Cursor: Codable, Equatable {
        var v = 1
        /// Every row up to here was read once.
        var row: Int64 = 0
        /// Changes up to here are done, in the order they are read. With the row, as many can share one moment.
        var floor = Change(at: 0, row: 0)
        /// Changes after `floor` that were handed in.
        var handedIn: [Change] = []

        enum CodingKeys: String, CodingKey {
            case v, row, floor
            case handedIn = "handed_in"
        }

        static func parse(_ text: String?) throws -> Self {
            guard let text else { return Self() }
            guard let cursor = try? JSONDecoder().decode(Self.self, from: Data(text.utf8)), cursor.v == 1 else {
                throw HelperError(.badRequest, "unknown cursor")
            }
            return cursor
        }

        func text() throws -> String {
            String(decoding: try ChannelPlugin.line(self).dropLast(), as: UTF8.self)
        }

        /// Forgets old changes, but never passes one that still waits for a later batch.
        mutating func forget(before cutoff: Int64, waiting: Change?) {
            handedIn.sort()
            let done = handedIn.prefix { change in waiting.map { change < $0 } ?? true }
            let old = Change(at: cutoff, row: .max)
            if waiting.map({ old < $0 }) ?? true {
                floor = max(floor, old)
            } else if let last = done.last {
                floor = max(floor, last)
            }
            let extra = min(handedIn.count - maxHandedIn, done.count)
            if extra > 0 { floor = max(floor, done[extra - 1]) }
            handedIn.removeAll { $0 <= floor }
        }
    }

    static func read(
        config: MessagesStoreConfig,
        cursor text: String?,
        excludedRooms: [String],
        now: Date = Date(),
        limits: Limits = Limits(),
        check: @escaping () throws -> Void = {}
    ) throws -> (lines: Data, status: ChannelPlugin.Status) {
        var cursor = try Cursor.parse(text)
        return try StoreSnapshotCopy.withReadOnlyCopy(of: config.storePath) { snapshot in
            try check()
            let db = try MessagesReader.open(snapshot)
            defer { sqlite3_close(db) }
            let nowNs = Int64((now.timeIntervalSince1970 - 978_307_200) * 1_000_000_000)
            let store = Store(db: db, columns: try messageColumns(db), excluded: excludedRooms, now: nowNs, check: check)
            var batch = Batch(limits: limits)
            let handedIn = Set(cursor.handedIn)

            // Changes first, so a long first read does not hold them up.
            var waiting: Change?
            if cursor.row > 0, store.hasChanges {
                try store.eachMessage(.changed(upTo: cursor.row, after: cursor.floor), skipping: handedIn) { found in
                    guard batch.add(found) else { waiting = found.change; return false }
                    if let change = found.change { cursor.handedIn.append(change) }
                    return true
                }
            }
            var isDone = waiting == nil
            if isDone {
                // Taken from the same copy, so nothing can arrive in between.
                let last = try store.lastRow(after: cursor.row)
                try store.eachMessage(.new(after: cursor.row), skipping: []) { found in
                    guard batch.add(found) else { isDone = false; return false }
                    cursor.row = found.row
                    if let change = found.change, change > cursor.floor { cursor.handedIn.append(change) }
                    return true
                }
                // Also passes rows that are not handed in, so a room that is let in again starts with what is new then.
                if isDone { cursor.row = max(cursor.row, last) }
            }
            cursor.forget(before: nowNs - lateChangeDays * 86_400 * 1_000_000_000, waiting: waiting)
            let next = try cursor.text()
            return (batch.lines, batch.isUnreadable ? .partial(code: "unreadable", cursor: next) : .ok(cursor: next))
        }
    }

    private static func messageColumns(_ db: OpaquePointer) throws -> Set<String> {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(db, "SELECT name FROM pragma_table_info('message')", -1, &statement, nil) == SQLITE_OK,
              let statement else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_finalize(statement) }
        var names: Set<String> = []
        var step = sqlite3_step(statement)
        while step == SQLITE_ROW {
            if let name = MessagesReader.sqliteText(statement, 0) { names.insert(name) }
            step = sqlite3_step(statement)
        }
        guard step == SQLITE_DONE else { throw ChannelReadError.storeUnreadable }
        return names
    }

    /// One row of `message`, with a line for each room it is in. They stay together, because the cursor counts rows.
    private struct Found {
        let row: Int64
        let change: Change?
        /// Nil is a message that could not be read.
        var lines: [Data?]
    }

    private struct Batch {
        let limits: Limits
        var lines = Data()
        var count = 0
        var isUnreadable = false

        /// False when it has to wait for the next batch. The first always fits, or the reader would never pass it.
        mutating func add(_ found: Found) -> Bool {
            let read = found.lines.compactMap { $0 }
            let bytes = read.reduce(0) { $0 + $1.count }
            guard count == 0 || (count + read.count <= limits.messages && lines.count + bytes <= limits.bytes) else {
                return false
            }
            read.forEach { lines.append($0) }
            count += read.count
            isUnreadable = isUnreadable || read.count < found.lines.count
            return true
        }
    }

    private struct Store {
        enum Rows {
            case new(after: Int64)
            case changed(upTo: Int64, after: Change)
        }

        let db: OpaquePointer
        /// Older systems lack the columns of edits.
        let columns: Set<String>
        let excluded: [String]
        let now: Int64
        let check: () throws -> Void

        var hasChanges: Bool { columns.contains("date_edited") || columns.contains("date_retracted") }

        private func number(_ column: String) -> String {
            columns.contains(column) ? "coalesce(m.\(column), 0)" : "0"
        }

        func lastRow(after row: Int64) throws -> Int64 {
            let statement = try prepare("SELECT coalesce(max(m.ROWID), 0) \(MessagesReader.newRows)")
            defer { sqlite3_finalize(statement) }
            sqlite3_bind_int64(statement, 1, row)
            guard sqlite3_step(statement) == SQLITE_ROW else { throw ChannelReadError.storeUnreadable }
            return sqlite3_column_int64(statement, 0)
        }

        /// Calls `body` for each message until it returns false.
        func eachMessage(_ rows: Rows, skipping skipped: Set<Change>, _ body: (Found) throws -> Bool) throws {
            let changed = "max(\(number("date_edited")), \(number("date_retracted")))"
            let after: Int64
            let filter: String
            switch rows {
            case .new(let row):
                (after, filter) = (row, "ORDER BY m.ROWID, c.ROWID")
            case .changed:
                // A time ahead of the clock waits, because the core would refuse it.
                (after, filter) = (0, """
                    AND m.ROWID <= ?3 AND (\(changed), m.ROWID) > (?4, ?5) AND \(changed) <= ?6
                    ORDER BY \(changed), m.ROWID, c.ROWID
                    """)
            }
            // Reactions, votes and group events have rows of their own and are no messages. Version 1 has no field for them.
            let statement = try prepare("""
                SELECT m.ROWID, \(changed), \(number("date_retracted")), \(MessagesReader.roomKey), c.display_name,
                       m.guid, m.is_from_me, h.id, m.date, m.text, m.attributedBody,
                       \(columns.contains("message_summary_info") ? "m.message_summary_info" : "NULL")
                \(MessagesReader.newRows)
                  AND \(MessagesReader.roomKey) NOT IN (SELECT value FROM json_each(?2))
                  AND \(number("item_type")) = 0 AND \(number("associated_message_type")) < 1000
                  \(filter)
                """)
            defer { sqlite3_finalize(statement) }
            sqlite3_bind_int64(statement, 1, after)
            try ChannelRoom.bind(excluded, to: statement, at: 2)
            if case .changed(let last, let floor) = rows {
                sqlite3_bind_int64(statement, 3, last)
                sqlite3_bind_int64(statement, 4, floor.at)
                sqlite3_bind_int64(statement, 5, floor.row)
                sqlite3_bind_int64(statement, 6, now)
            }

            var found: Found?
            var step = sqlite3_step(statement)
            while step == SQLITE_ROW {
                try check()
                let row = sqlite3_column_int64(statement, 0)
                let at = sqlite3_column_int64(statement, 1)
                let change = at > 0 && at <= now ? Change(at: at, row: row) : nil
                if change.map(skipped.contains) != true {
                    if let whole = found, whole.row != row {
                        guard try body(whole) else { return }
                        found = nil
                    }
                    let line = try message(statement, row: row, change: change)?.line()
                    if found == nil { found = Found(row: row, change: change, lines: []) }
                    found?.lines.append(line)
                }
                step = sqlite3_step(statement)
            }
            guard step == SQLITE_DONE else { throw ChannelReadError.storeUnreadable }
            if let found { _ = try body(found) }
        }

        private func prepare(_ sql: String) throws -> OpaquePointer {
            var statement: OpaquePointer?
            guard sqlite3_prepare_v2(db, sql, -1, &statement, nil) == SQLITE_OK, let statement else {
                throw ChannelReadError.storeUnreadable
            }
            return statement
        }

        /// Nil when the text, its time or its id is missing, so the pass does not look complete.
        private func message(_ row: OpaquePointer, row id: Int64, change: Change?) throws -> ChannelPlugin.Message? {
            guard let room = MessagesReader.sqliteText(row, 3),
                  let guid = MessagesReader.nonEmpty(MessagesReader.sqliteText(row, 5)),
                  let sent = unixMicroseconds(sqlite3_column_int64(row, 8)),
                  let latest = unixMicroseconds(now) else { return nil }
            let isChanged = sqlite3_column_int64(row, 1) > 0
            let plain = MessagesReader.nonEmpty(MessagesReader.sqliteText(row, 9))
            let styled = MessagesReader.sqliteBlob(row, 10).flatMap(MessagesReader.attributedText)
            let edits = isChanged ? MessagesReader.sqliteBlob(row, 11).flatMap(Edits.init) : nil

            var body = ""
            var attachments: [ChannelPlugin.Attachment] = []
            if sqlite3_column_int64(row, 2) <= 0, edits?.isUnsent != true {
                // After an edit the store clears `text`, and the version shown is in the others.
                let text = isChanged ? MessagesReader.nonEmpty(styled) ?? edits?.text ?? plain : plain ?? styled
                // The mark stands where an attachment is shown.
                body = (text ?? "").replacingOccurrences(of: "\u{fffc}", with: "")
                attachments = try self.attachments(of: id)
                if attachments.isEmpty, body.allSatisfy(\.isWhitespace) { return nil }
            }
            let isFromMe = sqlite3_column_int(row, 6) != 0
            return ChannelPlugin.Message(
                room: room,
                roomName: MessagesReader.nonEmpty(MessagesReader.sqliteText(row, 4)),
                nativeID: guid,
                author: .init(id: isFromMe ? "me" : MessagesReader.nonEmpty(MessagesReader.sqliteText(row, 7)) ?? "unknown"),
                // A sender's clock can run ahead. The core refuses such a time, and the cursor would pass the message.
                timestampUs: min(sent, latest),
                editedUs: change.flatMap { unixMicroseconds($0.at) },
                body: body,
                attachments: attachments)
        }

        private func attachments(of row: Int64) throws -> [ChannelPlugin.Attachment] {
            let statement = try prepare("""
                SELECT coalesce(nullif(a.transfer_name, ''), nullif(a.filename, ''), 'file'),
                       coalesce(nullif(a.mime_type, ''), nullif(a.uti, '')), a.total_bytes
                FROM message_attachment_join AS maj JOIN attachment AS a ON a.ROWID = maj.attachment_id
                WHERE maj.message_id = ?1 ORDER BY a.ROWID
                """)
            defer { sqlite3_finalize(statement) }
            sqlite3_bind_int64(statement, 1, row)
            var found: [ChannelPlugin.Attachment] = []
            var step = sqlite3_step(statement)
            while step == SQLITE_ROW {
                // A path would tell where the file is on this Mac.
                let name = ((MessagesReader.sqliteText(statement, 0) ?? "file") as NSString).lastPathComponent
                let size = sqlite3_column_int64(statement, 2)
                // The files behind a link preview were not sent by the person.
                if !name.hasSuffix(".pluginPayloadAttachment") {
                    found.append(.init(name: name, kind: MessagesReader.sqliteText(statement, 1), size: size > 0 ? size : nil))
                }
                step = sqlite3_step(statement)
            }
            guard step == SQLITE_DONE else { throw ChannelReadError.storeUnreadable }
            return found
        }
    }

    /// `message_summary_info` of a changed message. Usually an unsent one has only this: `date_retracted` stays 0, and its
    /// text is gone just as after an edit. Format: https://github.com/ReagentX/imessage-exporter (message_types/edited.rs).
    private struct Edits {
        let isUnsent: Bool
        /// The newest version of the edited parts.
        let text: String?

        init?(_ data: Data) {
            guard let root = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
                  let parts = root["otr"] as? [String: Any] else { return nil }
            let unsent = Set((root["rp"] as? [Int] ?? []).map(String.init))
            isUnsent = !parts.isEmpty && unsent.isSuperset(of: parts.keys)
            let edited = root["ec"] as? [String: [[String: Any]]] ?? [:]
            let texts = edited.filter { !unsent.contains($0.key) }
                .sorted { (Int($0.key) ?? 0) < (Int($1.key) ?? 0) }
                .compactMap { ($0.value.last?["t"] as? Data).flatMap(MessagesReader.attributedText) }
            text = texts.isEmpty ? nil : texts.joined(separator: "\n")
        }
    }

    /// Nil for no time, which the store writes as 0. Old rows count seconds, newer ones nanoseconds.
    private static func unixMicroseconds(_ apple: Int64) -> Int64? {
        guard apple > 0 else { return nil }
        return (apple > 1_000_000_000_000 ? apple / 1_000 : apple * 1_000_000) + 978_307_200 * 1_000_000
    }
}
