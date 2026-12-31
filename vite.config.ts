import { configDefaults, defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed dev port and ignores the Rust sources for reloads.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
  // Alpha League belongs to upstream's `pd2r` product, which this fork doesn't offer. The file stays as upstream has it.
  test: { exclude: [...configDefaults.exclude, "src/product/alpha.ui.test.tsx"] },
});
