// Types for lib.mjs, so a TypeScript script can import "rollup-kit-web/scripts".
import type { Address, Instruction, KeyPairSigner, Rpc, SolanaRpcApi, TransactionSigner } from "@solana/kit";

export declare const CLUSTERS: Record<string, string>;

export interface Options {
  /** False means a dry run. */
  send: boolean;
  l1: string;
  er: string;
  keypair: string;
  /** Unset means local mode. */
  validator: string | undefined;
  get(name: string): string | undefined;
  has(name: string): boolean;
}

export declare function options<S extends Record<string, string | undefined> = Record<never, never>>(
  spec?: S,
  argv?: readonly string[],
  env?: Record<string, string | undefined>,
): Options & { [K in keyof S]: string | S[K] };

export declare function loadSigner(path: string): Promise<KeyPairSigner>;
export declare function devnetOnly(o: { send: boolean }, l1: Rpc<SolanaRpcApi>): Promise<void>;
export declare function rpcFor(url: string): Rpc<SolanaRpcApi>;
export declare function attach(instruction: Instruction, signers: readonly TransactionSigner[]): Instruction;

export interface Sent {
  signature: string;
  ms: number;
  fee: number | null;
}

/** What a failed `send` throws. */
export interface SendError extends Error {
  signature: string;
  /** The transaction error as the RPC decoded it; null when it never confirmed. */
  err: unknown;
  /** The custom program error code, or null. */
  code: number | null;
  logs: string[];
}

/** Sends, or in a dry run prints and returns null. Throws a `SendError`. `logsFrom` is read for the logs when `rpc` returns none (a private rollup's door). */
export declare function send(
  o: { send: boolean },
  rpc: Rpc<SolanaRpcApi>,
  label: string,
  instructions: readonly Instruction[],
  payer: TransactionSigner | null,
  extra?: readonly TransactionSigner[],
  log?: (line: string) => void,
  logsFrom?: Rpc<SolanaRpcApi> | null,
): Promise<Sent | null>;

/** A transaction as `rpc` returns it (versions up to 1, else 0), waiting up to 2 s for it to show; null if it does not. */
export declare function fetchTx(rpc: Rpc<SolanaRpcApi>, signature: string): Promise<{ meta?: { fee?: bigint; logMessages?: readonly string[] | null } | null } | null>;

/** The custom program error code of a failure (a thrown `SendError`, a transaction error or text), or null. */
export declare function customCode(failure: unknown): number | null;

/** Creates an SPL mint with `payer` as mint authority; returns its address. */
export declare function createMint(o: { send: boolean }, rpc: Rpc<SolanaRpcApi>, payer: TransactionSigner, decimals: number, log?: (line: string) => void): Promise<Address>;
/** Creates `owner`'s associated token account if needed; returns its address. */
export declare function createTokenAccount(o: { send: boolean }, rpc: Rpc<SolanaRpcApi>, payer: TransactionSigner, owner: Address, mint: Address, log?: (line: string) => void): Promise<Address>;
/** Mints to `owner`'s associated token account, creating it if needed; returns its address. */
export declare function mintTo(
  o: { send: boolean },
  rpc: Rpc<SolanaRpcApi>,
  authority: TransactionSigner,
  mint: Address,
  owner: Address,
  amount: bigint | number | string,
  log?: (line: string) => void,
): Promise<Address>;

/** Logs in to a private rollup's front door with `signer`'s key; returns the token for `${door}/?token=`. */
export declare function login(door: string, signer: KeyPairSigner): Promise<string>;
export declare function accountBytes(rpc: Rpc<SolanaRpcApi>, account: Address): Promise<{ owner: Address; lamports: bigint; data: Uint8Array } | null>;
export declare function loadJson(path: string): unknown;
export declare function banner(o: Options, what: string, log?: (line: string) => void): void;
