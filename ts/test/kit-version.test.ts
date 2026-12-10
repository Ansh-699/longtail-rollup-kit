import * as solanaKit from "@solana/kit";
import { expect, it } from "vitest";

// 8.x removed createEmptyClient, so this shows which @solana/kit the suite
// ran against (SOLANA_KIT=5 selects 5.5.1).
it(`runs against @solana/kit ${process.env.SOLANA_KIT === "5" ? "5.5.1" : "8.6.0"}`, () => {
  expect("createEmptyClient" in solanaKit).toBe(process.env.SOLANA_KIT === "5");
});
