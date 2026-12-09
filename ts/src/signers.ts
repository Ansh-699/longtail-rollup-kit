/**
 * Adapters from the three wallet interfaces the products use to one
 * `SigningWallet`. Each takes the wallet library's own object, typed
 * structurally, so this package depends on none of them.
 */
import { getTransactionDecoder, getTransactionEncoder, partiallySignTransaction, type KeyPairSigner } from "@solana/kit";
import type { SigningWallet, SolanaChain } from "./execute.js";

/** A wallet that cannot sign: before sign-in, or with no wallet selected. */
export const noSigner: SigningWallet = {
  address: null,
  signTransaction: async () => {
    throw new Error("No wallet selected");
  },
};

/**
 * Signs locally with a key pair (a session key, a script's keypair). It
 * signs its own part and leaves other signers' slots as they are, so it
 * also works on a transaction a relayer pays for.
 */
export function keyPairSigner(signer: KeyPairSigner): SigningWallet {
  return {
    address: signer.address,
    signTransaction: async (bytes) => {
      const signed = await partiallySignTransaction([signer.keyPair], getTransactionDecoder().decode(bytes));
      return new Uint8Array(getTransactionEncoder().encode(signed));
    },
  };
}

/** `signTransaction` of `useSignTransaction()` from `@privy-io/react-auth/solana`. */
export type PrivySignTransaction<W> = (input: { transaction: Uint8Array; wallet: W; chain?: SolanaChain }) => Promise<{ signedTransaction: Uint8Array }>;

/** A Privy wallet (embedded or connected): `sign` is Privy's hook function, `wallet` the Privy wallet object. */
export function privySigner<W extends { address: string }>(sign: PrivySignTransaction<W>, wallet: W | null | undefined): SigningWallet {
  if (!wallet) return noSigner;
  return {
    address: wallet.address,
    signTransaction: async (transaction, chain) => {
      if (!transaction.length) throw new Error("Empty transaction");
      const { signedTransaction } = await sign({ transaction, wallet, chain });
      if (!signedTransaction.length) throw new Error("Privy returned an empty signed transaction");
      return signedTransaction;
    },
  };
}

interface StandardAccount {
  address: string;
}
/** The part of a Wallet Standard wallet this adapter uses. */
export interface StandardWallet<A extends StandardAccount = StandardAccount> {
  name: string;
  features: Record<string, unknown>;
  accounts?: readonly A[];
}
interface SignTransactionFeature<A> {
  signTransaction(...inputs: { account: A; transaction: Uint8Array; chain?: string }[]): Promise<{ signedTransaction: Uint8Array }[]>;
}

/** A browser wallet found through the Wallet Standard (Phantom, Solflare, Backpack), with the account it connected. */
export function walletStandardSigner<A extends StandardAccount>(wallet: StandardWallet<A>, account: A | null | undefined): SigningWallet {
  const feature = wallet.features["solana:signTransaction"] as SignTransactionFeature<A> | undefined;
  if (!account || !feature) return noSigner;
  return {
    address: account.address,
    signTransaction: async (transaction, chain = "solana:devnet") => {
      const [result] = await feature.signTransaction({ account, transaction, chain });
      if (!result?.signedTransaction.length) throw new Error(`${wallet.name} returned no signed transaction`);
      return result.signedTransaction;
    },
  };
}

/** The wallet handle `transact` of `@solana-mobile/mobile-wallet-adapter-protocol` passes to its callback. */
export interface MobileWallet {
  authorize(input: { identity: { name?: string; uri?: string; icon?: string }; chain?: string; auth_token?: string }): Promise<{ auth_token: string; accounts: readonly { address: string }[] }>;
  signTransactions(input: { payloads: string[] }): Promise<{ signed_payloads: string[] }>;
}
export type MobileTransact = <T>(callback: (wallet: MobileWallet) => Promise<T>) => Promise<T>;

export interface MobileWalletOptions {
  /** `transact` from `@solana-mobile/mobile-wallet-adapter-protocol`. */
  transact: MobileTransact;
  /** The wallet's address (base58), known from the first authorization. */
  address: string | null;
  identity: { name?: string; uri?: string; icon?: string };
  /** The token of the last authorization, so the wallet does not ask again. */
  authToken?: string;
  onAuthToken?: (token: string) => void;
}

const toBase64 = (bytes: Uint8Array) => btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
const fromBase64 = (text: string) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

/**
 * A phone wallet over Mobile Wallet Adapter (Seeker, Saga, any Android
 * wallet). Each signature opens one wallet session: authorize (silently,
 * when the token is still good), then sign. Not exercised on a device yet.
 */
export function mobileWalletSigner(options: MobileWalletOptions): SigningWallet {
  let authToken = options.authToken;
  return {
    address: options.address,
    signTransaction: (transaction, chain = "solana:devnet") =>
      options.transact(async (wallet) => {
        const authorized = await wallet.authorize({ identity: options.identity, chain, auth_token: authToken });
        authToken = authorized.auth_token;
        options.onAuthToken?.(authorized.auth_token);
        const { signed_payloads } = await wallet.signTransactions({ payloads: [toBase64(transaction)] });
        if (!signed_payloads[0]) throw new Error("The wallet returned no signed transaction");
        return fromBase64(signed_payloads[0]);
      }),
  };
}
