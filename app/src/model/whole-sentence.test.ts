import { expect, test } from "vitest";
import { withoutRefs } from "./fold";
import { wholeTitle } from "./index";

test("a bracket that holds Korean words beside a ref is kept, so the whole title is refused (lina-app#233 review)", () => {
  expect(wholeTitle("가상 화면 정리 (가짜를 a1b2c3d로)")).toBeNull();
  expect(wholeTitle("가상 화면 정리 (a1b2c3d)")).toBe("가상 화면 정리");
  expect(wholeTitle("가상 화면 정리 (lina#12·#13)")).toBe("가상 화면 정리");
});

test("a number with its unit is no hash in a whole title, a bare run of digits still is (lina-app#233 review)", () => {
  expect(wholeTitle("가짜 가격은 12345678원으로 정했다.")).toBe("가짜 가격은 12345678원으로 정했다.");
  expect(withoutRefs("가짜 가격은 12345678원으로 정했다.")).toBe("가짜 가격은 12345678원으로 정했다.");
  expect(withoutRefs("가짜 매출은 1234567,890원이다.")).toBe("가짜 매출은 1234567,890원이다.");
  expect(wholeTitle("가짜 판은 아직 4815162342 그대로다.")).toBeNull();
  expect(withoutRefs("가짜 빌드 4815162342 올리기")).toBe("가짜 빌드 올리기");
});
