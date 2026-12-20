import type { DeskFile } from "../../../client/src/data/source";

const pdf = "이사 체크리스트.pdf", plan = "짐 배치도.png", route = "이사 경로.png", notes = "이사 메모.md", gone = "이삿짐 사진.png", estimate = "견적 비교.md";
export const RUN_ARTIFACTS = [pdf, plan, route, notes, gone, estimate];

async function drawing(floorPlan: boolean): Promise<Blob> {
  const canvas = document.createElement("canvas");
  canvas.width = 1600; canvas.height = 900;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("No drawing context");
  ctx.fillStyle = "#edf3f7";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.lineWidth = 14; ctx.strokeStyle = "#286481";
  ["#f3c36c", "#94d8d1", "#b2c9eb", "#ecafa1"].forEach((fill, i) => {
    const x = 245 + i * 370, y = i % 2 ? 290 : 610;
    ctx.fillStyle = fill;
    if (floorPlan) {
      ctx.fillRect(x - 170, 165, 340, 570);
      ctx.strokeRect(x - 170, 165, 340, 570);
    } else {
      if (i) { ctx.beginPath(); ctx.moveTo(x - 370, 900 - y); ctx.lineTo(x, y); ctx.stroke(); }
      ctx.beginPath(); ctx.arc(x, y, 52, 0, 2 * Math.PI); ctx.fill(); ctx.stroke();
    }
  });
  return new Promise((resolve, reject) => canvas.toBlob((image) => image ? resolve(image) : reject(new Error("No image"))));
}

export async function runFixture(name: string, makePdf: (line: string) => string): Promise<DeskFile> {
  let blob: Blob;
  switch (name) {
    case pdf: blob = new Blob([makePdf("Moving checklist: boxes, utilities and keys")], { type: "application/pdf" }); break;
    case notes: blob = new Blob(["# 이사 메모\n\n| 할 일 | 날짜 |\n| --- | --- |\n| 전입 신고 | 이사 당일 |\n| 인터넷 이전 | 이사 3일 전 |\n"]); break;
    case plan: case route: blob = await drawing(name === plan); break;
    case estimate: return { ok: true, kind: "large", size: 2048, url: "/app/unavailable-for-preview.md" };
    case gone: return { ok: false, status: 404 };
    default: return { ok: true, kind: "large", size: 245760, url: null };
  }
  return { ok: true, kind: "bytes", size: blob.size, blob };
}
