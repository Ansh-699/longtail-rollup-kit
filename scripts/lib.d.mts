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
export declare function rpcFor(url: string): Rpc<SolanaRpcApi>;
export declare function attach(instruction: Instruction, signers: readonly TransactionSigner[]): Instruction;

export interface Sent {
  signature: string;
  ms: number;
  fee: number | null;
}

/** Sends, or in a dry run prints and returns null. */
export declare function send(
  o: { send: boolean },
  rpc: Rpc<SolanaRpcApi>,
  label: string,
  instructions: readonly Instruction[],
  payer: TransactionSigner | null,
  extra?: readonly TransactionSigner[],
  log?: (line: string) => void,
): Promise<Sent | null>;

export declare function accountBytes(rpc: Rpc<SolanaRpcApi>, account: Address): Promise<{ owner: Address; lamports: bigint; data: Uint8Array } | null>;
export declare function loadJson(path: string): unknown;
export declare function banner(o: Options, what: string, log?: (line: string) => void): void;
