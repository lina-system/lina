import Foundation
import OSLog

public struct ChannelReaderSettings: Sendable {
    public static let defaultIntervalSeconds: TimeInterval = 600 // 10 minutes
    /// Safe target budget below core's 64 KiB (`talk::MAX_BODY_BYTES`) intake request limit.
    public static let defaultMaxBatchBytes: Int = 48 * 1024
    public static let hardMaxBodyBytes: Int = 64 * 1024

    public let machine: String
    public let kakao: KakaoTalkStoreConfig?
    public let messages: MessagesStoreConfig?
    public let intervalSeconds: TimeInterval
    public let maxBatchBytes: Int

    public init(
        machine: String,
        kakao: KakaoTalkStoreConfig? = nil,
        messages: MessagesStoreConfig? = nil,
        intervalSeconds: TimeInterval = defaultIntervalSeconds,
        maxBatchBytes: Int = defaultMaxBatchBytes
    ) {
        self.machine = machine
        self.kakao = kakao
        self.messages = messages
        self.intervalSeconds = intervalSeconds
        self.maxBatchBytes = min(max(1024, maxBatchBytes), Self.hardMaxBodyBytes - 1024)
    }
}

/// Runs periodic channel passes (every 10 minutes by default): KakaoTalk first, then Messages.
/// Reports every pass to core (including 0-message passes and failures), and advances cursors only
/// after core intake succeeds.
public final class ChannelReaderScheduler: @unchecked Sendable {
    private let settings: ChannelReaderSettings
    private let cursors: ChannelCursorStore
    private let transport: ChannelIntakeTransport
    private let policyProvider: @Sendable () -> Policy
    private let now: @Sendable () -> Date
    private let queue = DispatchQueue(label: "app.lina-os.helper.channels")
    private var timer: DispatchSourceTimer?
    private let logger = Logger(subsystem: "app.lina-os.helper", category: "channels")

    public init(
        settings: ChannelReaderSettings,
        cursors: ChannelCursorStore,
        transport: ChannelIntakeTransport,
        policyProvider: @escaping @Sendable () -> Policy,
        now: @escaping @Sendable () -> Date = { Date() }
    ) {
        self.settings = settings
        self.cursors = cursors
        self.transport = transport
        self.policyProvider = policyProvider
        self.now = now
    }

    public func start() {
        queue.sync {
            guard timer == nil else { return }
            if StoreSnapshotCopy.removeLeftovers() > 0 {
                logger.error("a store copy of an earlier run could not be removed")
            }
            let source = DispatchSource.makeTimerSource(queue: queue)
            let interval = max(1, Int(settings.intervalSeconds))
            source.schedule(deadline: .now() + .seconds(interval), repeating: .seconds(interval))
            source.setEventHandler { [weak self] in
                guard let self else { return }
                Task { _ = await self.runPass() }
            }
            timer = source
            source.resume()
        }
    }

    public func stop() {
        queue.sync {
            timer?.cancel()
            timer = nil
        }
    }

    deinit {
        timer?.cancel()
    }

    /// Executes one ordered pass (KakaoTalk, then Messages) if policy grants `channels.read`.
    @discardableResult
    public func runPass() async -> [ChannelPassReport] {
        guard policyProvider().allows("channels.read") else {
            return []
        }
        var reports: [ChannelPassReport] = []

        if let kakao = settings.kakao {
            let report = await runChannel(name: "kakao") { cursor in
                let leftOut = try await self.answered { try await self.transport.leftOutRooms(channel: "kakao") }
                return try KakaoTalkReader.readNewRecords(config: kakao, afterRowID: cursor, leftOut: leftOut)
            }
            reports.append(report)
        }

        if let messages = settings.messages {
            let report = await runChannel(name: "messages") { cursor in
                try await MessagesReader.readNewRecords(config: messages, afterRowID: cursor) { rooms in
                    try await self.answered { try await self.transport.leftOut(of: rooms, channel: "messages") }
                }
            }
            reports.append(report)
        }

        return reports
    }

    private struct Batch {
        let messages: [ChannelMessage]
        /// The last row of which nothing is left for a later batch.
        let doneRowID: Int64
    }

    /// Whatever keeps the core from answering means that nobody knows which rooms are left out.
    private func answered<T>(_ ask: () async throws -> T) async throws -> T {
        do {
            return try await ask()
        } catch {
            throw ChannelReadError.roomsUnknown
        }
    }

