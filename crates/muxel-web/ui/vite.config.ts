import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import { licenses } from "./licenses.ts";

// The result is committed, so that building muxel never needs Node. CI builds it
// again and compares, which only works if nothing about the machine gets in.
export default defineConfig({
  plugins: [tailwindcss(), licenses()],
  oxc: { jsx: { importSource: "preact" } },
  build: {
    outDir: "../dist",
    emptyOutDir: true,
    // The browsers of about two years ago, which is what Tailwind needs too.
    target: ["chrome120", "firefox121", "safari17"],
    // The page's own policy allows no inline scripts.
    modulePreload: { polyfill: false },
    assetsInlineLimit: 0,
    chunkSizeWarningLimit: 1500,
  },
});
