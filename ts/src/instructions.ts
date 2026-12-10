/**
 * Building blocks for instruction builders: the little-endian data writer,
 * account-meta shorthands, PDA derivation, and the account tails a program
 * built on rollup-kit expects in rollup mode.
 */
import {
  AccountRole,
  address,
  getAddressEncoder,
  getProgramDerivedAddress,
  type AccountMeta,
  type Address,
  type Instruction,
  type ReadonlyUint8Array,
} from "@solana/kit";

export const DELEGATION_PROGRAM_ID = address("DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh");
export const MAGIC_PROGRAM_ID = address("Magic11111111111111111111111111111111111111");
export const MAGIC_CONTEXT_ID = address("MagicContext1111111111111111111111111111111");
/** Receives the rent of ephemeral accounts. */
export const MAGIC_VAULT_ID = address("MagicVau1t999999999999999999999999999999999");
export const SYSTEM_PROGRAM_ID = address("11111111111111111111111111111111");
export const TOKEN_PROGRAM_ID = address("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
export const ATA_PROGRAM_ID = address("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");
export const COMPUTE_BUDGET_PROGRAM_ID = address("ComputeBudget111111111111111111111111111111");
/** The loader that deploys and upgrades programs. */
export const UPGRADEABLE_LOADER_ID = address("BPFLoaderUpgradeab1e11111111111111111111111");
/** MagicBlock's ephemeral SPL program, which also moves lamports to a delegated account. */
export const EPHEMERAL_SPL_PROGRAM_ID = address("SPLxh1LVZzEkX99H6rqYizhytLWPZVV296zyYDPagv2");
/** All zeros: the validator of a program in local mode. */
export const ZERO_ADDRESS: Address = SYSTEM_PROGRAM_ID;

export const r = (a: Address): AccountMeta => ({ address: a, role: AccountRole.READONLY });
export const w = (a: Address): AccountMeta => ({ address: a, role: AccountRole.WRITABLE });
export const rs = (a: Address): AccountMeta => ({ address: a, role: AccountRole.READONLY_SIGNER });
export const ws = (a: Address): AccountMeta => ({ address: a, role: AccountRole.WRITABLE_SIGNER });

export type Int = bigint | number | string;

/** The 32 bytes of an address. */
export const addressBytes = (a: Address): ReadonlyUint8Array => getAddressEncoder().encode(a);

/** Little-endian instruction data writer, the mirror of the Rust `Reader`. */
export class Data {
  private bytes: number[] = [];
  /** `opcode` is the first data byte, when the program uses one. */
  constructor(opcode?: number) {
    if (opcode !== undefined) this.u8(opcode);
  }
  private uint(n: number, size: number) {
    if (!Number.isInteger(n) || n < 0 || n >= 2 ** (8 * size)) throw new RangeError(`out of u${8 * size} range: ${n}`);
    for (let i = 0; i < size; i++) this.bytes.push(Math.floor(n / 2 ** (8 * i)) % 256);
    return this;
  }
  u8 = (n: number) => this.uint(n, 1);
  u16 = (n: number) => this.uint(n, 2);
  u32 = (n: number) => this.uint(n, 4);
  i32(n: number) {
    if (!Number.isInteger(n) || n < -(2 ** 31) || n >= 2 ** 31) throw new RangeError(`out of i32 range: ${n}`);
    return this.uint(n < 0 ? n + 2 ** 32 : n, 4);
  }
  private int(n: Int, signed: boolean) {
    let v = BigInt(n);
    if (signed ? v < -(1n << 63n) || v >= 1n << 63n : v < 0n || v >= 1n << 64n) throw new RangeError(`out of ${signed ? "i" : "u"}64 range: ${n}`);
    if (v < 0n) v += 1n << 64n;
    for (let i = 0; i < 8; i++, v >>= 8n) this.bytes.push(Number(v & 0xffn));
    return this;
  }
  u64 = (n: Int) => this.int(n, false);
  i64 = (n: Int) => this.int(n, true);
  key(a: Address) {
    return this.raw(addressBytes(a));
  }
  /** Raw bytes, with no length prefix. */
  raw(bytes: ArrayLike<number>) {
    for (let i = 0; i < bytes.length; i++) this.bytes.push(bytes[i]);
    return this;
  }
  done = () => new Uint8Array(this.bytes);
}

export const instruction = (programAddress: Address, data: Data | Uint8Array, accounts: AccountMeta[]): Instruction => ({
  programAddress,
  accounts,
  data: data instanceof Data ? data.done() : data,
});

const text = new TextEncoder();

/** A PDA of `program`; string seeds are UTF-8, addresses go through `addressBytes`. */
export async function pda(program: Address, seeds: (string | ReadonlyUint8Array)[]): Promise<Address> {
  const bytes = seeds.map((s) => (typeof s === "string" ? text.encode(s) : s));
  return (await getProgramDerivedAddress({ programAddress: program, seeds: bytes }))[0];
}

/** The owner's canonical associated token account. */
export const ataPda = (owner: Address, mint: Address) => pda(ATA_PROGRAM_ID, [addressBytes(owner), addressBytes(TOKEN_PROGRAM_ID), addressBytes(mint)]);

/**
 * The ProgramData account of `program`, where the loader records its upgrade
 * authority: an init that requires the upgrade authority
 * (`rollup_kit::account::require_upgrade_authority`) takes it.
 */
export const programDataPda = (program: Address) => pda(UPGRADEABLE_LOADER_ID, [addressBytes(program)]);

/** `["magic-fee-vault", validator]` under the delegation program. */
export const feeVaultPda = (validator: Address) => pda(DELEGATION_PROGRAM_ID, ["magic-fee-vault", addressBytes(validator)]);

/** The escrow that pays for post-commit actions of `payer`: `["balance", payer, 255]` under the delegation program. */
export const actionEscrowPda = (payer: Address) => pda(DELEGATION_PROGRAM_ID, ["balance", addressBytes(payer), new Uint8Array([255])]);

export async function delegationPdas(account: Address, program: Address) {
  return {
    buffer: await pda(program, ["buffer", addressBytes(account)]),
    record: await pda(DELEGATION_PROGRAM_ID, ["delegation", addressBytes(account)]),
    metadata: await pda(DELEGATION_PROGRAM_ID, ["delegation-metadata", addressBytes(account)]),
  };
}

/**
 * What a creating instruction appends to delegate `account` of `program`:
 * `[buffer (w), record (w), metadata (w), delegation_program, program]`.
 */
export async function delegationTail(account: Address, program: Address): Promise<AccountMeta[]> {
  const { buffer, record, metadata } = await delegationPdas(account, program);
  return [w(buffer), w(record), w(metadata), r(DELEGATION_PROGRAM_ID), r(program)];
}

/**
 * What a committing instruction appends in rollup mode: `[magic_context (w),
 * fee_vault (w), magic_program]`. Empty without a validator (local mode).
 */
export async function commitTail(validator?: Address | null): Promise<AccountMeta[]> {
  if (!validator || validator === ZERO_ADDRESS) return [];
  return [w(MAGIC_CONTEXT_ID), w(await feeVaultPda(validator)), r(MAGIC_PROGRAM_ID)];
}

/** `SetComputeUnitLimit`: the most compute units the transaction may use (200,000 an instruction unless set). */
export const computeUnitLimit = (units: number): Instruction => instruction(COMPUTE_BUDGET_PROGRAM_ID, new Data(2).u32(units), []);

/** `SetComputeUnitPrice`: the priority fee, in micro-lamports per compute unit. */
export const computeUnitPrice = (microLamports: Int): Instruction => instruction(COMPUTE_BUDGET_PROGRAM_ID, new Data(3).u64(microLamports), []);

/** A System program transfer of `lamports` from `from`, which signs. */
export const transferInstruction = (from: Address, to: Address, lamports: Int): Instruction => instruction(SYSTEM_PROGRAM_ID, new Data().u32(2).u64(lamports), [ws(from), w(to)]);

/**
 * The shared pool the ephemeral SPL program pays the rent of its one-shot
 * transfer accounts from. A fresh local validator starts with it empty, so
 * a local script funds it (`transferInstruction`) before its first `topUp`.
 */
export const topUpRentPoolPda = () => pda(EPHEMERAL_SPL_PROGRAM_ID, ["rent"]);

/**
 * Lamports from `payer` on Solana to the delegated account `destination` in
 * the rollup: MagicBlock's delegated lamports transfer, the same instruction
 * as feed-kit's `delegated_lamports_transfer`. A program's delegated fee
 * payer needs one before its first commit, and again when it runs low.
 * Sent on Solana, signed by `payer`. `salt` makes each transfer's one-shot
 * account unique; leave it out for a random one.
 */
export async function topUp(payer: Address, destination: Address, amount: Int, salt: ReadonlyUint8Array = crypto.getRandomValues(new Uint8Array(32))): Promise<Instruction> {
  if (salt.length !== 32) throw new RangeError(`the salt is 32 bytes, not ${salt.length}`);
  const transfer = await pda(EPHEMERAL_SPL_PROGRAM_ID, ["lamports", addressBytes(payer), addressBytes(destination), salt]);
  return instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(20).u64(amount).raw(salt), [
    ws(payer),
    w(await topUpRentPoolPda()),
    w(transfer),
    r(EPHEMERAL_SPL_PROGRAM_ID),
    w(await pda(EPHEMERAL_SPL_PROGRAM_ID, ["buffer", addressBytes(transfer)])),
    w(await pda(DELEGATION_PROGRAM_ID, ["delegation", addressBytes(transfer)])),
    w(await pda(DELEGATION_PROGRAM_ID, ["delegation-metadata", addressBytes(transfer)])),
    r(DELEGATION_PROGRAM_ID),
    r(SYSTEM_PROGRAM_ID),
    w(destination),
    r(await pda(DELEGATION_PROGRAM_ID, ["delegation", addressBytes(destination)])),
  ]);
}
