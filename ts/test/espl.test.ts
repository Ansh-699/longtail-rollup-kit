import { AccountRole, address, getAddressEncoder, type AccountMeta, type Instruction } from "@solana/kit";
import { describe, expect, it } from "vitest";

import * as kit from "../src/index.js";

// The layouts the ephemeral token program in ephemeral-validator 2.0.3
// accepted on the local private rollup (scripts/spike-espl.mjs), which are
// also the accounts and bytes `rollup_kit::per::spl` makes by CPI
// (examples/sealed/tests/runtime.rs pins the same lists).
const OWNER = address("7JuUhGGGcu2t2De6VQecNCqhWPwu8QzmztWXW9kYNKFz");
const PAYER = address("2QtGrh5xcTTndFTxUD7hEShSQdfAhyT8Z4nPGyTF9VSj");
const MINT = address("5WcE8o73vmsSZXeeWTLm3ty3fAJKCnBWRF6VuKUme5nu");
const VALIDATOR = address("mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev");

const flags = (m: AccountMeta) => [m.address, m.role === AccountRole.READONLY_SIGNER || m.role === AccountRole.WRITABLE_SIGNER, m.role === AccountRole.WRITABLE || m.role === AccountRole.WRITABLE_SIGNER];
const plain = (ix: Instruction) => ({ program: ix.programAddress, data: Array.from(ix.data ?? []), accounts: (ix.accounts ?? []).map(flags) });

describe("ephemeral token accounts", () => {
  it("derives the eata and the vault under the token program", async () => {
    expect(await kit.eataPda(OWNER, MINT)).toBe(await kit.pda(kit.EPHEMERAL_SPL_PROGRAM_ID, [kit.addressBytes(OWNER), kit.addressBytes(MINT)]));
    const vault = await kit.globalVaultPda(MINT);
    expect(await kit.globalVaultTokenPda(MINT)).toBe(await kit.ataPda(vault, MINT));
  });

  it("delegates with the payer writable and the validator in the data", async () => {
    const eata = await kit.eataPda(OWNER, MINT);
    const { buffer, record, metadata } = await kit.delegationPdas(eata, kit.EPHEMERAL_SPL_PROGRAM_ID);
    expect(plain(await kit.delegateEphemeralAta({ payer: PAYER, owner: OWNER, mint: MINT, validator: VALIDATOR }))).toEqual({
      program: kit.EPHEMERAL_SPL_PROGRAM_ID,
      data: [4, ...getAddressEncoder().encode(VALIDATOR)],
      accounts: [
        [PAYER, true, true],
        [eata, false, true],
        [kit.EPHEMERAL_SPL_PROGRAM_ID, false, false],
        [buffer, false, true],
        [record, false, true],
        [metadata, false, true],
        [kit.DELEGATION_PROGRAM_ID, false, false],
        [kit.SYSTEM_PROGRAM_ID, false, false],
      ],
    });
    expect((await kit.delegateEphemeralAta({ payer: PAYER, owner: OWNER, mint: MINT })).data).toEqual(Uint8Array.of(4));
  });

  it("closes an empty eata signed by its owner, the rent to the recipient", async () => {
    expect(plain(await kit.closeEphemeralAta({ owner: OWNER, mint: MINT, recipient: PAYER }))).toEqual({
      program: kit.EPHEMERAL_SPL_PROGRAM_ID,
      data: [10],
      accounts: [
        [OWNER, true, false],
        [await kit.eataPda(OWNER, MINT), false, true],
        [PAYER, false, true],
      ],
    });
  });

  it("undelegates signed by the owner, and withdraws with the owner first", async () => {
    const [eata, ata] = [await kit.eataPda(OWNER, MINT), await kit.ataPda(OWNER, MINT)];
    expect(plain(await kit.undelegateEphemeralAta({ owner: OWNER, mint: MINT })).accounts).toEqual([
      [OWNER, true, false],
      [ata, false, true],
      [eata, false, false],
      [kit.MAGIC_CONTEXT_ID, false, true],
      [kit.MAGIC_PROGRAM_ID, false, false],
    ]);
    const withdraw = plain(await kit.withdrawSplTokens({ owner: OWNER, mint: MINT, amount: 320n }));
    expect(withdraw.data).toEqual([3, 64, 1, 0, 0, 0, 0, 0, 0]);
    expect(withdraw.accounts).toEqual([
      [OWNER, true, false],
      [eata, false, true],
      [await kit.globalVaultPda(MINT), false, false],
      [MINT, false, false],
      [await kit.globalVaultTokenPda(MINT), false, true],
      [ata, false, true],
      [kit.TOKEN_PROGRAM_ID, false, false],
    ]);
    const elsewhere = plain(await kit.withdrawSplTokens({ owner: OWNER, mint: MINT, amount: 1, destination: PAYER }));
    expect(elsewhere.accounts[5]).toEqual([PAYER, false, true]);
  });

  it("opens, funds and deposits in the official layout", async () => {
    const [eata, vault] = [await kit.eataPda(OWNER, MINT), await kit.globalVaultPda(MINT)];
    expect(plain(await kit.initializeEphemeralAta({ payer: PAYER, owner: OWNER, mint: MINT }))).toEqual({
      program: kit.EPHEMERAL_SPL_PROGRAM_ID,
      data: [0],
      accounts: [[eata, false, true], [PAYER, true, true], [OWNER, false, false], [MINT, false, false], [kit.SYSTEM_PROGRAM_ID, false, false]],
    });
    expect(plain(await kit.initializeGlobalVault({ payer: PAYER, mint: MINT })).accounts).toEqual([
      [vault, false, true],
      [PAYER, true, true],
      [MINT, false, false],
      [await kit.eataPda(vault, MINT), false, true],
      [await kit.ataPda(vault, MINT), false, true],
      [kit.TOKEN_PROGRAM_ID, false, false],
      [kit.ATA_PROGRAM_ID, false, false],
      [kit.SYSTEM_PROGRAM_ID, false, false],
    ]);
    const source = await kit.ataPda(PAYER, MINT);
    expect(plain(await kit.depositSplTokens({ authority: PAYER, owner: OWNER, mint: MINT, source, amount: 5 }))).toEqual({
      program: kit.EPHEMERAL_SPL_PROGRAM_ID,
      data: [2, 5, 0, 0, 0, 0, 0, 0, 0],
      accounts: [[eata, false, true], [vault, false, false], [MINT, false, false], [source, false, true], [await kit.globalVaultTokenPda(MINT), false, true], [PAYER, true, false], [kit.TOKEN_PROGRAM_ID, false, false]],
    });
  });

  it("reads the deployed eata and vault, and refuses the official sizes", async () => {
    const eata = new Uint8Array(80);
    eata.set(getAddressEncoder().encode(OWNER), 0);
    eata.set(getAddressEncoder().encode(MINT), 32);
    new DataView(eata.buffer).setBigUint64(64, 700n, true);
    expect(kit.decodeEata(eata)).toEqual({ owner: OWNER, mint: MINT, amount: 700n });
    expect(() => kit.decodeEata(eata.subarray(0, 72))).toThrow("80 bytes");
    const vault = new Uint8Array(65);
    vault.set(getAddressEncoder().encode(MINT), 0);
    vault.set(getAddressEncoder().encode(PAYER), 32);
    expect(kit.decodeGlobalVault(vault)).toEqual({ mint: MINT, tokenAccount: PAYER });
    expect(() => kit.decodeGlobalVault(vault.subarray(0, 32))).toThrow("65 bytes");
  });
});