    private func runChannel(
        name: String,
        read: (Int64) async throws -> (records: [ChannelMessageRecord], nextRowID: Int64)
    ) async -> ChannelPassReport {
        let passTime = now()
        let cursor = cursors.cursor(for: name)
        do {
            let (records, nextRowID) = try await read(cursor)
            if records.isEmpty {
                let report = ChannelPassReport.ok(
                    channel: name,
                    machine: settings.machine,
                    at: passTime,
                    messages: []
                )
                do {
                    try await transport.submit(report)
                    try? cursors.advance(channel: name, to: nextRowID)
                } catch {
                    logger.error("channel intake delivery failed")
                }
                return report
            }

            let batches = partitionBatches(
                records: records,
                channel: name,
                at: passTime,
                budget: settings.maxBatchBytes
            )
            var delivered: [ChannelMessage] = []
            for batch in batches {
                // The owner may have left a room out since the read.
                var named: Set<Data> = []
                let rooms = batch.messages.map(\.room).filter { named.insert(Data($0.utf8)).inserted }
                let answer = try await answered { try await transport.leftOut(of: rooms, channel: name) }
                let leftOut = Set(answer.map { Data($0.utf8) })
                let messages = batch.messages.filter { !leftOut.contains(Data($0.room.utf8)) }
                let report = ChannelPassReport.ok(
                    channel: name,
                    machine: settings.machine,
                    at: passTime,
                    messages: messages
                )
                do {
                    try await transport.submit(report)
                    try? cursors.advance(channel: name, to: batch.doneRowID)
                    delivered.append(contentsOf: messages)
                } catch {
                    logger.error("channel intake delivery failed")
                    break
                }
            }
            return ChannelPassReport.ok(
                channel: name,
                machine: settings.machine,
                at: passTime,
                messages: delivered
            )
        } catch let error as ChannelReadError {
            let report = ChannelPassReport.failed(
                channel: name,
                machine: settings.machine,
                at: passTime,
                code: error.passCode
            )
            do {
                try await transport.submit(report)
            } catch {
                logger.error("channel failure delivery failed")
            }
            return report
        } catch {
            let report = ChannelPassReport.failed(
                channel: name,
                machine: settings.machine,
                at: passTime,
                code: ChannelReadError.storeUnreadable.passCode
            )
            do {
                try await transport.submit(report)
            } catch {
                logger.error("channel failure delivery failed")
            }
            return report
        }
    }

    private func partitionBatches(
        records: [ChannelMessageRecord],
        channel: String,
        at passTime: Date,
        budget: Int
    ) -> [Batch] {
        let encoder = JSONEncoder()
        let envelopeBytes = (try? encoder.encode(
            ChannelPassReport.ok(channel: channel, machine: settings.machine, at: passTime, messages: [])
        ).count) ?? 128

        var batches: [Batch] = []
        var currentMessages: [ChannelMessage] = []
        var currentBytes = envelopeBytes
        var currentMaxRowID: Int64 = 0

        for record in records {
            let fitted = fitMessage(
                record.message,
                channel: channel,
                at: passTime,
                budget: budget,
                encoder: encoder
            )
            let messageBytes = (try? encoder.encode(fitted).count) ?? budget
            let separatorBytes = currentMessages.isEmpty ? 0 : 1
            if !currentMessages.isEmpty && currentBytes + separatorBytes + messageBytes > budget {
                // A message in several chats has a row for each, all with one row ID. Until the last of them is handed in, the
                // cursor stays before it, and the core drops the ones it is given again.
                let done = min(currentMaxRowID, record.rowID - 1)
                batches.append(Batch(messages: currentMessages, doneRowID: done))
                currentMessages = []
                currentBytes = envelopeBytes
                currentMaxRowID = 0
            }
            currentMessages.append(fitted)
            currentBytes += (currentMessages.count > 1 ? 1 : 0) + messageBytes
            if record.rowID > currentMaxRowID {
                currentMaxRowID = record.rowID
            }
        }
        if !currentMessages.isEmpty {
            batches.append(Batch(messages: currentMessages, doneRowID: currentMaxRowID))
        }
        return batches
    }

    private func fitMessage(
        _ message: ChannelMessage,
        channel: String,
        at passTime: Date,
        budget: Int,
        encoder: JSONEncoder
    ) -> ChannelMessage {
        func reportSize(_ candidate: ChannelMessage) -> Int {
            let report = ChannelPassReport.ok(
                channel: channel,
                machine: settings.machine,
                at: passTime,
                messages: [candidate]
            )
            return (try? encoder.encode(report).count) ?? Int.max
        }
        if reportSize(message) <= budget {
            return message
        }

        // Drop attachments only if even empty text with attachments exceeds the budget.
        var attachments = message.attachments
        func withText(_ text: String) -> ChannelMessage {
            ChannelMessage(
                channel: message.channel,
                account: message.account,
                room: message.room,
                roomName: message.roomName,
                id: message.id,
                sender: message.sender,
                senderName: message.senderName,
                senderPhone: message.senderPhone,
                senderMail: message.senderMail,
                ts: message.ts,
                text: text,
                attachments: attachments
            )
        }
        if attachments != nil && reportSize(withText("")) > budget {
            attachments = nil
        }

        let suffix = "... [truncated]"
        if reportSize(withText(suffix)) > budget {
            return withText("")
        }

        let scalars = Array(message.text.unicodeScalars)
        var low = 0
        var high = scalars.count
        var best = suffix
        while low <= high {
            let mid = low + (high - low) / 2
            let prefix = String(String.UnicodeScalarView(scalars[0..<mid]))
            let candidate = prefix + suffix
            if reportSize(withText(candidate)) <= budget {
                best = candidate
                low = mid + 1
            } else {
                high = mid - 1
            }
        }
        return withText(best)
    }
}
