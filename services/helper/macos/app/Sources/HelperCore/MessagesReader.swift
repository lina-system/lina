import Foundation
import SQLite3

public struct MessagesStoreConfig: Sendable {
    public let storePath: String
    public let fallbackAccount: String

    public init(
        storePath: String = FileManager.default.homeDirectoryForCurrentUser.path + "/Library/Messages/chat.db",
        fallbackAccount: String = "messages-owner"
    ) {
        self.storePath = storePath
        self.fallbackAccount = fallbackAccount
    }
}

/// Reads the Mac's Messages database (`chat.db` with `-wal`/`-shm`) from a read-only copy.
/// Supports iMessage, RCS, and SMS; an SMS room is handed in only when the person has written in it.
public enum MessagesReader {
    /// Apple CoreData reference epoch: 2001-01-01T00:00:00Z.
    private static let appleEpochUnixOffset: TimeInterval = 978_307_200

    public static func readNew(
        config: MessagesStoreConfig,
        afterRowID: Int64,
        leftOut: Set<ChannelRoom> = []
    ) throws -> (messages: [ChannelMessage], nextRowID: Int64) {
        try StoreSnapshotCopy.withReadOnlyCopy(of: config.storePath) { snapshot in
            let db = try open(snapshot)
            defer { sqlite3_close(db) }
            let result = try records(
                db, config: config, afterRowID: afterRowID, leftOut: Set(leftOut.map(\.room)))
            return (result.records.map(\.message), result.nextRowID)
        }
    }

    /// Asks `leftOut` which of the rooms with new messages are left out, then reads the others from the same copy. So no
    /// room is read that was not asked about, and a chat that appears meanwhile waits for the next pass.
    static func readNewRecords(
        config: MessagesStoreConfig,
        afterRowID: Int64,
        leftOut: ([String]) async throws -> Set<String>
    ) async throws -> (records: [ChannelMessageRecord], nextRowID: Int64) {
        try await StoreSnapshotCopy.holdingReadOnlyCopy(of: config.storePath) { snapshot in
            let db = try open(snapshot)
            defer { sqlite3_close(db) }
            let left = try await leftOut(try rooms(db, afterRowID: afterRowID))
            return try records(db, config: config, afterRowID: afterRowID, leftOut: left)
        }
    }

    private static func open(_ snapshot: StoreSnapshotCopy.Snapshot) throws -> OpaquePointer {
        var db: OpaquePointer?
        guard sqlite3_open_v2(snapshot.mainFile.path, &db, SQLITE_OPEN_READONLY, nil) == SQLITE_OK,
              let db else {
            if let db { sqlite3_close(db) }
            throw ChannelReadError.storeUnreadable
        }
        return db
    }

    private static let roomKey = "coalesce(nullif(c.guid, ''), 'chat-' || m.ROWID)"

    /// The rows after the cursor that may be handed in. The list of rooms and the read share it, so they cannot differ.
    private static let newRows = """
        FROM message AS m
        JOIN chat_message_join AS cmj ON cmj.message_id = m.ROWID
        JOIN chat AS c ON c.ROWID = cmj.chat_id
        LEFT JOIN handle AS h ON h.ROWID = m.handle_id
        WHERE m.ROWID > ?1
          AND lower(coalesce(c.service_name, m.service, '')) IN ('imessage', 'rcs', 'sms')
          AND (
              lower(coalesce(c.service_name, m.service, '')) != 'sms'
              OR EXISTS (
                  SELECT 1
                  FROM chat_message_join AS cmj2
                  JOIN message AS m2 ON m2.ROWID = cmj2.message_id
                  WHERE cmj2.chat_id = c.ROWID
                    AND m2.is_from_me = 1
              )
          )
        """

