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
