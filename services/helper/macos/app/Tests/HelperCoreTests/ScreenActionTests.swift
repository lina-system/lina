import XCTest
import ScreenCaptureKit
@testable import HelperCore

private final class ScreenFixture: @unchecked Sendable {
    var now: TimeInterval = 1000
    var lastInput: TimeInterval = 0
    var locked = false
    var windowID: UInt32 = 7
    var address: String? = "https://example.com/a"
    var root = FakeElement("AXWindow", frame: CGRect(x: 0, y: 0, width: 100, height: 100))
    var frontReads = 0
    var pictures: [UInt32] = []
    var onSleep: (TimeInterval) -> Void = { _ in }
    var onPicture: () throws -> Void = {}
    private(set) var actions: ScreenActions!

    init() {
        actions = ScreenActions(probe: { ["accessibility": .bool(true), "screen_recording": .bool(true)] }, dependencies: ScreenDependencies(
            now: { [self] in now }, sleep: { [self] in now += $0; onSleep(now) },
            idle: { [self] in now - lastInput }, keyIdle: { [self] in now - lastInput }, keyPresses: { 0 },
            locked: { [self] in locked }, secureInput: { true },
            frontKey: { [self] _ in .init(pid: 1, window: windowID) },
            front: { [self] _ in
                frontReads += 1
                return (RunningApp(pid: 1, bundleID: "com.example.Test", name: "Test"),
                        ScreenWindow(id: windowID, title: "Title", address: address, isPrivate: nil,
                                     frame: CGRect(x: 0, y: 0, width: 100, height: 100), root: root))
            },
            recognize: { [self] id, _ in pictures.append(id); try onPicture(); return ["한글", "text"] }))
    }
    func next() throws -> [String: JSONValue] { try actions.next.run(testContext(timeout: 60)) }
    func outline(_ limits: [String: JSONValue] = [:]) throws -> [String: JSONValue] {
        try actions.outline.run(testContext(["window": .number(Double(windowID))], limits: limits))
    }
    func values(_ ids: [String]) throws -> [[String: JSONValue]] {
        guard case .array(let values) = try actions.values.run(testContext(["ids": .array(ids.map(JSONValue.string))]))["values"] else { return [] }
        return values.compactMap(\.object)
    }
    func text() throws -> [String: JSONValue] { try actions.text.run(testContext(["window": .number(Double(windowID))])) }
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
        XCTAssertEqual(try f.text(), ["window": .number(7), "text": .string("한글\ntext")])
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
        func isPrivate(_ app: String, _ title: String?, _ address: String? = nil) -> Bool? {
            Browser.isPrivate(bundleID: app, title: title, address: address)
        }
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome (Incognito)"), true)
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome(시크릿 모드)"), true)
        XCTAssertEqual(isPrivate("com.google.Chrome", "Page - Google Chrome"), false)
        XCTAssertNil(isPrivate("com.google.Chrome", nil))
        XCTAssertNil(isPrivate("com.apple.Safari", "Page"))
        XCTAssertNil(isPrivate("com.example.Browser", "Page", "https://example.com"))
        XCTAssertEqual(isPrivate("com.apple.TextEdit", "Notes"), false)
        XCTAssertNil(Browser.address("file:///tmp/a.txt"))
        XCTAssertEqual(Browser.address("https://example.com/a"), "https://example.com/a")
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
