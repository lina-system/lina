import AppKit
import HelperCore
import OSLog

/// The menu bar's recording indicator, with every switch and the pause.
@MainActor
final class CaptureStatusItem: NSObject, NSMenuDelegate {
    private let capture: CaptureService
    private var item: NSStatusItem?
    private var timer: Timer?
    private var commands: [CaptureMenuItem.Command] = []

    init(capture: CaptureService) {
        self.capture = capture
        super.init()
        refresh()
        // Grants and pauses also change outside this menu.
        timer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.refresh() }
        }
    }

    private func refresh() {
        let symbol: String, label: String
        switch capture.indicator {
        case .hidden:
            if let item { NSStatusBar.system.removeStatusItem(item) }
            item = nil
            return
        case .idle: (symbol, label) = ("circle.slash", "LINA activity capture is off")
        case .paused: (symbol, label) = ("pause.circle", "LINA activity capture is paused")
        case .recording: (symbol, label) = ("record.circle", "LINA is capturing activity")
        }
        if item == nil {
            let created = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            let menu = NSMenu()
            menu.delegate = self
            created.menu = menu
            item = created
        }
        item?.button?.image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)
        item?.button?.toolTip = label
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        commands = []
        for entry in capture.menu() {
            let row = NSMenuItem(title: entry.title, action: #selector(choose), keyEquivalent: "")
            row.target = self
            row.state = entry.checked ? .on : .off
            row.tag = commands.count
            commands.append(entry.command)
            menu.addItem(row)
        }
    }

    @objc private func choose(_ sender: NSMenuItem) {
        do { try capture.perform(commands[sender.tag]) } catch {
            Logger(subsystem: "app.lina-os.helper", category: "capture").error("capture setting was not saved")
            NSSound.beep()
        }
        refresh()
    }
}
