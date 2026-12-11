import { readFileSync } from "node:fs";
import { AccountRole, address, type AccountMeta, type Address, type Instruction } from "@solana/kit";
import { describe, expect, it } from "vitest";

import * as kit from "../src/index.js";

// Written by `examples/counter/tests/abi_fixtures.rs` from a LiteSVM run in
// which every recorded instruction succeeded.
const fixture = JSON.parse(readFileSync(new URL("../fixtures/kit.json", import.meta.url), "utf8"));
const hex = (bytes: ArrayLike<number>) => Buffer.from(Uint8Array.from(bytes)).toString("hex");
const bytes = (h: string) => new Uint8Array(Buffer.from(h, "hex"));

const program = address(fixture.programId);
const owner = address(fixture.inputs.owner);
const sessionKey = address(fixture.inputs.sessionKey);
const validator = address(fixture.inputs.validator);
const pdas = fixture.pdas as Record<string, Address>;

/** An instruction in the fixture's form: hex data and `[address, signer, writable]` accounts. */
function plain(ix: Instruction) {
  const signer = (m: AccountMeta) => m.role === AccountRole.READONLY_SIGNER || m.role === AccountRole.WRITABLE_SIGNER;
  const writable = (m: AccountMeta) => m.role === AccountRole.WRITABLE || m.role === AccountRole.WRITABLE_SIGNER;
  return { data: hex(ix.data ?? []), accounts: (ix.accounts ?? []).map((m) => [m.address, signer(m), writable(m)]) };
}
const recorded = (name: string) => {
  const { data, accounts } = fixture.instructions.find((i: { name: string }) => i.name === name);
  return { data, accounts };
};

