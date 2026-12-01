import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { StorybookConfig } from "@storybook/html-vite";

const here = dirname(fileURLToPath(import.meta.url));

const config: StorybookConfig = {
  stories: ["../stories/**/*.stories.@(js|mjs)"],
  addons: ["@storybook/addon-a11y", "@storybook/addon-themes"],
  framework: { name: "@storybook/html-vite", options: {} },
  core: {
    disableTelemetry: true,
  },
  // Served at "assets/..." (no leading slash): cake's own assets/ directory, the same files
  // crates/cake/src/ui.rs embeds with include_bytes! — one source for the mark and status marks,
  // not a copy. Fragments (design/parts/*.html) are written by `cake ui parts`; the story
  // generator (scripts/generate-stories.mjs) rewrites their absolute "/assets/..." src to a
  // relative "./assets/..." before embedding, so the build works mounted at any base path
  // (https://design.tail556f5b.ts.net/cake/).
  staticDirs: [{ from: join(here, "../../../assets"), to: "assets" }],
  viteFinal: async (cfg) => ({
    ...cfg,
    // relative asset URLs: the build is served from /cake/, not the domain root.
    base: "./",
  }),
};

export default config;
