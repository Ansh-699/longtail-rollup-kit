/** Reading accounts: one batched fetch, a little-endian view, and decoders for the kit's own layouts. */
import { address, getAddressDecoder, type Address, type GetMultipleAccountsApi, type Rpc } from "@solana/kit";

/** Little-endian reader over account bytes, for `repr(C)` layouts. */
export class View {
  readonly v: DataView;
  readonly bytes: Uint8Array;
  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  u8 = (o: number) => this.v.getUint8(o);
  u16 = (o: number) => this.v.getUint16(o, true);
  u32 = (o: number) => this.v.getUint32(o, true);
  i32 = (o: number) => this.v.getInt32(o, true);
  u64 = (o: number) => this.v.getBigUint64(o, true);
  i64 = (o: number) => this.v.getBigInt64(o, true);
  key = (o: number): Address => getAddressDecoder().decode(this.bytes.subarray(o, o + 32));
  slice = (o: number, length: number) => this.bytes.subarray(o, o + length);
}

/**
 * A view over an account of at least `size` bytes. With `disc`, also checks
 * the 8-byte discriminator every rollup-kit account starts with.
 */
export function view(bytes: Uint8Array, size: number, disc?: string): View {
  if (bytes.length < size) throw new Error(`account too short: ${bytes.length} < ${size}`);
  if (disc !== undefined && new TextDecoder().decode(bytes.subarray(0, 8)) !== disc) throw new Error(`not a ${disc} account`);
  return new View(bytes);
}

export interface FetchedAccount {
  data: Uint8Array;
  lamports: bigint;
  owner: Address;
}

function fromBase64(text: string): Uint8Array {
  const binary = atob(text);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

/** `getMultipleAccounts` in chunks of 100 (the RPC limit); `null` where no account exists. */
export async function fetchAccounts(rpc: Rpc<GetMultipleAccountsApi>, keys: readonly string[]): Promise<(FetchedAccount | null)[]> {
  const out: (FetchedAccount | null)[] = [];
  for (let at = 0; at < keys.length; at += 100) {
    const { value } = await rpc.getMultipleAccounts(keys.slice(at, at + 100).map(address), { encoding: "base64" }).send();
    for (const account of value) out.push(account ? { data: fromBase64(account.data[0]), lamports: BigInt(account.lamports), owner: account.owner } : null);
  }
  return out;
}

/** `decode(account)`, or `null` when the account is missing or is not what `decode` expects. */
export function tryDecode<T>(account: FetchedAccount | Uint8Array | null | undefined, decode: (bytes: Uint8Array) => T): T | null {
  if (!account) return null;
  try {
    return decode(account instanceof Uint8Array ? account : account.data);
  } catch {
    return null;
  }
}

export const SESSION_SIZE = 104;
export const SESSION_DISC = "RKSESSN_";

/** `rollup_kit::session::Session`: `key` may do `actions` for `owner` until `expiresAt` (unix seconds). */
export function decodeSession(bytes: Uint8Array) {
  const s = view(bytes, SESSION_SIZE, SESSION_DISC);
  return { actions: s.u8(10), owner: s.key(16), key: s.key(48), expiresAt: s.i64(80) };
}
export type Session = ReturnType<typeof decodeSession>;

export const SLOT_SIZE = 32;

/** `rollup_kit::reference::Slot` at `offset` of the account that embeds it. */
export function decodeSlot(bytes: Uint8Array, offset: number) {
  const s = view(bytes, offset + SLOT_SIZE);
  return { value: s.i64(offset), confidence: s.u64(offset + 8), publishTime: s.i64(offset + 16), sequence: s.u64(offset + 24) };
}
export type Slot = ReturnType<typeof decodeSlot>;
