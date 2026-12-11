import { address, getAddressEncoder } from "@solana/kit";
import { describe, expect, it } from "vitest";

import { ADDRESS_TAKEN, crankPda, crankSeed, KIT_ERRORS, newNonce, withFreshNonce } from "../src/index.js";

describe("nonces", () => {
  it("are 8 random bytes, never all zeros", () => {
    const seen = new Set(Array.from({ length: 50 }, () => Buffer.from(newNonce()).toString("hex")));
    expect(seen.size).toBe(50);
    for (const nonce of seen) expect(nonce).toMatch(/^[0-9a-f]{16}$/);
    expect(seen.has("0000000000000000")).toBe(false);
    expect(KIT_ERRORS[ADDRESS_TAKEN].name).toBe("AddressTaken");
  });

  it("go in the last 8 bytes of a crank seed, and give the crank Rust derives", async () => {
    const base = new TextEncoder().encode("sealed-tick-00000000000000000000");
    const seed = crankSeed(base, Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8));
    expect(new TextDecoder().decode(seed.subarray(0, 24))).toBe("sealed-tick-000000000000");
    expect(Array.from(seed.subarray(24))).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    expect(new TextDecoder().decode(base)).toBe("sealed-tick-00000000000000000000");
    // rollup-kit's `per::crank` test: the same sponsor ([7; 32]) and seed.
    const crank = await crankPda(address("US517G5965aydkZ46HS38QLi7UQiSojurfbQfKCELFx"), seed);
    expect(Array.from(getAddressEncoder().encode(crank))).toEqual([
      38, 210, 140, 247, 138, 236, 229, 85, 217, 237, 171, 71, 102, 244, 187, 83, 233, 181, 59, 102, 20, 157, 91, 75, 238, 210, 163, 45, 153, 246, 8, 213,
    ]);
    expect(() => crankSeed(base.subarray(1), seed.subarray(24))).toThrow(RangeError);
    expect(() => crankSeed(base, seed.subarray(25))).toThrow(RangeError);
  });

  it("are tried afresh while the address is taken, and never reused", async () => {
    const used: string[] = [];
    const taken = { err: { InstructionError: [0, { Custom: BigInt(ADDRESS_TAKEN) }] } };
    const result = await withFreshNonce(async (nonce) => {
      used.push(Buffer.from(nonce).toString("hex"));
      if (used.length < 3) throw taken;
      return "made";
    });
    expect(result).toBe("made");
    expect(new Set(used).size).toBe(3);

    // Three times taken: the last refusal is thrown. Any other failure at once.
    let calls = 0;
    await expect(withFreshNonce(async () => (calls++, Promise.reject(taken)))).rejects.toBe(taken);
    expect(calls).toBe(3);
    calls = 0;
    const other = new Error('failed: {"InstructionError":[0,{"Custom":27393}]}');
    await expect(withFreshNonce(async () => (calls++, Promise.reject(other)), 5)).rejects.toBe(other);
    expect(calls).toBe(1);
  });
});
