/**
 * Session keys for `rollup_kit::session`: a key the wallet authorises once
 * on mainnet to do some actions for it in the rollup, until it expires.
 * No React and no storage here: the app decides where the key lives.
 */
import { generateKeyPairSigner, type Address, type Instruction, type KeyPairSigner } from "@solana/kit";
import { addressBytes, Data, instruction, pda, r, SYSTEM_PROGRAM_ID, w, ws, type Int } from "./instructions.js";
import type { SigningWallet } from "./execute.js";
import { keyPairSigner } from "./signers.js";

export interface SessionKey {
  owner: Address;
  key: KeyPairSigner;
  /** The session account: `["session", owner, key]` under the program. */
  pda: Address;
  /** Unix seconds. */
  expiresAt: number;
}

/** Who signs a rollup instruction: the owner, or a session key acting for the owner. */
export interface Actor {
  signer: Address;
  owner: Address;
  /** The session account to append when the signer is not the owner. */
  session?: Address;
}

export const sessionPda = (program: Address, owner: Address, key: Address) => pda(program, ["session", addressBytes(owner), addressBytes(key)]);

/**
 * A fresh session key for `owner`, valid for `seconds` from `now` (unix
 * seconds). The key is generated non-extractable, so it lives only in this
 * JavaScript context unless the app stores the `CryptoKey` itself. Nothing
 * is sent: follow with `openSessionInstruction` signed by the owner.
 */
export async function createSession(program: Address, owner: Address, seconds: number, now: number = Math.floor(Date.now() / 1000)): Promise<SessionKey> {
  const key = await generateKeyPairSigner();
  return { owner, key, pda: await sessionPda(program, owner, key.address), expiresAt: now + seconds };
}

/**
 * `rollup_kit::session::open`: `[owner (s,w), session (w), system_program]`,
 * data `opcode, key [32], expires_at i64, actions u8`. Mainnet, signed by the owner.
 */
export async function openSessionInstruction(program: Address, opcode: number, a: { owner: Address; key: Address; expiresAt: Int; actions: number }): Promise<Instruction> {
  const data = new Data(opcode).key(a.key).i64(a.expiresAt).u8(a.actions);
  return instruction(program, data, [ws(a.owner), w(await sessionPda(program, a.owner, a.key)), r(SYSTEM_PROGRAM_ID)]);
}

/** `rollup_kit::session::close`: `[owner (s,w), session (w)]`. Returns the rent to the owner. */
export async function closeSessionInstruction(program: Address, opcode: number, a: { owner: Address; key: Address }): Promise<Instruction> {
  return instruction(program, new Data(opcode), [ws(a.owner), w(await sessionPda(program, a.owner, a.key))]);
}

/** A wallet that signs with the session key. */
export const sessionSigner = (session: SessionKey): SigningWallet => keyPairSigner(session.key);

/** Usable for `owner` now, with `marginSeconds` to spare so an instruction never lands just after expiry. */
export function sessionActive(session: SessionKey | null | undefined, owner: string | null, now: number, marginSeconds = 60): session is SessionKey {
  return !!session && session.owner === owner && session.expiresAt - marginSeconds > now;
}

/** The actor for a rollup instruction: the session key while it is active, else the owner. */
export function actor(owner: Address, session: SessionKey | null | undefined, now: number): Actor {
  return sessionActive(session, owner, now) ? { signer: session.key.address, owner, session: session.pda } : { signer: owner, owner };
}
