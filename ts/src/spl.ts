/**
 * The few SPL Token instructions a script or an app needs around a program:
 * a mint, an associated token account, and minting into it. Encoded here so
 * the package depends on no token library; `ts/test/fixtures.test.ts` checks
 * the bytes against instructions the real programs executed.
 */
import type { Address, Instruction } from "@solana/kit";
import { ATA_PROGRAM_ID, ataPda, Data, instruction, r, rs, SYSTEM_PROGRAM_ID, TOKEN_PROGRAM_ID, w, ws, type Int } from "./instructions.js";

/** Bytes of an SPL Token mint account. */
export const MINT_SIZE = 82;

/**
 * Creates the SPL mint `mint`: a System `CreateAccount` paid by `payer`,
 * then `InitializeMint2`. Both `payer` and `mint` sign. `lamports` is the
 * rent-exempt minimum for `MINT_SIZE` bytes (`getMinimumBalanceForRentExemption`).
 */
export function createMintInstructions(a: { payer: Address; mint: Address; decimals: number; authority: Address; lamports: Int; freezeAuthority?: Address }): Instruction[] {
  const init = new Data(20).u8(a.decimals).key(a.authority);
  if (a.freezeAuthority) init.u8(1).key(a.freezeAuthority);
  else init.u8(0);
  return [
    instruction(SYSTEM_PROGRAM_ID, new Data().u32(0).u64(a.lamports).u64(MINT_SIZE).key(TOKEN_PROGRAM_ID), [ws(a.payer), ws(a.mint)]),
    instruction(TOKEN_PROGRAM_ID, init, [w(a.mint)]),
  ];
}

/** Creates `owner`'s associated token account for `mint`, paid by `payer`; does nothing when it already exists. */
export async function createAtaInstruction(payer: Address, owner: Address, mint: Address): Promise<Instruction> {
  return instruction(ATA_PROGRAM_ID, new Data(1), [ws(payer), w(await ataPda(owner, mint)), r(owner), r(mint), r(SYSTEM_PROGRAM_ID), r(TOKEN_PROGRAM_ID)]);
}

/** `MintTo`: `amount` atoms of `mint` into `owner`'s associated token account, signed by the mint authority. */
export async function mintToInstruction(mint: Address, owner: Address, authority: Address, amount: Int): Promise<Instruction> {
  return instruction(TOKEN_PROGRAM_ID, new Data(7).u64(amount), [w(mint), w(await ataPda(owner, mint)), rs(authority)]);
}
