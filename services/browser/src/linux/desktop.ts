// The Linux shared desktop of one run: Xvfb, a window manager, a D-Bus session bus with AT-SPI2, and XTEST input.
import type { LaunchDesktop } from "../desktop.ts";

/** Launches desktops whose apps are the executables in `appsDir`, each named by its file name. */
export function linuxDesktop(appsDir: string): LaunchDesktop {
  return async () => {
    throw new Error(`the Linux desktop is not built yet (${appsDir})`);
  };
}
