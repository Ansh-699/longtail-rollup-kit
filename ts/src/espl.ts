/**
 * MagicBlock's ephemeral SPL token program (`SPLxh1…`): tokens that enter a
 * rollup. A wallet's tokens are deposited into the program's vault for the
 * mint and credited to its eata (`[owner, mint]` under the program); once
 * the eata is delegated, the rollup shows the balance at the owner's
 * associated token account, if that account exists on Solana when the
 * rollup first loads it. Only the owner undelegates (and only an owner the
 * rollup does not hold as delegated); the balance then comes back to the
 * eata, from where the owner withdraws it.
 *
 * Each builder is what the program in `@magicblock-labs/ephemeral-validator`
 * 2.0.3 accepted on a local private rollup (`scripts/spike-espl.mjs`), and
 * the same accounts and bytes as `rollup_kit::per::spl` makes by CPI. Three
 * differ from the official Rust crate, which the program refused: the
 * delegation's payer is writable, the withdrawal's owner comes first, and
 * the owner signs a close.
 */
import { getAddressDecoder, type Address, type Instruction, type ReadonlyUint8Array } from "@solana/kit";

import {
  ATA_PROGRAM_ID,
  addressBytes,
  ataPda,
  Data,
  DELEGATION_PROGRAM_ID,
  delegationPdas,
  EPHEMERAL_SPL_PROGRAM_ID,
  instruction,
  MAGIC_CONTEXT_ID,
  MAGIC_PROGRAM_ID,
  pda,
  r,
  rs,
  SYSTEM_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  w,
  ws,
  type Int,
} from "./instructions.js";

/** `EphemeralSplDiscriminator`. */
export const Espl = {
  INITIALIZE_EPHEMERAL_ATA: 0,
  INITIALIZE_GLOBAL_VAULT: 1,
  DEPOSIT_SPL_TOKENS: 2,
  WITHDRAW_SPL_TOKENS: 3,
  DELEGATE_EPHEMERAL_ATA: 4,
  UNDELEGATE_EPHEMERAL_ATA: 5,
  CLOSE_EPHEMERAL_ATA: 10,
} as const;

/** An eata as deployed: `owner [32], mint [32], amount u64`, its bump at byte 72, padding. Not the official crate's 72. */
export const EATA_SIZE = 80;
/** A vault as deployed: `mint [32], token account [32], bump`. Not the official crate's 32. */
export const GLOBAL_VAULT_SIZE = 65;

export const eataPda = (owner: Address, mint: Address) => pda(EPHEMERAL_SPL_PROGRAM_ID, [addressBytes(owner), addressBytes(mint)]);
export const globalVaultPda = (mint: Address) => pda(EPHEMERAL_SPL_PROGRAM_ID, [addressBytes(mint)]);
/** The vault's token account: the vault PDA's associated one, the only one `InitializeGlobalVault` takes. */
export const globalVaultTokenPda = async (mint: Address) => ataPda(await globalVaultPda(mint), mint);

const key = (bytes: ReadonlyUint8Array, at: number) => getAddressDecoder().decode(bytes.subarray(at, at + 32));

/** An eata's 80 bytes; anything else is refused. */
export function decodeEata(bytes: ReadonlyUint8Array): { owner: Address; mint: Address; amount: bigint } {
  if (bytes.length !== EATA_SIZE) throw new RangeError(`an eata is ${EATA_SIZE} bytes, not ${bytes.length}`);
  return { owner: key(bytes, 0), mint: key(bytes, 32), amount: new DataView(bytes.buffer, bytes.byteOffset).getBigUint64(64, true) };
}

/** A vault's 65 bytes; anything else is refused. */
export function decodeGlobalVault(bytes: ReadonlyUint8Array): { mint: Address; tokenAccount: Address } {
  if (bytes.length !== GLOBAL_VAULT_SIZE) throw new RangeError(`a vault is ${GLOBAL_VAULT_SIZE} bytes, not ${bytes.length}`);
  return { mint: key(bytes, 0), tokenAccount: key(bytes, 32) };
}

