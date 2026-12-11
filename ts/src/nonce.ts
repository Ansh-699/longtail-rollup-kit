/**
 * Addresses nobody can block. Anyone can stop the rollup from ever creating
 * an account (an ephemeral account, a Hydra crank, a permission) whose
 * address they can work out beforehand: they send it lamports on Solana
 * first. So a program built on rollup-kit takes a nonce in the creating
 * instruction, puts the account at a PDA whose last seed is the nonce (a
 * crank: `crankSeed`), and keeps the nonce in the account's parent in the
 * same transaction. Clients read the nonce there and derive the address.
 */
import { address, type Address, type ReadonlyUint8Array } from "@solana/kit";

import { customCode } from "./errors.js";
import { addressBytes, pda } from "./instructions.js";

export const NONCE_SIZE = 8;
/** `rollup_kit::Error::AddressTaken`: someone funded that address first. */
export const ADDRESS_TAKEN = 0x6b0a;
/** Hydra's ephemeral program: it owns the cranks a program schedules in the rollup. */
export const HYDRA_EPHEMERAL_PROGRAM_ID = address("eHyd5BU8QffvHi4GnXwxrK4WpS7pM2x9UGKHBWii7mf");

/** A fresh nonce: 8 random bytes, never all zeros (programs keep zeros for "not made yet"). */
export function newNonce(): Uint8Array {
  for (;;) {
    const nonce = crypto.getRandomValues(new Uint8Array(NONCE_SIZE));
    if (nonce.some((byte) => byte !== 0)) return nonce;
  }
}

/** `per::crank::nonce_seed`: the 32-byte `base` with its last 8 bytes replaced by `nonce`. */
export function crankSeed(base: ReadonlyUint8Array, nonce: ReadonlyUint8Array): Uint8Array {
  if (base.length !== 32) throw new RangeError(`a crank seed is 32 bytes, not ${base.length}`);
  if (nonce.length !== NONCE_SIZE) throw new RangeError(`a nonce is ${NONCE_SIZE} bytes, not ${nonce.length}`);
  const seed = Uint8Array.from(base);
  seed.set(nonce, 32 - NONCE_SIZE);
  return seed;
}

/** The crank `per::crank::schedule` makes for `sponsor` and `seed`: `["crank", sponsor, seed]` under Hydra. */
export const crankPda = (sponsor: Address, seed: ReadonlyUint8Array) => pda(HYDRA_EPHEMERAL_PROGRAM_ID, ["crank", addressBytes(sponsor), seed]);

/**
 * Runs `attempt` (build and send the creating transaction) with a fresh
 * nonce, and again with another while the program answers `AddressTaken`,
 * at most `tries` times in all. Any other failure is thrown at once. A
 * nonce is never reused: a transaction that failed may have shown it.
 */
export async function withFreshNonce<T>(attempt: (nonce: Uint8Array) => Promise<T>, tries = 3): Promise<T> {
  for (let i = 1; ; i++) {
    try {
      return await attempt(newNonce());
    } catch (error) {
      if (i >= tries || customCode(error) !== ADDRESS_TAKEN) throw error;
    }
  }
}
