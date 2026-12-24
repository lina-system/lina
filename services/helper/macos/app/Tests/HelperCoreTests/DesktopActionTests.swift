import XCTest
@testable import HelperCore

final class DesktopActionTests: XCTestCase {
    func testNewActionsAreRegisteredAndPolicyGated() {
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), probe: { [:] })
        let dispatcher = ActionDispatcher(actions: actions)
        for name in ["screenshot", "ax.tree", "cua.status", "cua.restart", "cua.lease", "cua.release",
                     "screen.next", "screen.outline", "screen.values", "screen.text"] {
            XCTAssertNotNil(actions[name], name)
            XCTAssertEqual(dispatcher.dispatch(Request(action: name), policy: .restricted).error?.code, .notAllowed, name)
        }
    }

    func testGrantIsCheckedBeforeArguments() {
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), probe: { [:] })
        for (name, grant) in [("screenshot", "screen_recording"), ("ax.tree", "accessibility"), ("screen.next", "accessibility"),
                              ("screen.outline", "accessibility"), ("screen.values", "accessibility"), ("screen.text", "screen_recording")] {
            let policy = Policy.parse(try! JSONEncoder().encode(["actions": [name: [String: String]()]]), owner: 0, mode: 0o644)
            let response = ActionDispatcher(actions: actions).dispatch(Request(action: name, args: ["unknown": .bool(true)]), policy: policy)
            XCTAssertEqual(response.error?.code, .permissionMissing, name)
            XCTAssertEqual(response.error?.detail, grant, name)
        }
    }
    func testScreenshotAndTreeRefuseExcludedAndUnresolvedApps() throws {
        let apps = AppLookup(bundleID: { $0 == 600 ? "app.lina-os.helper" : nil }, windowOwner: { $0 == 60 ? 600 : nil })
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), apps: apps, probe: {
            ["accessibility": .bool(true), "screen_recording": .bool(true)]
        })
        for (name, args, code) in [("screenshot", ["window": .number(60)], ErrorCode.notAllowed),
                                   ("screenshot", ["window": .number(61)], .targetNotFound),
                                   ("ax.tree", ["app": .string("com.apple.keychainaccess")], .notAllowed),
                                   ("ax.tree", ["app": .string("app.lina-os.helper")], .notAllowed)] as [(String, [String: JSONValue], ErrorCode)] {
            assertHelperError(code) { _ = try XCTUnwrap(actions[name]).run(testContext(args)) }
        }
    }

    func testTreeRefusesAnExcludedFrontmostApp() async throws {
        let apps = AppLookup(bundleID: { $0 == 600 ? "app.lina-os.helper" : nil }, windowOwner: { _ in nil }, frontmost: { 600 })
        let tree = try XCTUnwrap(SystemActions.registry(home: NSTemporaryDirectory(), apps: apps, probe: {
            ["accessibility": .bool(true)]
        })["ax.tree"])
        // Off the main thread, as in the helper: the action waits for a lookup on the main queue.
        let result = await Task.detached { Result { try tree.run(testContext(["app": .string("frontmost")])) } }.value
        assertHelperError(.notAllowed) { _ = try result.get() }
    }

    func testExcludedListCoversIdsBelowAnEntryOnly() {
        for id in ["com.1password.browser-helper", "com.apple.Passwords", "com.apple.SecurityAgent", "system.lina.proto", "app.lina-os.helper"] {
            XCTAssertTrue(ExcludedApps.contains(id), id)
        }
        for id in ["com.apple.Safari", "com.apple.settingsimposter", "com.example.com.1password"] {
            XCTAssertFalse(ExcludedApps.contains(id), id)
        }
    }

    func testUnknownKeysRejectedByEveryHandlerWithoutCallingOS() throws {
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), probe: {
            ["accessibility": .bool(true), "screen_recording": .bool(true)]
        })
        for name in ["screenshot", "ax.tree", "cua.status", "cua.restart", "cua.lease", "cua.release",
                     "screen.next", "screen.outline", "screen.values", "screen.text"] {
            let context = testContext(["unknown": .null], timeout: 1)
            assertHelperError(.badRequest) { _ = try XCTUnwrap(actions[name]).run(context) }
        }
    }

}