/** `owner`'s eata for `mint`, paid by `payer`. */
export async function initializeEphemeralAta(a: { payer: Address; owner: Address; mint: Address }): Promise<Instruction> {
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.INITIALIZE_EPHEMERAL_ATA), [w(await eataPda(a.owner, a.mint)), ws(a.payer), r(a.owner), r(a.mint), r(SYSTEM_PROGRAM_ID)]);
}

/** The program's vault for `mint`: once per mint and cluster, before any deposit. */
export async function initializeGlobalVault(a: { payer: Address; mint: Address }): Promise<Instruction> {
  const vault = await globalVaultPda(a.mint);
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.INITIALIZE_GLOBAL_VAULT), [
    w(vault),
    ws(a.payer),
    r(a.mint),
    w(await eataPda(vault, a.mint)),
    w(await ataPda(vault, a.mint)),
    r(TOKEN_PROGRAM_ID),
    r(ATA_PROGRAM_ID),
    r(SYSTEM_PROGRAM_ID),
  ]);
}

/** Moves `amount` from `source` (whose authority signs) into the vault, credited to `owner`'s eata. */
export async function depositSplTokens(a: { authority: Address; owner: Address; mint: Address; source: Address; amount: Int }): Promise<Instruction> {
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.DEPOSIT_SPL_TOKENS).u64(a.amount), [
    w(await eataPda(a.owner, a.mint)),
    r(await globalVaultPda(a.mint)),
    r(a.mint),
    w(a.source),
    w(await globalVaultTokenPda(a.mint)),
    rs(a.authority),
    r(TOKEN_PROGRAM_ID),
  ]);
}

/** Hands `owner`'s eata to the rollup (to `validator` when given). The payer is writable: the program pays the delegation record's rent from it. */
export async function delegateEphemeralAta(a: { payer: Address; owner: Address; mint: Address; validator?: Address | null }): Promise<Instruction> {
  const eata = await eataPda(a.owner, a.mint);
  const { buffer, record, metadata } = await delegationPdas(eata, EPHEMERAL_SPL_PROGRAM_ID);
  const data = new Data(Espl.DELEGATE_EPHEMERAL_ATA);
  if (a.validator) data.key(a.validator);
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, data, [ws(a.payer), w(eata), r(EPHEMERAL_SPL_PROGRAM_ID), w(buffer), w(record), w(metadata), r(DELEGATION_PROGRAM_ID), r(SYSTEM_PROGRAM_ID)]);
}

/** Sent in the rollup by the owner, who alone may: writes the balance at the owner's associated account back to its eata on Solana. */
export async function undelegateEphemeralAta(a: { owner: Address; mint: Address }): Promise<Instruction> {
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.UNDELEGATE_EPHEMERAL_ATA), [
    rs(a.owner),
    w(await ataPda(a.owner, a.mint)),
    r(await eataPda(a.owner, a.mint)),
    w(MAGIC_CONTEXT_ID),
    r(MAGIC_PROGRAM_ID),
  ]);
}

/** On Solana, once the eata is back: pays `amount` of it from the vault to `destination` (the owner's associated account unless given). The owner signs, first. */
export async function withdrawSplTokens(a: { owner: Address; mint: Address; amount: Int; destination?: Address }): Promise<Instruction> {
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.WITHDRAW_SPL_TOKENS).u64(a.amount), [
    rs(a.owner),
    w(await eataPda(a.owner, a.mint)),
    r(await globalVaultPda(a.mint)),
    r(a.mint),
    w(await globalVaultTokenPda(a.mint)),
    w(a.destination ?? (await ataPda(a.owner, a.mint))),
    r(TOKEN_PROGRAM_ID),
  ]);
}

/** On Solana: closes `owner`'s empty eata, its rent to `recipient`. The owner signs; an eata holding a balance is refused. */
export async function closeEphemeralAta(a: { owner: Address; mint: Address; recipient: Address }): Promise<Instruction> {
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(Espl.CLOSE_EPHEMERAL_ATA), [rs(a.owner), w(await eataPda(a.owner, a.mint)), w(a.recipient)]);
}