describe("rollup-kit-web against the Rust fixtures", () => {
  it("knows every kit error by its code", () => {
    const ours = Object.fromEntries(Object.entries(kit.KIT_ERRORS).map(([code, { name }]) => [name, Number(code)]));
    expect(ours).toEqual(fixture.errors);
    for (const [name, code] of Object.entries(fixture.errors as Record<string, number>)) {
      expect(kit.programError({ InstructionError: [0, { Custom: code }] })?.name).toBe(name);
      expect(kit.programError(`Program log: custom program error: 0x${code.toString(16)}`)?.code).toBe(code);
    }
  });

  it("uses the program ids and sizes of the Rust crate", () => {
    expect(kit.DELEGATION_PROGRAM_ID).toBe(pdas.delegationProgram);
    expect(kit.MAGIC_PROGRAM_ID).toBe(pdas.magicProgram);
    expect(kit.MAGIC_CONTEXT_ID).toBe(pdas.magicContext);
    expect(kit.MAGIC_VAULT_ID).toBe(pdas.magicVault);
    expect(kit.SYSTEM_PROGRAM_ID).toBe(pdas.systemProgram);
    expect(kit.TOKEN_PROGRAM_ID).toBe(pdas.tokenProgram);
    expect(kit.ATA_PROGRAM_ID).toBe(pdas.ataProgram);
    expect(kit.SESSION_SIZE).toBe(fixture.layouts.Session.size);
    expect(kit.SLOT_SIZE).toBe(fixture.layouts.Slot.size);
  });

  it("derives every PDA the kit derives", async () => {
    const counter = await kit.pda(program, ["counter", kit.addressBytes(owner)]);
    const delegation = await kit.delegationPdas(counter, program);
    const ours = {
      config: await kit.pda(program, ["config"]),
      sponsor: await kit.pda(program, ["sponsor"]),
      counter,
      tally: await kit.pda(program, ["tally", kit.addressBytes(owner)]),
      session: await kit.sessionPda(program, owner, sessionKey),
      delegationBuffer: delegation.buffer,
      delegationRecord: delegation.record,
      delegationMetadata: delegation.metadata,
      feeVault: await kit.feeVaultPda(validator),
      actionEscrow: await kit.actionEscrowPda(pdas.sponsor),
      ata: await kit.ataPda(owner, address(fixture.inputs.mint)),
      programData: await kit.programDataPda(program),
      // The board at the nonce the sponsor keeps.
      board: await kit.pda(program, ["board", bytes(fixture.inputs.boardNonce)]),
    };
    for (const [name, value] of Object.entries(ours)) expect(value, name).toBe(pdas[name]);
  });

  it("decodes a live session and a live reference slot", () => {
    const session = kit.decodeSession(bytes(fixture.samples.session.hex));
    expect({ owner: session.owner, key: session.key, expiresAt: session.expiresAt.toString(), actions: session.actions }).toEqual(fixture.samples.session.values);

    const board = fixture.samples.board;
    const slot = kit.decodeSlot(bytes(board.hex), board.slotOffset);
    expect({ value: slot.value.toString(), confidence: slot.confidence.toString(), publishTime: slot.publishTime.toString(), sequence: slot.sequence.toString() }).toEqual(board.values);

    // Anything else is refused rather than misread.
    expect(kit.tryDecode(bytes(board.hex), kit.decodeSession)).toBeNull();
    expect(kit.tryDecode(bytes(fixture.samples.session.hex).subarray(0, 100), kit.decodeSession)).toBeNull();
    expect(kit.tryDecode(null, kit.decodeSession)).toBeNull();
    expect(() => kit.decodeSlot(bytes(board.hex), board.slotOffset + 1)).toThrow("too short");
  });

  it("builds the session instructions byte for byte", async () => {
    const { expiresAt, actions, openSessionOpcode, closeSessionOpcode } = fixture.inputs;
    expect(plain(await kit.openSessionInstruction(program, openSessionOpcode, { owner, key: sessionKey, expiresAt, actions }))).toEqual(recorded("openSession"));
    expect(plain(await kit.closeSessionInstruction(program, closeSessionOpcode, { owner, key: sessionKey }))).toEqual(recorded("closeSession"));
  });

  it("appends the delegation tail a creating instruction needs", async () => {
    const { r, w, ws } = kit;
    const open = kit.instruction(program, new kit.Data(fixture.inputs.openOpcode), [
      ws(owner),
      r(pdas.config),
      w(pdas.counter),
      w(pdas.tally),
      r(kit.SYSTEM_PROGRAM_ID),
      ...(await kit.delegationTail(pdas.counter, program)),
    ]);
    expect(plain(open)).toEqual(recorded("open"));
  });

  it("builds the token instructions the real programs executed", async () => {
    const spl = fixture.spl;
    const [payer, mint, frozenMint, splOwner] = [spl.payer, spl.mint, spl.frozenMint, spl.owner].map(address);
    expect(kit.MINT_SIZE).toBe(82);
    const [create, init] = kit.createMintInstructions({ payer, mint, decimals: spl.decimals, authority: payer, lamports: spl.mintRent });
    expect(plain(create)).toEqual(recorded("createMintAccount"));
    expect(plain(init)).toEqual(recorded("initializeMint"));
    const [, frozen] = kit.createMintInstructions({ payer, mint: frozenMint, decimals: spl.decimals, authority: payer, lamports: spl.mintRent, freezeAuthority: address(spl.freezeAuthority) });
    expect(plain(frozen)).toEqual(recorded("initializeMintWithFreeze"));
    expect(frozen.data).not.toEqual(init.data);

    expect(await kit.ataPda(splOwner, mint)).toBe(spl.ata);
    expect(plain(await kit.createAtaInstruction(payer, splOwner, mint))).toEqual(recorded("createAta"));
    expect(plain(await kit.mintToInstruction(mint, splOwner, payer, spl.amount))).toEqual(recorded("mintTo"));
  });

  it("builds the compute budget instructions the runtime honoured", () => {
    expect(plain(kit.computeUnitLimit(fixture.spl.computeUnits))).toEqual(recorded("computeUnitLimit"));
    expect(plain(kit.computeUnitPrice(fixture.spl.computePrice))).toEqual(recorded("computeUnitPrice"));
    expect(kit.computeUnitLimit(1).programAddress).toBe("ComputeBudget111111111111111111111111111111");
    expect(() => kit.computeUnitLimit(2 ** 32)).toThrow(RangeError);
  });

  it("appends the commit tail a committing instruction needs, and nothing in local mode", async () => {
    const { r, rs, w } = kit;
    const head = [rs(owner), r(pdas.config), w(pdas.counter), w(pdas.sponsor), r(pdas.tally)];
    const settle = kit.instruction(program, new kit.Data(fixture.inputs.settleOpcode), [...head, ...(await kit.commitTail(validator))]);
    expect(plain(settle)).toEqual(recorded("settle"));
    expect(await kit.commitTail()).toEqual([]);
    expect(await kit.commitTail(null)).toEqual([]);
    expect(await kit.commitTail(kit.ZERO_ADDRESS)).toEqual([]);
  });
});