    private static func rooms(_ db: OpaquePointer, afterRowID: Int64) throws -> [String] {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, "SELECT DISTINCT \(roomKey) \(newRows)", -1, &stmt, nil) == SQLITE_OK,
              let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_int64(stmt, 1, afterRowID)
        var rooms: [String] = []
        var stepResult = sqlite3_step(stmt)
        while stepResult == SQLITE_ROW {
            guard let room = sqliteText(stmt, 0) else { throw ChannelReadError.storeUnreadable }
            rooms.append(room)
            stepResult = sqlite3_step(stmt)
        }
        guard stepResult == SQLITE_DONE else { throw ChannelReadError.storeUnreadable }
        return rooms
    }

    private static func records(
        _ db: OpaquePointer,
        config: MessagesStoreConfig,
        afterRowID: Int64,
        leftOut: Set<String>
    ) throws -> (records: [ChannelMessageRecord], nextRowID: Int64) {
        let sql = """
            SELECT
                m.ROWID,
                m.guid,
                c.guid,
                c.display_name,
                c.account_login,
                coalesce(c.service_name, m.service, ''),
                m.is_from_me,
                h.id,
                m.date,
                m.text,
                m.attributedBody
            \(newRows)
              AND \(roomKey) NOT IN (SELECT value FROM json_each(?2))
            ORDER BY m.ROWID ASC
            """

        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_int64(stmt, 1, afterRowID)
        // A chat has one identifier in this store, whichever account it is listed under.
        try ChannelRoom.bind(leftOut, to: stmt, at: 2)

        var records: [ChannelMessageRecord] = []
        var maxRowID = afterRowID
        var stepResult = sqlite3_step(stmt)
        while stepResult == SQLITE_ROW {
            let rowID = sqlite3_column_int64(stmt, 0)
            let msgGUID = nonEmpty(sqliteText(stmt, 1)) ?? String(rowID)
            let chatGUID = nonEmpty(sqliteText(stmt, 2)) ?? "chat-\(rowID)"
            let roomName = nonEmpty(sqliteText(stmt, 3))
            let account = normalizeAccount(sqliteText(stmt, 4)) ?? config.fallbackAccount
            let isFromMe = sqlite3_column_int(stmt, 6) != 0
            let handleID = nonEmpty(sqliteText(stmt, 7))
            let rawDate = sqlite3_column_int64(stmt, 8)
            let text = nonEmpty(sqliteText(stmt, 9)) ?? extractAttributedBody(stmt, 10) ?? ""
            let attachments = try loadAttachments(db: db, messageRowID: rowID)

            let sender = isFromMe ? account : (handleID ?? "unknown")
            let senderPhone: String?
            let senderMail: String?
            if !isFromMe, let handleID {
                if handleID.contains("@") {
                    senderMail = handleID
                    senderPhone = nil
                } else {
                    senderPhone = handleID
                    senderMail = nil
                }
            } else {
                senderPhone = nil
                senderMail = nil
            }

            let ts = ChannelDateFormat.rfc3339(appleDate(rawDate))
            let message = ChannelMessage(
                channel: "messages",
                account: account,
                room: chatGUID,
                roomName: roomName,
                id: msgGUID,
                sender: sender,
                senderName: nil,
                senderPhone: senderPhone,
                senderMail: senderMail,
                ts: ts,
                text: text,
                attachments: attachments.isEmpty ? nil : attachments
            )
            records.append(ChannelMessageRecord(rowID: rowID, message: message))
            if rowID > maxRowID {
                maxRowID = rowID
            }
            stepResult = sqlite3_step(stmt)
        }
        guard stepResult == SQLITE_DONE else {
            throw ChannelReadError.storeUnreadable
        }
        return (records, maxRowID)
    }

    private static func loadAttachments(db: OpaquePointer, messageRowID: Int64) throws -> [ChannelAttachment] {
        let sql = """
            SELECT
                coalesce(a.transfer_name, a.filename, ''),
                coalesce(a.mime_type, a.uti, 'file')
            FROM message_attachment_join AS maj
            JOIN attachment AS a ON a.ROWID = maj.attachment_id
            WHERE maj.message_id = ?1
            ORDER BY a.ROWID ASC
            """
        var stmt: OpaquePointer?
        let prepareRC = sqlite3_prepare_v2(db, sql, -1, &stmt, nil)
        if prepareRC == SQLITE_ERROR {
            return []
        }
        guard prepareRC == SQLITE_OK, let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_int64(stmt, 1, messageRowID)

        var out: [ChannelAttachment] = []
        var stepResult = sqlite3_step(stmt)
        while stepResult == SQLITE_ROW {
            if let rawName = nonEmpty(sqliteText(stmt, 0)) {
                let name = (rawName as NSString).lastPathComponent
                let kind = nonEmpty(sqliteText(stmt, 1)) ?? "file"
                out.append(ChannelAttachment(name: name, kind: kind))
            }
            stepResult = sqlite3_step(stmt)
        }
        guard stepResult == SQLITE_DONE else {
            throw ChannelReadError.storeUnreadable
        }
        return out
    }

    private static func appleDate(_ raw: Int64) -> Date {
        let seconds: TimeInterval
        if abs(raw) > 1_000_000_000_000 {
            seconds = TimeInterval(raw) / 1_000_000_000.0
        } else {
            seconds = TimeInterval(raw)
        }
        return Date(timeIntervalSince1970: seconds + appleEpochUnixOffset)
    }

    private static func normalizeAccount(_ raw: String?) -> String? {
        guard let raw, !raw.isEmpty else { return nil }
        if raw.hasPrefix("E:") || raw.hasPrefix("P:") {
            let trimmed = String(raw.dropFirst(2))
            return trimmed.isEmpty ? nil : trimmed
        }
        return raw
    }

    private static func sqliteText(_ stmt: OpaquePointer, _ index: Int32) -> String? {
        guard sqlite3_column_type(stmt, index) != SQLITE_NULL,
              let ptr = sqlite3_column_text(stmt, index) else {
            return nil
        }
        return String(cString: ptr)
    }

    /// Fallback extractor for macOS Messages `attributedBody` (typedstream NSAttributedString).
    private static func extractAttributedBody(_ stmt: OpaquePointer, _ index: Int32) -> String? {
        guard sqlite3_column_type(stmt, index) == SQLITE_BLOB,
              let ptr = sqlite3_column_blob(stmt, index) else {
            return nil
        }
        let count = Int(sqlite3_column_bytes(stmt, index))
        guard count > 0 else { return nil }
        let data = Data(bytes: ptr, count: count)
        if let marker = "NSString".data(using: .utf8),
           let range = data.range(of: marker) {
            // Typedstream stores length prefix after NSString + control bytes; scan for "+" marker (0x2B).
            let tail = data[range.upperBound...]
            if let plusIdx = tail.firstIndex(of: 0x2B) {
                let lenIdx = data.index(after: plusIdx)
                if lenIdx < data.endIndex {
                    let firstByte = data[lenIdx]
                    let length: Int
                    let strStart: Data.Index
                    if firstByte == 0x81, data.distance(from: lenIdx, to: data.endIndex) >= 3 {
                        let lo = Int(data[data.index(lenIdx, offsetBy: 1)])
                        let hi = Int(data[data.index(lenIdx, offsetBy: 2)])
                        length = lo | (hi << 8)
                        strStart = data.index(lenIdx, offsetBy: 3)
                    } else {
                        length = Int(firstByte)
                        strStart = data.index(after: lenIdx)
                    }
                    if length > 0, data.distance(from: strStart, to: data.endIndex) >= length {
                        let slice = data[strStart..<data.index(strStart, offsetBy: length)]
                        if let text = String(data: slice, encoding: .utf8), !text.isEmpty {
                            return text
                        }
                    }
                }
            }
        }
        return nil
    }

    private static func nonEmpty(_ value: String?) -> String? {
        guard let value, !value.isEmpty else { return nil }
        return value
    }
}
