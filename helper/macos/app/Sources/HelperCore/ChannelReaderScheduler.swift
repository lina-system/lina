import Foundation
import OSLog

public struct ChannelReaderSettings: Sendable {
    public static let defaultIntervalSeconds: TimeInterval = 600 // 10 minutes

    public let machine: String
    public let kakao: KakaoTalkStoreConfig?
    public let messages: MessagesStoreConfig?
    public let intervalSeconds: TimeInterval

    public init(
        machine: String,
        kakao: KakaoTalkStoreConfig? = nil,
        messages: MessagesStoreConfig? = nil,
        intervalSeconds: TimeInterval = defaultIntervalSeconds
    ) {
        self.machine = machine
        self.kakao = kakao
        self.messages = messages
        self.intervalSeconds = intervalSeconds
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
                try KakaoTalkReader.readNew(config: kakao, afterRowID: cursor)
            }
            reports.append(report)
        }

        if let messages = settings.messages {
            let report = await runChannel(name: "messages") { cursor in
                try MessagesReader.readNew(config: messages, afterRowID: cursor)
            }
            reports.append(report)
        }

        return reports
    }

    private func runChannel(
        name: String,
        read: (Int64) throws -> (messages: [ChannelMessage], nextRowID: Int64)
    ) async -> ChannelPassReport {
        let passTime = now()
        let cursor = cursors.cursor(for: name)
        do {
            let (messages, nextRowID) = try read(cursor)
            let report = ChannelPassReport.ok(
                channel: name,
                machine: settings.machine,
                at: passTime,
                messages: messages
            )
            do {
                try await transport.submit(report)
                try? cursors.advance(channel: name, to: nextRowID)
            } catch {
                logger.error("channel intake delivery failed")
            }
            return report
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
}
