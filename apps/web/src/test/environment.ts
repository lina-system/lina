import { registerHooks } from "node:module";
import { builtinEnvironments, type Environment } from "vitest/runtime";

const { jsdom } = builtinEnvironments;

/**
 * Vitest's jsdom environment without an image backend. jsdom 31 loads images as soon as it finds @napi-rs/canvas, which
 * pdfjs-dist installs for its own use in Node; it then parses each `src` on assignment, about ten seconds for the data URL
 * of a 9 MiB picture (lina#1997). No unit test decodes an image: Playwright checks pictures in real browsers.
 */
export default {
  ...jsdom,
  async setup(global, options) {
    const hooks = registerHooks({
      resolve(specifier, context, next) {
        if (specifier === "@napi-rs/canvas") throw new Error("the unit tests run jsdom without an image backend");
        return next(specifier, context);
      },
    });
    try {
      return await jsdom.setup(global, options);
    } finally {
      hooks.deregister();
    }
  },
} satisfies Environment;
