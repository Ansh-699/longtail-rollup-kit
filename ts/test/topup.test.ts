import { readFileSync } from "node:fs";
import { AccountRole, address, type AccountMeta } from "@solana/kit";
import { describe, expect, it } from "vitest";

import { EPHEMERAL_SPL_PROGRAM_ID, SYSTEM_PROGRAM_ID, topUp, topUpRentPoolPda, transferInstruction } from "../src/index.js";

// What @magicblock-labs/ephemeral-rollups-kit's lamportsDelegatedTransferIx
// builds for these inputs: the list feed-kit's Rust test compares with too.
const expected: string[] = JSON.parse(readFileSync(new URL("../../crates/feed-kit/src/topup_expected.txt", import.meta.url), "utf8").replace(/,\s*\]\s*$/, "]"));
const PAYER = address("7JuUhGGGcu2t2De6VQecNCqhWPwu8QzmztWXW9kYNKFz");
const DESTINATION = address("2QtGrh5xcTTndFTxUD7hEShSQdfAhyT8Z4nPGyTF9VSj");

const flat = (m: AccountMeta) =>
  `${m.address} ${m.role === AccountRole.READONLY_SIGNER || m.role === AccountRole.WRITABLE_SIGNER} ${m.role === AccountRole.WRITABLE || m.role === AccountRole.WRITABLE_SIGNER}`;

describe("topUp", () => {
  it("is MagicBlock's delegated lamports transfer, account for account", async () => {
    const salt = new Uint8Array(32).fill(7);
    const ix = await topUp(PAYER, DESTINATION, 500_000_000, salt);
    expect(expected).toHaveLength(11);
    expect((ix.accounts ?? []).map(flat)).toEqual(expected);
    expect(ix.programAddress).toBe(EPHEMERAL_SPL_PROGRAM_ID);
    const data = ix.data as Uint8Array;
    expect(data.length).toBe(41);
    expect(data[0]).toBe(20);
    expect(new DataView(data.buffer, data.byteOffset).getBigUint64(1, true)).toBe(500_000_000n);
    expect(Array.from(data.subarray(9))).toEqual(Array.from(salt));
    expect(ix.accounts?.[1].address).toBe(await topUpRentPoolPda());
  });

  it("uses a fresh one-shot account for every transfer unless given a salt", async () => {
    const [a, b] = [await topUp(PAYER, DESTINATION, 1n), await topUp(PAYER, DESTINATION, 1n)];
    expect(a.accounts?.[2].address).not.toBe(b.accounts?.[2].address);
    expect((a.data as Uint8Array).subarray(9)).not.toEqual((b.data as Uint8Array).subarray(9));
    // The payer, the pool and the destination do not depend on the salt.
    for (const index of [0, 1, 9, 10]) expect(a.accounts?.[index]).toEqual(b.accounts?.[index]);
    await expect(topUp(PAYER, DESTINATION, 1n, new Uint8Array(31))).rejects.toThrow("32 bytes");
    await expect(topUp(PAYER, DESTINATION, -1)).rejects.toThrow(RangeError);
  });

  it("funds the local rent pool with a plain transfer", () => {
    const ix = transferInstruction(PAYER, DESTINATION, 50_000_000);
    expect(ix.programAddress).toBe(SYSTEM_PROGRAM_ID);
    expect((ix.accounts ?? []).map(flat)).toEqual([`${PAYER} true true`, `${DESTINATION} false true`]);
    expect(Array.from(ix.data as Uint8Array)).toEqual([2, 0, 0, 0, 0x80, 0xf0, 0xfa, 0x02, 0, 0, 0, 0]);
  });
});
