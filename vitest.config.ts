// `SOLANA_KIT=5 vitest run` runs every test against @solana/kit 5.5.1
// (installed as @solana/kit-5) instead of 8.6.0: the package supports both.
import { defineConfig } from "vitest/config";

export default defineConfig({
  resolve: { alias: process.env.SOLANA_KIT === "5" ? { "@solana/kit": "@solana/kit-5" } : {} },
});
