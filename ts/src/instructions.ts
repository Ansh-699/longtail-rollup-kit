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
