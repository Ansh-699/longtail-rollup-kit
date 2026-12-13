/**
 * Adapters from the three wallet interfaces the products use to one
 * `SigningWallet`. Each takes the wallet library's own object, typed
 * structurally, so this package depends on none of them.
 */
import { getTransactionDecoder, getTransactionEncoder, partiallySignTransaction, type KeyPairSigner } from "@solana/kit";
import type { SendingWallet, SigningWallet, SolanaChain } from "./execute.js";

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

type LinkedAccount = { type: string; address?: string; chainType?: string; walletClientType?: string };

/** An extension may be first, or expose the same address as the embedded wallet. */
export function embeddedSolanaWallet<W extends { address: string; standardWallet: object }>(
  linked: readonly LinkedAccount[] | undefined,
  wallets: readonly W[],
): W | undefined {
  const account = linked?.find(a => a.type === "wallet" && a.chainType === "solana" && a.walletClientType === "privy");
  if (!account?.address) return undefined;
  return wallets.find(w => w.address === account.address && w.standardWallet &&
    "isPrivyWallet" in w.standardWallet && w.standardWallet.isPrivyWallet === true);
}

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
  /** Required of every wallet since Mobile Wallet Adapter 2.0; signatures come back base64. */
  signAndSendTransactions?(input: { payloads: string[]; options?: { min_context_slot?: number } }): Promise<{ signatures: string[] }>;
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

/** One wallet session: authorize (silently, when the token is still good), then `act`. */
function mobileSession(options: MobileWalletOptions) {
  let authToken = options.authToken;
  return <T>(chain: string, act: (wallet: MobileWallet) => Promise<T>) =>
    options.transact(async (wallet) => {
      const authorized = await wallet.authorize({ identity: options.identity, chain, auth_token: authToken });
      authToken = authorized.auth_token;
      options.onAuthToken?.(authorized.auth_token);
      return act(wallet);
    });
}

/**
 * A phone wallet over Mobile Wallet Adapter (Seeker, Saga, any Android
 * wallet) that signs only. Each signature opens one wallet session:
 * authorize (silently, when the token is still good), then sign. Signing
 * alone is optional for a Mobile Wallet Adapter 2.0 wallet: prefer
 * `mobileWalletSender`. Not exercised on a device yet.
 */
export function mobileWalletSigner(options: MobileWalletOptions): SigningWallet {
  const session = mobileSession(options);
  return {
    address: options.address,
    signTransaction: (transaction, chain = "solana:devnet") =>
      session(chain, async (wallet) => {
        const { signed_payloads } = await wallet.signTransactions({ payloads: [toBase64(transaction)] });
        if (!signed_payloads[0]) throw new Error("The wallet returned no signed transaction");
        return fromBase64(signed_payloads[0]);
      }),
  };
}

/**
 * A phone wallet over Mobile Wallet Adapter that signs and sends, the
 * method every 2.0 wallet offers (the Seeker's may refuse sign-only): for
 * `sendWithWallet`. A wallet without it answers `METHOD_NOT_FOUND`. Not
 * exercised on a device yet.
 */
export function mobileWalletSender(options: MobileWalletOptions): SendingWallet {
  const session = mobileSession(options);
  return {
    address: options.address,
    signAndSendTransaction: (transaction, { minContextSlot, chain }) =>
      session(chain, async (wallet) => {
        if (!wallet.signAndSendTransactions) throw Object.assign(new Error("The wallet has no sign-and-send"), { code: -32601 });
        const { signatures } = await wallet.signAndSendTransactions({ payloads: [toBase64(transaction)], options: { min_context_slot: Number(minContextSlot) } });
        if (!signatures[0]) throw new Error("The wallet returned no signature");
        return fromBase64(signatures[0]);
      }),
  };
}
