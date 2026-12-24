import HelperCore
import AppKit
import OSLog

final class LifecycleDelegate: NSObject, NSApplicationDelegate {
    let stop: () -> Void
    init(stop: @escaping () -> Void) { self.stop = stop }
    func applicationWillTerminate(_ notification: Notification) { stop() }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let configuration = Configuration()
do {
    let audit = try AuditLog(directory: configuration.auditDirectory)
    let outbox = Outbox(home: configuration.home)
    let cua = CuaDriverSupervisor(home: configuration.home, policyPath: configuration.policyPath, audit: audit,
                                  development: configuration.development)
    defer { cua.shutdown() }
    let channels: ChannelReaderScheduler? = {
        guard let intakeURL = configuration.channelIntakeURL,
              let intakeToken = configuration.channelIntakeToken else { return nil }
        let kakaoConfig: KakaoTalkStoreConfig? = {
            guard let path = configuration.kakaoStorePath, let userID = configuration.kakaoUserID else { return nil }
            return KakaoTalkStoreConfig(storePath: path, userID: userID)
        }()
        let messagesConfig = MessagesStoreConfig(storePath: configuration.messagesStorePath)
        let settings = ChannelReaderSettings(
            machine: configuration.machineName,
            kakao: kakaoConfig,
            messages: messagesConfig
        )
        let cursors = ChannelCursorStore(home: configuration.home)
        let transport = HTTPChannelIntakeClient(baseURL: intakeURL, token: intakeToken)
        return ChannelReaderScheduler(
            settings: settings,
            cursors: cursors,
            transport: transport,
            policyProvider: { Policy.load(path: configuration.policyPath) }
        )
    }()
    defer { channels?.stop() }
    let machine: MachineReportScheduler? = {
        guard let coreURL = configuration.channelIntakeURL,
              let token = configuration.channelIntakeToken else { return nil }
        return MachineReportScheduler(
            transport: HTTPMachineReportClient(baseURL: coreURL, machine: configuration.machineName, token: token),
            policyProvider: { Policy.load(path: configuration.policyPath) }
        )
    }()
    defer { machine?.stop() }
    // The core's capture transport supplies the decisions and the sink (lina#1966, lina#1969).
    let capture = CaptureService(home: configuration.home, policyPath: configuration.policyPath, cua: cua,
                                 decisions: nil, sink: nil)
    defer { capture.stop() }
    let dispatcher = ActionDispatcher(actions: SystemActions.registry(home: configuration.home, outbox: outbox, cua: cua,
                                                                      channels: channels, capture: capture))
    let server = HelperServer(configuration: configuration, dispatcher: dispatcher, audit: audit, outbox: outbox, cua: cua)
    try server.start()
    let delegate = LifecycleDelegate { capture.stop(); server.stop(); channels?.stop(); machine?.stop(); cua.shutdown() }
    app.delegate = delegate
    signal(SIGTERM, SIG_IGN)
    signal(SIGINT, SIG_IGN)
    let signals = [SIGTERM, SIGINT].map { number in
        let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
        source.setEventHandler { capture.stop(); server.stop(); channels?.stop(); machine?.stop(); cua.shutdown(); app.terminate(nil) }
        source.resume()
        return source
    }
    cua.startMonitoring()
    channels?.start()
    machine?.start()
    capture.start()
    let statusItem = CaptureStatusItem(capture: capture)
    withExtendedLifetime((server, signals, cua, channels, machine, capture, statusItem, delegate)) { app.run() }
    server.stop()
} catch {
    Logger(subsystem: "app.lina-os.helper", category: "startup").error("helper startup failed")
    let detail = (error as? HelperError)?.detail ?? "startup failed"
    try? FileHandle.standardError.write(contentsOf: Data((detail + "\n").utf8))
    exit(1)
}
