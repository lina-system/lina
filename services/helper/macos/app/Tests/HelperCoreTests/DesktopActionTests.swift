import XCTest
@testable import HelperCore

final class DesktopActionTests: XCTestCase {
    func testNewActionsAreRegisteredAndPolicyGated() {
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), probe: { [:] })
        let dispatcher = ActionDispatcher(actions: actions)
        for name in ["screenshot", "ax.tree", "cua.status", "cua.restart", "cua.lease", "cua.release"] {
            XCTAssertNotNil(actions[name], name)
            XCTAssertEqual(dispatcher.dispatch(Request(action: name), policy: .restricted).error?.code, .notAllowed, name)
        }
    }

    func testGrantIsCheckedBeforeArguments() {
        let actions = SystemActions.registry(home: NSTemporaryDirectory(), probe: { [:] })
        for (name, grant) in [("screenshot", "screen_recording"), ("ax.tree", "accessibility")] {
            let policy = Policy.parse(try! JSONEncoder().encode(["actions": [name: [String: String]()]]), owner: 0, mode: 0o644)
            let response = ActionDispatcher(actions: actions).dispatch(Request(action: name, args: ["unknown": .bool(true)]), policy: policy)
            XCTAssertEqual(response.error?.code, .permissionMissing, name)
            XCTAssertEqual(response.error?.detail, grant, name)
        }
    }
    func testExcludedListCoversIdsBelowAnEntryOnly() {
        for id in ["com.1password.browser-helper", "com.apple.Passwords", "com.apple.SecurityAgent", "system.lina.proto"] {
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
        for name in ["screenshot", "ax.tree", "cua.status", "cua.restart", "cua.lease", "cua.release"] {
            let context = testContext(["unknown": .null], timeout: 1)
            assertHelperError(.badRequest) { _ = try XCTUnwrap(actions[name]).run(context) }
        }
    }

}
