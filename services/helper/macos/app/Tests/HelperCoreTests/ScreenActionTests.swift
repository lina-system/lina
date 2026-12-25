import XCTest
import ScreenCaptureKit
@testable import HelperCore

private final class ScreenFixture: @unchecked Sendable {
    var now: TimeInterval = 1000
    var lastInput: TimeInterval = 0
    var locked = false
    var windowID: UInt32 = 7
    var address: String? = "https://example.com/a"
    var isBrowser = true
    var hasWindow = true
    var frontError: HelperError?
    /// Replaces the clock when requests run on several threads.
    var hold: (() -> Void)?
    var root = FakeElement("AXWindow", frame: CGRect(x: 0, y: 0, width: 100, height: 100))
    var frontReads = 0
    var pictures: [UInt32] = []
    var onSleep: (TimeInterval) -> Void = { _ in }
    var onPicture: () throws -> Void = {}
    private(set) var actions: ScreenActions!

    init() {
        actions = ScreenActions(probe: { ["accessibility": .bool(true), "screen_recording": .bool(true)] }, dependencies: ScreenDependencies(
            now: { [self] in now }, sleep: { [self] in
                if let hold { return hold() }
                now += $0; onSleep(now)
            },
            idle: { [self] in now - lastInput }, keyIdle: { [self] in now - lastInput }, keyPresses: { 0 },
            locked: { [self] in locked }, secureInput: { true },
            frontKey: { [self] _ in .init(pid: 1, window: windowID) },
            front: { [self] _ in
                frontReads += 1
                if let frontError { throw frontError }
                let window = ScreenWindow(id: windowID, title: "Title", address: address, isPrivate: nil, isBrowser: isBrowser,
                                          frame: CGRect(x: 0, y: 0, width: 100, height: 100), root: root)
                return (RunningApp(pid: 1, bundleID: "com.example.Test", name: "Test"), hasWindow ? window : nil)
            },
            recognize: { [self] id, _ in pictures.append(id); try onPicture(); return ["한글", "text"] }))
    }
    func next(abandoned: @escaping @Sendable () -> Bool = { false }) throws -> [String: JSONValue] {
        var context = testContext(timeout: 60)
        context.abandoned = abandoned
        return try actions.next.run(context)
    }
    /// The arguments of a caller that decided on the page now in front.
    var approved: [String: JSONValue] { ["window": .number(Double(windowID)), "address": address.map(JSONValue.string) ?? .null] }
    func outline(_ limits: [String: JSONValue] = [:]) throws -> [String: JSONValue] {
        try actions.outline.run(testContext(approved, limits: limits))
    }
    func values(_ ids: [String]) throws -> [[String: JSONValue]] {
        guard case .array(let values) = try actions.values.run(testContext(["ids": .array(ids.map(JSONValue.string))]))["values"] else { return [] }
        return values.compactMap(\.object)
    }
    func text(_ args: [String: JSONValue]? = nil) throws -> [String: JSONValue] { try actions.text.run(testContext(args ?? approved)) }
}

private func nodes(_ outline: [String: JSONValue]) -> [[String: JSONValue]] {
    guard case .array(let nodes) = outline["nodes"] else { return [] }
    return nodes.compactMap(\.object)
}

final class ScreenActionTests: XCTestCase {
    private let box = CGRect(x: 10, y: 10, width: 10, height: 10)

    func testNextWaitsForAPauseAfterInputOrAWindowChange() throws {
        let f = ScreenFixture()
        XCTAssertEqual(try f.next()["settle"], .null)
        XCTAssertEqual(f.now, 1025)

        f.onSleep = { if $0 == 1030 { f.lastInput = 1030 } }
        let paused = try f.next()
        XCTAssertEqual(paused["settle"], .string("input"))
        XCTAssertEqual(paused["idle_s"], .number(2))
        XCTAssertEqual(f.now, 1032)
        XCTAssertEqual(try f.next()["settle"], .null, "the same pause settles once")
        XCTAssertEqual(f.now, 1057)

        f.windowID = 8 // Between two requests: the next one must still see it.
        XCTAssertEqual(try f.next()["settle"], .string("window"))
        XCTAssertEqual(f.now, 1057)
    }

