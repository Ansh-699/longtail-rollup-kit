/**
 * Relayed transactions: the fee payer is not the wallet that acts. The app
 * builds a transaction a relayer pays for and has the wallet sign its part
 * (`signForRelay`); the relay looks at what it is asked to pay for
 * (`decodeRelayRequest`), decides by its own rules, adds its signature
 * (`coSign`) and sends it (`sendSigned`). How the bytes travel between the
 * two is the product's business.
 */
import {
  AccountRole,
  getCompiledTransactionMessageDecoder,
  getPublicKeyFromAddress,
  getTransactionDecoder,
  getTransactionEncoder,
  partiallySignTransaction,
  verifySignature,
  type Address,
  type Instruction,
  type KeyPairSigner,
  type Rpc,
  type SolanaRpcApi,
} from "@solana/kit";
import { buildTransaction, TxFailure, type SigningWallet, type SolanaChain } from "./execute.js";

/**
 * The app's half: a transaction `feePayer` (the relayer) pays for, with
 * `wallet`'s signature on it and the relayer's still missing. Throws when
 * the wallet hands the bytes back without signing.
 */
export async function signForRelay(rpc: Rpc<SolanaRpcApi>, wallet: SigningWallet, feePayer: string, instructions: readonly Instruction[], chain: SolanaChain = "solana:devnet"): Promise<Uint8Array> {
  if (!wallet.address) throw new TxFailure("The wallet is not ready to sign yet.");
  const signed = await wallet.signTransaction(await buildTransaction(rpc, feePayer, instructions), chain);
  if (!(await decodeRelayRequest(signed)).signed.includes(wallet.address as Address)) throw new TxFailure("The wallet did not sign the transaction.");
  return signed;
}

/** What a transaction asks its fee payer to pay for. */
export interface RelayRequest {
  feePayer: Address;
  /** Every account that must sign, the fee payer first. */
  signers: Address[];
  /** The signers whose valid signature is already on the transaction. */
  signed: Address[];
  /**
   * Each instruction with its accounts. A role is the account's role in
   * the whole transaction: an account one instruction only reads is
   * writable here if another instruction writes it.
   */
  instructions: Instruction[];
}

/**
 * The relay's first step: what `wire` (a serialized transaction) would do,
 * read before the relayer's key is touched. Throws on bytes that are not a
 * transaction and on address lookup tables, which could put any account
 * behind an index.
 */
export async function decodeRelayRequest(wire: Uint8Array): Promise<RelayRequest> {
  const transaction = getTransactionDecoder().decode(wire);
  const message = getCompiledTransactionMessageDecoder().decode(transaction.messageBytes);
  // @solana/kit 8 also decodes version 1 messages, which carry no instruction list.
  if (!("instructions" in message)) throw new Error("Only legacy and version 0 transactions are accepted.");
  if ("addressTableLookups" in message && (message.addressTableLookups?.length ?? 0) > 0) throw new Error("Address lookup tables are not accepted.");
  const accounts = message.staticAccounts;
  const { numSignerAccounts, numReadonlySignerAccounts, numReadonlyNonSignerAccounts } = message.header;
  const role = (index: number) => {
    if (index < numSignerAccounts) return index < numSignerAccounts - numReadonlySignerAccounts ? AccountRole.WRITABLE_SIGNER : AccountRole.READONLY_SIGNER;
    return index < accounts.length - numReadonlyNonSignerAccounts ? AccountRole.WRITABLE : AccountRole.READONLY;
  };
  const signed: Address[] = [];
  for (const [signer, signature] of Object.entries(transaction.signatures) as [Address, Uint8Array | null][]) {
    if (signature && (await verifySignature(await getPublicKeyFromAddress(signer), signature as never, transaction.messageBytes))) signed.push(signer);
  }
  return {
    feePayer: accounts[0],
    signers: accounts.slice(0, numSignerAccounts),
    signed,
    instructions: message.instructions.map((ix) => ({
      programAddress: accounts[ix.programAddressIndex],
      accounts: (ix.accountIndices ?? []).map((index) => ({ address: accounts[index], role: role(index) })),
      data: ix.data ?? new Uint8Array(),
    })),
  };
}

/**
 * The relay's last step before sending: adds `relayer`'s signature to
 * `wire`. Throws unless the relayer is one of its signers and the
 * transaction is fully signed afterwards.
 */
export async function coSign(wire: Uint8Array, relayer: KeyPairSigner): Promise<Uint8Array> {
  const transaction = getTransactionDecoder().decode(wire);
  if (!(relayer.address in transaction.signatures)) throw new TxFailure("The relayer is not a signer of this transaction.");
  const signed = await partiallySignTransaction([relayer.keyPair], transaction);
  const missing = Object.entries(signed.signatures)
    .filter(([, signature]) => !signature)
    .map(([signer]) => signer);
  if (missing.length) throw new TxFailure(`The transaction is not signed by ${missing.join(", ")}.`);
  return new Uint8Array(getTransactionEncoder().encode(signed));
}
