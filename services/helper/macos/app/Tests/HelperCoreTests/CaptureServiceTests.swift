import XCTest
import CoreGraphics
@testable import HelperCore

final class CaptureServiceTests: XCTestCase {
    private func act(_ rig: CaptureRig, _ field: FakeField) {
        rig.type("abc", in: field)
        rig.clipboard.copy("copied")
        rig.desk.state.withLock { $0.underPointer = editor }
        rig.tap.post(.leftMouseDown)
        rig.tick()
        rig.switchTo(browser)
        rig.advance(3)
    }

    func testNothingIsReadWithoutPolicyGrantSwitchOrConnection() throws {
        typealias Case = (name: String, state: CaptureState, on: [CaptureStream], connected: Bool, setUp: (CaptureRig) -> Void)
        let all = CaptureStream.allCases
        let cases: [Case] = [
            ("no transport", .notConnected, all, false, { _ in }),
            ("no grant", .notGranted, all, true, { $0.policy.withLock { $0 = .observe } }),
            ("unsafe policy", .notGranted, all, true, { $0.policy.withLock { $0 = .restricted } }),
            ("switched off", .off, [], true, { _ in }),
            ("paused", .paused, all, true, { try? $0.service.pause(for: nil) }),
            ("driven by LINA", .drivenByLINA, all, true, { $0.driven.withLock { $0 = true } }),
            ("rules refuse", .on, all, true, { $0.decisions.rule.withLock { $0 = { _ in false } } }),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field, on: item.on, connected: item.connected, configure: item.setUp)
            act(rig, field)
            XCTAssertEqual(rig.events, [], item.name)
            XCTAssertEqual(field.contentReads, 0, item.name)
            XCTAssertEqual(rig.clipboard.reads, 0, item.name)
            XCTAssertEqual(rig.desk.state.withLock { $0.titleReads }, 0, item.name)
            XCTAssertEqual(field.state.withLock { $0.titleReads }, 0, item.name)
            XCTAssertEqual(rig.screen.reads.withLock { $0 }, 0, item.name)
            for stream in all { XCTAssertEqual(rig.service.state(of: stream), item.state, item.name) }
            if item.state != .on { XCTAssertEqual(rig.tap.state.withLock { $0.installs }, 0, item.name) }
        }
    }

    func testPauseDropsTheOpenBurstAndIgnoresWhatHappensMeanwhile() throws {
        let field = FakeField(1), home = try makeTempDir()
        let rig = try CaptureRig(home: home, field: field)
        rig.type("before", in: field)
        try rig.service.pause(for: 900)
        rig.type("during", in: field)
        rig.clipboard.copy("during")
        rig.switchTo(browser); rig.switchTo(editor)
        XCTAssertEqual(rig.service.pausedUntil, rig.clock.withLock { $0 }.addingTimeInterval(900))
        XCTAssertNotNil(CaptureControl(home: home.path).pausedUntil(now: rig.clock.withLock { $0 }), "a restart keeps the pause")
        XCTAssertEqual(rig.events, [])
        rig.advance(900)
        rig.type("after", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.events.count, 1)
        XCTAssertEqual(rig.texts, ["after"])
    }

    func testACopyMadeWhileCaptureWasHeldIsNeverCollected() throws {
        typealias Case = (name: String, hold: (CaptureRig) throws -> Void, release: (CaptureRig) -> Void)
        let cases: [Case] = [
            ("pause", { try $0.service.pause(for: 900) }, { $0.elapse(900) }),
            ("lease", { $0.driven.withLock { $0 = true }; $0.leases.withLock { $0 += 1 }; $0.tick() },
             { $0.driven.withLock { $0 = false } }),
            ("lease between two ticks", { $0.leases.withLock { $0 += 1 } }, { _ in }),
            ("grant", { $0.policy.withLock { $0 = .observe }; $0.tick() }, { $0.policy.withLock { $0 = CaptureRig.granted } }),
            ("permission", { $0.missing.withLock { $0 = ["pasteboard"] }; $0.tick() }, { $0.missing.withLock { $0 = [] } }),
        ]
        for item in cases {
            let rig = try CaptureRig(home: makeTempDir())
            try item.hold(rig)
            rig.clipboard.copy("private")
            item.release(rig)
            // No tick has come since the release.
            rig.switchTo(browser)
            rig.tick()
            XCTAssertEqual(rig.clipboardTexts, [], item.name)
            XCTAssertEqual(rig.clipboard.reads, 0, item.name)
            rig.clipboard.copy("later"); rig.tick()
            XCTAssertEqual(rig.clipboardTexts, ["later"], item.name)
        }
    }

    func testWhatLINATypesInAShortLeaseIsNotTheOwnersText() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.leases.withLock { $0 += 1 }
        rig.type("by LINA ", in: field)
        rig.tick()
        rig.type("mine", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["mine"])
        // Nor is a window LINA brings forward before the next tick notices the lease.
        rig.driven.withLock { $0 = true }
        rig.desk.state.withLock { $0.windows[101] = (9, .known("other.txt")) }
        rig.change(.focus)
        XCTAssertEqual(rig.count(.windowFocus), 0)
    }

    func testAClickAndAnAppSwitchOfAShortLeaseAreNotTheOwners() throws {
        let rig = try CaptureRig(home: makeTempDir())
        rig.desk.state.withLock { $0.underPointer = editor }
        // The lease began and ended before its input is handled.
        rig.leases.withLock { $0 += 1 }
        rig.tap.post(.leftMouseDown)
        XCTAssertEqual(rig.count(.click), 0)
        rig.switchTo(browser)
        XCTAssertEqual(rig.count(.appSwitch), 0)
        rig.tap.post(.leftMouseDown)
        rig.switchTo(editor)
        XCTAssertEqual(rig.events.map(\.content), [.click, .appSwitch])
    }

    func testTypedTextOffLeavesOtherStreamsRunning() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("abc", in: field)
        try rig.service.set(.typedText, on: false)
        let reads = field.contentReads
        act(rig, field)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(field.contentReads, reads)
        XCTAssertEqual(rig.count(.appSwitch), 1)
        XCTAssertEqual(rig.clipboardTexts, ["copied"])
    }

    func testRulesAreAskedBeforeEachReadAndAgainBeforeHandOver() throws {
        let field = FakeField(1)
        let excluded = try CaptureRig(home: makeTempDir(), field: field) {
            $0.decisions.rule.withLock { $0 = { $0.windowTitle != .known("notes.txt") } }
        }
        act(excluded, field)
        XCTAssertEqual(field.contentReads, 0)
        XCTAssertEqual(excluded.clipboard.reads, 0)

        let other = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: other)
        rig.type("abc", in: other)
        rig.decisions.rule.withLock { $0 = { $0.stage == .beforeRead } }
        rig.advance(2)
        XCTAssertEqual(rig.events, [])
        let last = rig.decisions.asked.withLock { $0.last { $0.stage == .beforeHandOver } }
        XCTAssertEqual(last?.field?.name, "Body")
        XCTAssertEqual(last?.app, editor)
    }

    func testAPauseWhileAnEventWaitsForTheCoreStopsIt() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        let gate = DispatchSemaphore(value: 0)
        rig.sink.gate.withLock { $0 = gate }
        rig.switchTo(browser)
        rig.switchTo(editor)
        // One event may already be inside the sink; the one behind it must not follow.
        try rig.service.pause(for: nil)
        gate.signal(); gate.signal()
        XCTAssertLessThanOrEqual(rig.events.count, 1)
    }

    func testAppSwitchesNeedNoPermission() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) {
            $0.missing.withLock { $0 = ["accessibility", "input_monitoring", "pasteboard"] }
            $0.desk.state.withLock { $0.windows = [:] }
        }
        act(rig, field)
        XCTAssertEqual(rig.events.map(\.content), [.appSwitch])
        XCTAssertEqual(rig.events.first?.app, browser)
        XCTAssertEqual(rig.events.first?.windowTitle, .unavailable)
        XCTAssertEqual(rig.tap.state.withLock { $0.installs }, 0)
        XCTAssertEqual(field.contentReads, 0)
        let typed = rig.service.status()["streams"]?.object?["capture.typed_text"]
        XCTAssertEqual(typed, .object(["state": .string("permission_missing"),
                                       "missing_permissions": .array([.string("accessibility"), .string("input_monitoring")])]))
        XCTAssertTrue(rig.service.menu().contains { $0.title == "Typed Text (macOS permission missing)" })
    }

    func testClickBelongsToTheWindowUnderThePointer() throws {
        let rig = try CaptureRig(home: makeTempDir())
        rig.desk.state.withLock { $0.underPointer = browser }
        rig.tap.post(.leftMouseDown, at: CGPoint(x: 5, y: 5))
        XCTAssertEqual(rig.events.map(\.content), [.click])
        XCTAssertEqual(rig.events.first?.app, browser)

        // The event names its window, so the app below a closed popup does not get the click.
        rig.desk.state.withLock { $0.windowOwners = [42: editor] }
        rig.tap.post(.leftMouseDown, window: 42)
        rig.tap.post(.leftMouseDown, window: 43)
        XCTAssertEqual(rig.events.map(\.app), [browser, editor])

        func window(_ pid: Int32, _ frame: CGRect, alpha: Double = 1) -> [String: Any] {
            [kCGWindowOwnerPID as String: pid, kCGWindowAlpha as String: alpha,
             kCGWindowBounds as String: frame.dictionaryRepresentation]
        }
        let windows = [window(1, CGRect(x: 0, y: 0, width: 500, height: 500), alpha: 0),
                       window(2, CGRect(x: 0, y: 0, width: 10, height: 10)),
                       window(3, CGRect(x: 0, y: 0, width: 100, height: 100))]
        XCTAssertEqual(WindowHit.owner(at: CGPoint(x: 5, y: 5), in: windows), 2)
        XCTAssertEqual(WindowHit.owner(at: CGPoint(x: 50, y: 50), in: windows), 3)
        XCTAssertNil(WindowHit.owner(at: CGPoint(x: 300, y: 300), in: windows))
    }

    func testAClickedWindowIsFoundByItsNumber() {
        func window(_ number: UInt32, _ pid: Int32) -> [String: Any] {
            [kCGWindowNumber as String: number, kCGWindowOwnerPID as String: pid]
        }
        let windows = [window(41, 1), window(42, 2)]
        XCTAssertEqual(WindowHit.owner(ofWindow: 42, in: windows), 2)
        XCTAssertNil(WindowHit.owner(ofWindow: 43, in: windows))
    }

    func testClipboardIsMaskedBoundedAndRefusedByRule() throws {
        let rig = try CaptureRig(home: makeTempDir())
        let exact = String(repeating: "가", count: 1000)
        let card = "4111 1111 1111 1111"
        for text in [exact, exact + "나", String(repeating: "x", count: 989) + " " + card, "password: hunter2"] {
            rig.clipboard.copy(text)
            rig.tick()
        }
        let contents = rig.events.map(\.content)
        XCTAssertEqual(contents.prefix(2), [.clipboard(text: exact, truncated: false), .clipboard(text: exact, truncated: true)])
        XCTAssertEqual(rig.clipboardTexts.map(\.count), [1000, 1000, 1000, "password: ".count + CaptureMask.mask.count])
        XCTAssertFalse(rig.clipboardTexts.contains { $0.contains("4111") || $0.contains("hunter2") })

        let reads = rig.clipboard.reads
        rig.clipboard.copy("from a password manager", concealed: true); rig.tick()
        rig.decisions.rule.withLock { $0 = { $0.app != editor } }
        // Copied in an excluded app, seen only as another app comes forward.
        rig.clipboard.copy("excluded")
        rig.switchTo(browser); rig.tick()
        XCTAssertEqual(rig.clipboard.reads, reads)
        XCTAssertEqual(rig.clipboardTexts.count, 4)
    }

    func testASlowSinkDoesNotHoldTheTapAndADisabledTapComesBack() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        let gate = DispatchSemaphore(value: 0)
        rig.sink.gate.withLock { $0 = gate }
        rig.switchTo(browser); rig.switchTo(editor)
        // Every callback below returns while the sink is still blocked on the gate.
        for _ in 0..<50 { rig.tap.post(.keyDown) }
        for expected in 1...2 {
            rig.tap.state.withLock { $0.enabled = false }
            rig.tap.post(.tapDisabledByTimeout)
            XCTAssertTrue(rig.tap.state.withLock { $0.enabled })
            XCTAssertEqual(rig.service.status()["event_tap"], .object(["installed": .bool(true), "reenabled": .number(Double(expected))]))
        }
        // macOS can also disable it without a notice.
        rig.tap.state.withLock { $0.enabled = false }
        rig.tick()
        XCTAssertTrue(rig.tap.state.withLock { $0.enabled })
        XCTAssertEqual(rig.service.status()["event_tap"], .object(["installed": .bool(true), "reenabled": .number(3)]))
        gate.signal(); gate.signal()
        XCTAssertEqual(rig.count(.appSwitch), 2)
        rig.type("abc", in: field)
        rig.sink.gate.withLock { $0 = nil }
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["abc"])
    }

    func testActivityAsksForScreenReadsOnlyInASessionAndNotMoreOftenThanTheFloor() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        let reads = { rig.screen.reads.withLock { $0 } }
        rig.screen.active.withLock { $0 = false }
        rig.type("a", in: field)
        XCTAssertEqual(reads(), 0)
        rig.screen.active.withLock { $0 = true }
        rig.type("bcd", in: field)
        rig.clipboard.copy("x"); rig.tick()
        XCTAssertEqual(reads(), 1)
        rig.advance(1.4)
        rig.type("e", in: field)
        XCTAssertEqual(reads(), 1)
        rig.advance(0.2)
        rig.clipboard.copy("y"); rig.tick()
        XCTAssertEqual(reads(), 2)
        rig.decisions.rule.withLock { $0 = { $0.purpose != .screenRead } }
        rig.advance(5)
        rig.type("f", in: field)
        XCTAssertEqual(reads(), 2)
    }

    func testAFailedHandOverIsCountedAndNotRetriedFromDisk() throws {
        let home = try makeTempDir()
        let rig = try CaptureRig(home: home)
        rig.sink.fails.withLock { $0 = true }
        rig.clipboard.copy("copied"); rig.tick()
        XCTAssertEqual(rig.events, [])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["delivery_failed": .number(1)]))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: home.path), ["capture.json"])
    }

    func testSwitchesStartOffAndADamagedFileMeansOff() throws {
        let home = try makeTempDir()
        let control = CaptureControl(home: home.path)
        XCTAssertFalse(CaptureStream.allCases.contains(where: control.isOn))
        try control.set(.clicks, on: true)
        XCTAssertTrue(CaptureControl(home: home.path).isOn(.clicks))
        try Data("damaged".utf8).write(to: home.appendingPathComponent("capture.json"))
        XCTAssertFalse(CaptureControl(home: home.path).isOn(.clicks))
    }

    func testCallersMaySwitchOffAndPauseButNeverTheReverse() throws {
        let home = try makeTempDir()
        func send(_ rig: CaptureRig, _ action: String, _ args: [String: JSONValue] = [:]) -> Response {
            ActionDispatcher(actions: CaptureActions.registry(rig.service))
                .dispatch(Request(action: action, args: args), policy: CaptureRig.granted)
        }
        func assertRefused(_ response: Response, _ name: String) {
            XCTAssertFalse(response.ok, name)
            XCTAssertEqual(response.error?.code, .notAllowed, name)
            XCTAssertTrue(response.error?.detail.contains("only the owner") == true, name)
        }
        do {
            let rig = try CaptureRig(home: home, on: [])
            assertRefused(send(rig, "capture.clicks", ["on": .bool(true)]), "switch on")
            XCTAssertEqual(rig.service.state(of: .clicks), .off)
            try rig.service.perform(.toggle(.clicks, on: true))
            try rig.service.perform(.toggle(.clipboard, on: true))
            XCTAssertEqual(rig.service.state(of: .clicks), .on)
            XCTAssertTrue(send(rig, "capture.clicks", ["on": .bool(false)]).ok)
            XCTAssertEqual(rig.service.state(of: .clicks), .off)

            // A shorter pause must not replace the owner's; a longer one may.
            let start = rig.clock.withLock { $0 }
            try rig.service.perform(.pause(900))
            XCTAssertTrue(send(rig, "capture.pause", ["for_s": .number(1)]).ok)
            XCTAssertEqual(rig.service.pausedUntil, start.addingTimeInterval(900))
            XCTAssertTrue(send(rig, "capture.pause", ["for_s": .number(1800)]).ok)
            XCTAssertEqual(rig.service.pausedUntil, start.addingTimeInterval(1800))
            try rig.service.perform(.pause(nil))
            XCTAssertTrue(send(rig, "capture.pause", ["for_s": .number(1)]).ok)
            XCTAssertEqual(rig.service.pausedUntil, .distantFuture)
            assertRefused(send(rig, "capture.resume"), "resume")
            XCTAssertEqual(rig.service.state(of: .clipboard), .paused)
        }
        let restarted = try CaptureRig(home: home, on: [])
        assertRefused(send(restarted, "capture.resume"), "resume after a restart")
        assertRefused(send(restarted, "capture.clicks", ["on": .bool(true)]), "switch on after a restart")
        XCTAssertEqual(restarted.service.pausedUntil, .distantFuture)
        XCTAssertEqual(restarted.service.state(of: .clipboard), .paused)
        try restarted.service.perform(.resume)
        XCTAssertEqual(restarted.service.state(of: .clipboard), .on)
        XCTAssertEqual(restarted.service.state(of: .clicks), .off)
    }

    func testActionsSwitchPauseAndReportThroughTheDispatcher() throws {
        let rig = try CaptureRig(home: makeTempDir(), on: [.clicks])
        let dispatcher = ActionDispatcher(actions: SystemActions.registry(home: "/nonexistent-lina-test", capture: rig.service, probe: { [:] }))
        let clicksOnly = parsePolicy(#"{"actions":{"capture.clicks":{}}}"#)
        func send(_ action: String, _ args: [String: JSONValue] = [:], _ policy: Policy) -> Response {
            dispatcher.dispatch(Request(action: action, args: args), policy: policy)
        }
        XCTAssertEqual(rig.service.indicator, .recording)
        XCTAssertEqual(send("capture.typed_text", ["on": .bool(false)], clicksOnly).error?.code, .notAllowed)
        XCTAssertEqual(send("capture.clicks", ["on": .string("yes")], clicksOnly).error?.code, .badRequest)
        XCTAssertTrue(send("capture.pause", ["for_s": .number(900)], clicksOnly).ok)
        XCTAssertEqual(rig.service.state(of: .clicks), .paused)
        XCTAssertEqual(rig.service.indicator, .paused)
        XCTAssertTrue(send("capture.clicks", ["on": .bool(false)], clicksOnly).ok)
        XCTAssertEqual(rig.service.state(of: .clicks), .off)
        for policy in [Policy.observe, .restricted, parsePolicy(#"{"profile":"operate"}"#)] {
            XCTAssertEqual(send("capture.pause", [:], policy).error?.code, .notAllowed)
            XCTAssertEqual(send("capture.clicks", ["on": .bool(false)], policy).error?.code, .notAllowed)
            XCTAssertNotNil(send("status", [:], policy).result?["capture"]?.object?["streams"])
        }
    }

    func testTheCallbackTakesOnlyReturnAsAFactAndNothingFromANotice() throws {
        // Made here and never posted.
        let press = try XCTUnwrap(CGEvent(keyboardEventSource: nil, virtualKey: 36, keyDown: true))
        press.flags = .maskShift
        XCTAssertTrue(TapInput(.keyDown, press).isReturn)
        XCTAssertTrue(TapInput(.keyDown, press).flags.contains(.maskShift))
        let notice = TapInput(.tapDisabledByTimeout, press)
        XCTAssertFalse(notice.isReturn)
        XCTAssertEqual(notice.flags, [])
        let letter = try XCTUnwrap(CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true))
        XCTAssertFalse(TapInput(.keyDown, letter).isReturn)
    }

    func testSiteOfWebContentIsKnownOrRefused() {
        let cases: [(String, CaptureSite)] = [
            ("https://Mail.Test/inbox", .host("mail.test")), ("vscode-file://app/index.html", .notWeb),
            ("about:srcdoc", .unknown), ("data:text/html,x", .unknown),
            ("chrome-extension://abc/popup.html", .unknown), ("moz-extension://abc/popup.html", .unknown),
            ("safari-web-extension://abc/popup.html", .unknown), ("chrome://password-manager/passwords", .unknown),
        ]
        for (url, site) in cases { XCTAssertEqual(SystemCaptureField.site(of: URL(string: url)!), site, url) }
    }
}