    func testNextReturnsFactsAndNoContent() throws {
        let f = ScreenFixture()
        let facts = try f.next()
        XCTAssertEqual(Set(facts.keys), ["settle", "app", "window", "locked", "secure_input", "idle_s", "types_hard"])
        XCTAssertEqual(facts["app"], .object(["bundle_id": .string("com.example.Test"), "name": .string("Test")]))
        XCTAssertEqual(facts["window"], .object(["id": .number(7), "title": .string("Title"),
                                                 "address": .string("https://example.com/a"), "private": .null]))
        XCTAssertEqual(facts["secure_input"], .bool(true))
        XCTAssertEqual(f.root.valueReads, 0)

        f.locked = true; f.frontReads = 0
        let locked = try f.next()
        XCTAssertEqual(locked["locked"], .bool(true))
        XCTAssertEqual(locked["window"], .null)
        assertHelperError(.targetNotFound) { _ = try f.outline() }
        XCTAssertEqual(f.frontReads, 0)
    }

    func testNextReportsAnAppWithoutAUsableWindow() throws {
        let f = ScreenFixture()
        f.hasWindow = false
        let facts = try f.next()
        XCTAssertEqual(facts["window"], .null)
        XCTAssertEqual(facts["app"]?.object?["bundle_id"], .string("com.example.Test"))
        XCTAssertEqual(facts["locked"], .bool(false))
        assertHelperError(.targetNotFound) { _ = try f.outline() }
    }

    func testSettleSurvivesAFailedFactRead() throws {
        let f = ScreenFixture()
        _ = try f.next()
        f.windowID = 8; f.frontError = HelperError(.targetNotFound, "gone")
        assertHelperError(.targetNotFound) { _ = try f.next() }
        f.frontError = nil
        XCTAssertEqual(try f.next()["settle"], .string("window"))
        XCTAssertEqual(try f.next()["settle"], .null, "a reported settle is not repeated")
    }

    func testAbandonedNextLeavesTheSettleToTheNextRequest() throws {
        let f = ScreenFixture()
        _ = try f.next()
        let gone = Locked(false)
        f.onSleep = { _ in f.windowID = 8; gone.withLock { $0 = true } }
        XCTAssertThrowsError(try f.next(abandoned: { gone.withLock { $0 } }))
        XCTAssertEqual(f.now, 1025.25, "it stops at the next look, not after the whole wait")
        f.onSleep = { _ in }
        XCTAssertEqual(try f.next()["settle"], .string("window"))
    }

    func testClientThatLeavesDuringTheFactReadLeavesTheSettle() throws {
        let f = ScreenFixture()
        _ = try f.next()
        f.windowID = 8
        let before = f.frontReads
        _ = try f.next(abandoned: { f.frontReads > before })
        XCTAssertEqual(try f.next()["settle"], .string("window"))
    }

    func testRequestsThatWaitTogetherGetTheSameSettle() throws {
        let f = ScreenFixture()
        _ = try f.next()
        var inner: [String: JSONValue] = [:]
        f.onSleep = { _ in
            f.onSleep = { _ in }
            f.windowID = 8
            inner = (try? f.next()) ?? [:]
        }
        XCTAssertEqual(try f.next()["settle"], .string("window"))
        XCTAssertEqual(inner["settle"], .string("window"))
    }

