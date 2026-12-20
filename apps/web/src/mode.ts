import { stampManifest } from "../../scripts/stamp-manifest.ts";

export const WORK_ONLY: boolean = typeof __LINA_WORK_ONLY__ !== "undefined" && __LINA_WORK_ONLY__;

export const APP_NAME = WORK_ONLY ? "LINA 작업" : "LINA";

export { stampManifest };