    func testWaitingNextCallsLeaveTheOtherActionsAvailable() {
        let f = ScreenFixture()
        let started = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        let gone = Locked(false)
        f.hold = { started.signal(); release.wait() }
        let dispatcher = ActionDispatcher(actions: ["screen.next": f.actions.next, "status": Action { _ in [:] }])
        let policy = parsePolicy(#"{"actions":{"screen.next":{}}}"#)
        let waiting = DispatchGroup()
        for _ in 0..<4 {
            DispatchQueue.global().async(group: waiting) {
                _ = dispatcher.dispatch(Request(action: "screen.next"), policy: policy) { gone.withLock { $0 } }
            }
        }
        for _ in 0..<4 { XCTAssertEqual(started.wait(timeout: .now() + 5), .success) }
        XCTAssertNil(dispatcher.dispatch(Request(action: "status"), policy: policy).error)
        XCTAssertEqual(dispatcher.dispatch(Request(action: "screen.next"), policy: policy).error?.code, .busy)
        gone.withLock { $0 = true }
        for _ in 0..<4 { release.signal() }
        XCTAssertEqual(waiting.wait(timeout: .now() + 5), .success)
    }

    func testHungCapturesLeaveTheOtherActionsAvailable() {
        let f = ScreenFixture()
        let started = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        f.onPicture = { started.signal(); release.wait(); throw HelperError(.timeout, "released") }
        // It hangs before the capture, so the test takes no picture.
        let screenshot = ScreenshotAction.make(outbox: Outbox(home: NSTemporaryDirectory()), apps: .system) { started.signal(); release.wait(); return [:] }
        let policy = parsePolicy(#"{"actions":{"screen.text":{},"screenshot":{}}}"#)
        for request in [Request(action: "screen.text", args: f.approved), Request(action: "screenshot")] {
            let dispatcher = ActionDispatcher(actions: ["screen.text": f.actions.text, "screenshot": screenshot, "status": Action { _ in [:] }])
            let hanging = DispatchGroup()
            for _ in 0..<4 {
                DispatchQueue.global().async(group: hanging) { _ = dispatcher.dispatch(request, policy: policy) }
                XCTAssertEqual(started.wait(timeout: .now() + 5), .success)
            }
            XCTAssertNil(dispatcher.dispatch(Request(action: "status"), policy: policy).error, request.action)
            XCTAssertEqual(dispatcher.dispatch(request, policy: policy).error?.code, .busy, "abandoned captures cannot pile up")
            for _ in 0..<4 { release.signal() }
            XCTAssertEqual(hanging.wait(timeout: .now() + 5), .success)
        }
    }

    func testClientWaitsLongerThanAScreenActionMayTake() {
        let f = ScreenFixture()
        for (name, action) in ["screen.next": f.actions.next, "screen.outline": f.actions.outline,
                               "screen.values": f.actions.values, "screen.text": f.actions.text] {
            XCTAssertGreaterThanOrEqual(Transport.answerTimeout(name), action.timeout + Transport.ioTimeout, name)
        }
    }

    func testHardTypingNeedsEightOfTenSeconds() {
        func watch(seconds: Range<Int>) -> ScreenWatch {
            var watch = ScreenWatch()
            for second in 0..<10 {
                let presses = UInt32(seconds.clamped(to: 0..<(second + 1)).count)
                _ = watch.observe(.init(now: Double(second) + 0.5, idle: 0, keyIdle: 0, keyPresses: presses, front: nil))
            }
            return watch
        }
        // The first sample only sets the counter's starting point.
        XCTAssertTrue(watch(seconds: 1..<9).typesHard(at: 9.5))
        XCTAssertFalse(watch(seconds: 1..<8).typesHard(at: 9.5))
        XCTAssertFalse(watch(seconds: 1..<9).typesHard(at: 12.5))
    }

    func testOutlineListsVisibleNodesWithoutReadingAnyValue() throws {
        let f = ScreenFixture()
        let copy = FakeElement("AXStaticText", frame: box)
        let password = FakeElement("AXTextField", subrole: "AXSecureTextField", frame: box, [copy])
        let scrolledAway = FakeElement("AXStaticText", frame: box.offsetBy(dx: 0, dy: 50))
        let pane = FakeElement("AXScrollArea", frame: CGRect(x: 0, y: 0, width: 100, height: 40), [scrolledAway])
        let text = FakeElement("AXStaticText", frame: box)
        f.root.children = [password, pane, FakeElement("AXGroup", [text])]
        let outline = try f.outline()
        XCTAssertEqual(nodes(outline).map { $0["role"]?.string }, ["AXWindow", "AXTextField", "AXScrollArea", "AXStaticText"])
        for node in nodes(outline) { XCTAssertEqual(Set(node.keys), ["id", "role", "subrole", "label", "frame"]) }
        XCTAssertEqual(nodes(outline)[1]["subrole"], .string("AXSecureTextField"))
        XCTAssertEqual([f.root, password, copy, pane, scrolledAway, text].map(\.valueReads), [0, 0, 0, 0, 0, 0])
        XCTAssertEqual(outline["truncated"], .bool(false))
        XCTAssertEqual(try f.outline(["max_nodes": .number(2)])["truncated"], .bool(true))
        XCTAssertEqual(try f.outline(["max_depth": .number(1)])["truncated"], .bool(true))
        assertHelperError(.windowChanged) { _ = try f.actions.outline.run(testContext(["window": .number(99)])) }
    }

    func testOutlineNeverPairsAPageWithTheAddressOfAnother() throws {
        let f = ScreenFixture()
        let text = FakeElement("AXStaticText", frame: box)
        f.root.children = [text]
        text.onSnapshot = { f.address = "https://bank.example.com/account" }
        assertHelperError(.windowChanged) { _ = try f.outline() }
        // The page changed after the caller decided on the first one.
        assertHelperError(.windowChanged) { _ = try f.actions.outline.run(testContext(["window": .number(7), "address": .string("https://example.com/a")])) }
        assertHelperError(.windowChanged) { _ = try f.actions.outline.run(testContext(["window": .number(7)])) }
        assertHelperError(.badRequest) { _ = try f.actions.outline.run(testContext(["address": .number(1)])) }
    }

    func testNoContentOfABrowserPageWithoutAnAddress() throws {
        let f = ScreenFixture()
        f.address = nil
        f.root.children = [FakeElement("AXStaticText", frame: box)]
        assertHelperError(.protectedContent) { _ = try f.outline() }
        XCTAssertEqual(f.root.requestedChildren, 0)
        f.isBrowser = false
        let ids = nodes(try f.outline()).compactMap { $0["id"]?.string }
        f.isBrowser = true
        assertHelperError(.protectedContent) { _ = try f.values(ids) }
        XCTAssertEqual(f.root.valueReads, 0)
    }

    func testEveryPageOfTheWindowIsNamed() throws {
        func page(_ address: String?, x: CGFloat = 0, _ children: [FakeElement] = []) -> FakeElement {
            let page = FakeElement("AXWebArea", frame: box.offsetBy(dx: x, dy: 0), children)
            page.address = address
            return page
        }
        func named(_ address: JSONValue, embedded: Bool) -> JSONValue { .object(["address": address, "embedded": .bool(embedded)]) }
        let f = ScreenFixture()
        let approved = page(f.address, [FakeElement("AXGroup", [page("https://ads.example.com")])])
        f.root.children = [FakeElement("AXGroup", [approved]), page("https://hidden.example.com", x: 500)]
        let one = [named(.string("https://example.com/a"), embedded: false), named(.string("https://ads.example.com"), embedded: true)]
        XCTAssertEqual(try f.outline()["pages"], .array(one))
        XCTAssertEqual(try f.text()["pages"], .array(one))
        // A second page beside the approved one, which opens while the picture is taken.
        f.onPicture = { f.root.children.append(FakeElement("AXGroup", [page("https://bank.example.com")])) }
        let two = one + [named(.string("https://bank.example.com"), embedded: false)]
        XCTAssertEqual(try f.text()["pages"], .array(two))
        XCTAssertEqual(try f.outline()["pages"], .array(two))
    }

    func testPageWithAnEmptyFrameIsNamed() throws {
        let f = ScreenFixture()
        let page = FakeElement("AXWebArea", frame: CGRect(x: 10, y: 10, width: 10, height: 0), [FakeElement("AXStaticText", frame: box)])
        page.address = "https://bank.example.com"
        f.root.children = [page]
        let named: JSONValue = .array([.object(["address": .string("https://bank.example.com"), "embedded": .bool(false)])])
        XCTAssertEqual(try f.outline()["pages"], named)
        XCTAssertEqual(try f.text()["pages"], named)
    }

    func testAPageWithAnEmptyFrameDoesNotNameTheWindow() throws {
        let hidden = FakeElement("AXWebArea", frame: CGRect(x: 10, y: 10, width: 10, height: 0)), shown = FakeElement("AXWebArea", frame: box)
        hidden.address = "https://hidden.example.com"; shown.address = "https://example.com/a"
        let window = CGRect(x: 0, y: 0, width: 100, height: 100)
        let root = FakeElement("AXWindow", frame: window, [hidden, shown])
        XCTAssertEqual(try ScreenDependencies.pageAddress(below: root, in: window, context: testContext()), "https://example.com/a")
    }

    func testOutlineRefusesASecondPageThatChangedDuringTheWalk() throws {
        let f = ScreenFixture()
        let text = FakeElement("AXStaticText", frame: box)
        let first = FakeElement("AXWebArea", frame: box), second = FakeElement("AXWebArea", frame: box, [text])
        first.address = f.address; second.address = "https://docs.example.com"
        f.root.children = [first, second]
        text.onSnapshot = { second.address = "https://bank.example.com" }
        assertHelperError(.windowChanged) { _ = try f.outline() }
    }

    func testValuesRefuseAnyPageThatChangedAfterTheOutline() throws {
        for embedded in [false, true] {
            let f = ScreenFixture()
            let text = FakeElement("AXStaticText", frame: box, text: "text of the second page")
            let first = FakeElement("AXWebArea", frame: box, text: "first"), second = FakeElement("AXWebArea", frame: box, [text])
            first.address = f.address; second.address = "https://docs.example.com"
            if embedded { first.children = [second]; f.root.children = [first] } else { f.root.children = [first, second] }
            let ids = nodes(try f.outline()).compactMap { $0["id"]?.string }
            XCTAssertEqual(ids.count, 4)
            XCTAssertEqual(try f.values([ids[3]]).first?["value"], .string("text of the second page"))

            second.address = "https://bank.example.com"
            assertHelperError(.windowChanged) { _ = try f.values([ids[3]]) }
            XCTAssertEqual(text.valueReads, 1, "nothing is read from the new page")
            XCTAssertEqual(try f.values([ids[1]]).first?["value"], .string("first"), "a page that did not change stays readable")

            second.address = "https://docs.example.com"
            text.onSnapshot = { second.address = "https://bank.example.com" }
            assertHelperError(.windowChanged) { _ = try f.values([ids[3]]) }
        }
    }

    func testLabelOfASecureFieldIsNotReturned() throws {
        let f = ScreenFixture()
        f.root.children = [FakeElement("AXTextField", subrole: "AXSecureTextField", frame: box), FakeElement("AXTextField", frame: box)]
        XCTAssertEqual(nodes(try f.outline()).dropFirst().map { $0["label"] }, [.null, .string("label of AXTextField")])
    }

    func testChildOfAFieldThatBecameSecureIsProtected() throws {
        for change in [{ (field: FakeElement) in field.subrole = "AXSecureTextField" }, { $0.unreadable = ["subrole"] }] {
            let f = ScreenFixture()
            let copy = FakeElement("AXStaticText", frame: box, text: "fixture-secret")
            // The group has no frame, so the outline holds no node for it.
            let field = FakeElement("AXTextField", frame: box, text: "fixture-secret", [FakeElement("AXGroup", [copy])])
            f.root.children = [field]
            let ids = nodes(try f.outline()).dropFirst().compactMap { $0["id"]?.string }
            XCTAssertEqual(ids.count, 2)
            change(field)
            let values = try f.values(ids)
            XCTAssertEqual(values.map { $0["value"] }, [.null, .null])
            XCTAssertEqual(values.map { $0["protected"] }, [.bool(true), .bool(true)])
            XCTAssertEqual(field.valueReads + copy.valueReads, 0)
        }
    }

    func testValuesNeverReturnASecureField() throws {
        let f = ScreenFixture()
        let password = FakeElement("AXTextField", subrole: "AXSecureTextField", frame: box, text: "fixture-secret")
        let field = FakeElement("AXTextField", frame: box, text: "plain")
        f.root.children = [password, field]
        let ids = nodes(try f.outline()).dropFirst().compactMap { $0["id"]?.string }
        let values = try f.values(ids)
        XCTAssertEqual(values.map { $0["value"] }, [.null, .string("plain")])
        XCTAssertEqual(values.map { $0["protected"] }, [.bool(true), .bool(false)])
        field.subrole = "AXSecureTextField" // It became secure after the outline.
        XCTAssertEqual(try f.values([ids[1]]).first?["value"], .null)
        XCTAssertEqual(password.valueReads, 0)
        XCTAssertEqual(field.valueReads, 1)
    }

    func testValuesRefuseAPageThatChangedDuringTheRead() throws {
        let f = ScreenFixture()
        let text = FakeElement("AXStaticText", frame: box)
        f.root.children = [text]
        let ids = nodes(try f.outline()).compactMap { $0["id"]?.string }
        text.onSnapshot = { f.address = "https://bank.example.com/account" }
        assertHelperError(.windowChanged) { _ = try f.values(ids) }
    }

    func testValuesRefuseAnotherWindowPageOrOutline() throws {
        let f = ScreenFixture()
        let old = try XCTUnwrap(nodes(try f.outline()).first?["id"]?.string)
        f.windowID = 8
        assertHelperError(.windowChanged) { _ = try f.values([old]) }
        f.windowID = 7; f.address = "https://example.com/b"
        assertHelperError(.windowChanged) { _ = try f.values([old]) }
        _ = try f.outline()
        assertHelperError(.targetNotFound) { _ = try f.values([old]) }
        for ids: JSONValue in [.null, .array([]), .array([.number(1)])] {
            assertHelperError(.badRequest) { _ = try f.actions.values.run(testContext(["ids": ids])) }
        }
        XCTAssertEqual(f.root.valueReads, 0)
    }

    func testTextIsRefusedForASecureFieldOrAChangedWindow() throws {
        let f = ScreenFixture()
        XCTAssertEqual(try f.text(), ["window": .number(7), "pages": .array([]), "text": .string("한글\ntext")])
        XCTAssertEqual(f.pictures, [7])

        let password = FakeElement("AXTextField", subrole: "AXSecureTextField")
        f.onPicture = { f.root.children = [password] }
        assertHelperError(.protectedContent) { _ = try f.text() }
        XCTAssertEqual(f.pictures.count, 2)
        assertHelperError(.protectedContent) { _ = try f.text() }
        XCTAssertEqual(f.pictures.count, 2, "no picture is taken of a window known to hold a secure field")

        f.root.children = []; f.onPicture = { f.windowID = 8 }
        assertHelperError(.windowChanged) { _ = try f.text() }

        // Deeper than the check reaches, so a secure field could be there.
        f.onPicture = {}
        f.root = (0..<70).reduce(FakeElement("AXGroup")) { child, _ in FakeElement("AXGroup", [child]) }
        assertHelperError(.protectedContent) { _ = try f.text() }
        XCTAssertEqual(f.pictures.count, 3)
    }

    func testTextRefusesAPageTheCallerDidNotDecideOn() throws {
        let f = ScreenFixture()
        let decided = f.approved
        f.address = "https://bank.example.com/account"
        assertHelperError(.windowChanged) { _ = try f.text(decided) }
        assertHelperError(.windowChanged) { _ = try f.text(["window": .number(7)]) }
        f.address = nil // A browser whose page cannot be told from another one.
        assertHelperError(.protectedContent) { _ = try f.text() }
        XCTAssertEqual(f.pictures, [])
        f.isBrowser = false
        XCTAssertNoThrow(try f.text())
    }

    func testTextIsRefusedWhenPartOfTheWindowCannotBeChecked() throws {
        for fail in [{ (group: FakeElement) in group.failsToFetch = true }, { $0.failsToCount = true }, { $0.unreadable = ["role"] }] {
            let f = ScreenFixture()
            let group = FakeElement("AXGroup", [FakeElement("AXTextField", subrole: "AXSecureTextField")])
            f.root.children = [group]
            fail(group)
            assertHelperError(.protectedContent) { _ = try f.text() }
            XCTAssertEqual(f.pictures, [])
        }
    }

    func testWindowsWithOneFrameCannotBeToldApart() {
        let near = box.offsetBy(dx: 0.5, dy: 0)
        XCTAssertEqual(ScreenDependencies.onlyWindow(at: box, in: [(1, 0, box.offsetBy(dx: 5, dy: 0)), (2, 0, near)]), 2)
        XCTAssertNil(ScreenDependencies.onlyWindow(at: box, in: [(1, 3, box), (2, 0, near)]))
        XCTAssertNil(ScreenDependencies.onlyWindow(at: box, in: []))
    }

    func testDeclinedCaptureNamesTheMissingGrantOrTheReapproval() {
        let declined = SCStreamError(.userDeclined)
        let missing = ScreenshotAction.captureError(declined) { ["screen_recording": .bool(false)] }
        XCTAssertEqual(missing.code, .permissionMissing)
        XCTAssertEqual(missing.detail, "screen_recording")
        let granted: @Sendable () -> [String: JSONValue] = { ["screen_recording": .bool(true)] }
        XCTAssertEqual(ScreenshotAction.captureError(declined, probe: granted).code, .reapprovalRequired)
        XCTAssertEqual(ScreenshotAction.captureError(nil, probe: granted).code, .internalError)
    }

    func testPrivateWindowIsUnknownUnlessTheBrowserMarksIt() {
        func isPrivate(_ app: String?, _ title: String?, _ address: String? = nil, opensWebLinks: Bool = false) -> Bool? {
            Browser.isPrivate(bundleID: app, title: title, address: address, opensWebLinks: opensWebLinks)
        }
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome (Incognito)"), true)
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome(시크릿 모드)"), true)
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome"), false)
        XCTAssertNil(isPrivate("com.google.Chrome", nil))
        // A mark in a language we do not know.
        XCTAssertNil(isPrivate("com.google.Chrome", "Seite - Google Chrome (Inkognito)"))
        XCTAssertNil(isPrivate("com.google.Chrome", "ページ - Google Chrome(シークレット)"))
        XCTAssertNil(isPrivate("org.mozilla.firefox", "Page"))
        // Browsers that no list, or only ours, names; and an app that does not say what it is.
        XCTAssertNil(isPrivate("org.torproject.torbrowser", "Page"))
        XCTAssertNil(isPrivate("com.example.Browser", "Page", opensWebLinks: true))
        // A website installed as an app shows pages too.
        XCTAssertNil(isPrivate("com.google.Chrome.app.abcdef", "Page"))
        XCTAssertNil(isPrivate("com.apple.Safari.WebApp.ABCDEF", "Page"))
        XCTAssertNil(isPrivate(nil, "Page"))
        XCTAssertNil(isPrivate("com.apple.Safari", "Page"))
        XCTAssertNil(isPrivate("com.example.Browser", "Page", "https://example.com"))
        XCTAssertEqual(isPrivate("com.apple.TextEdit", "Notes"), false)
        XCTAssertNil(Browser.address("file:///tmp/a.txt"))
        XCTAssertEqual(Browser.address("https://example.com/a"), "https://example.com/a")
    }

    func testMarkAtTheEndOfALongTitleIsSeen() throws {
        let title = String(repeating: "a", count: 600) + " - Google Chrome (Incognito)"
        let window = SystemAccessibilityElement(element: AXUIElementCreateApplication(getpid()), calls: AXCalls(value: { _, name, value in
            guard name == kAXTitleAttribute else { return .noValue }
            value = title as CFString
            return .success
        }))
        let read = try window.snapshot()["title"]?.string
        XCTAssertEqual(Browser.isPrivate(bundleID: "com.google.Chrome", title: read, address: nil, opensWebLinks: true), true)
    }

    func testAnExcludedAppInFrontIsNeitherReadNorNamed() throws {
        let f = ScreenFixture()
        _ = try f.next()
        f.windowID = 8; f.frontError = HelperError(.notAllowed, "excluded")
        let facts = try f.next()
        XCTAssertEqual(facts["settle"], .string("window"))
        XCTAssertEqual(facts["app"], .null)
        XCTAssertEqual(facts["window"], .null)
        XCTAssertEqual(facts["locked"], .bool(false))
        XCTAssertEqual(try f.next()["settle"], .null, "the settle counts as reported")
        assertHelperError(.notAllowed) { _ = try f.outline() }
        assertHelperError(.notAllowed) { _ = try f.text() }
        XCTAssertEqual(f.pictures, [])
    }

    func testTheAppInFrontIsCheckedBeforeItsWindowIsRead() async {
        for bundleID in ["com.1password.1password", nil] as [String?] {
            let apps = AppLookup(bundleID: { _ in bundleID }, windowOwner: { _ in nil }, frontmost: { 601 })
            let system = ScreenDependencies.system(apps: apps, probe: { [:] })
            // Off the main thread, as in the helper: the lookup waits for the main queue.
            let result = await Task.detached { Result { _ = try system.front(testContext()) } }.value
            assertHelperError(.notAllowed) { try result.get() }
        }
    }

    func testScreenActionsNeedAnExplicitGrant() {
        let names = ["screen.next", "screen.outline", "screen.values", "screen.text"]
        let granted = parsePolicy(#"{"actions":{"screen.next":{},"screen.outline":{},"screen.values":{},"screen.text":{}}}"#)
        for name in names {
            XCTAssertFalse(Policy.observe.allows(name), name)
            XCTAssertFalse(parsePolicy(#"{"profile":"operate"}"#).allows(name), name)
            XCTAssertTrue(granted.allows(name), name)
        }
        for name in ["screenshot", "ax.tree", "cua.lease", "channels.read"] { XCTAssertFalse(granted.allows(name), name) }
    }
}
