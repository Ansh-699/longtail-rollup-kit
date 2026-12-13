import { AccountRole, address, generateKeyPairSigner, getTransactionDecoder, signatureBytes, verifySignature } from "@solana/kit";
import { describe, expect, it, vi } from "vitest";

import {
  actor,
  buildTransaction,
  createSession,
  embeddedSolanaWallet,
  keyPairSigner,
  METHOD_NOT_FOUND,
  mobileWalletSender,
  mobileWalletSigner,
  noSigner,
  privySigner,
  sessionActive,
  sessionPda,
  sessionSigner,
  walletStandardSigner,
  type MobileWallet,
} from "../src/index.js";

const W = address("BVX6PY3KWr9W3tdfjFbagugwt5gpSZVTJeWK3zvLsWGg");
const PROGRAM = address("8hi2DusGxPHnQUH57xNrPMhZESvauFQz8HBexFS5jtxX");
const rpc = { getLatestBlockhash: () => ({ send: async () => ({ value: { blockhash: "11111111111111111111111111111111", lastValidBlockHeight: 1n } }) }) } as never;

describe("signer adapters", () => {
  it("a key pair signs the transaction it is the fee payer of", async () => {
    const signer = await generateKeyPairSigner();
    const wallet = keyPairSigner(signer);
    expect(wallet.address).toBe(signer.address);
    const unsigned = await buildTransaction(rpc, signer.address, []);
    const signed = getTransactionDecoder().decode(await wallet.signTransaction(unsigned));
    const signature = signed.signatures[signer.address];
    expect(signature).toBeTruthy();
    expect(await verifySignature(signer.keyPair.publicKey, signatureBytes(signature!), signed.messageBytes)).toBe(true);
  });

  it("a key pair signs its own part of a transaction someone else pays for", async () => {
    const [payer, signer] = [await generateKeyPairSigner(), await generateKeyPairSigner()];
    const act = { programAddress: PROGRAM, accounts: [{ address: signer.address, role: AccountRole.READONLY_SIGNER }] };
    const unsigned = await buildTransaction(rpc, payer.address, [act]);
    const partly = getTransactionDecoder().decode(await keyPairSigner(signer).signTransaction(unsigned));
    expect(partly.signatures[payer.address]).toBeNull();
    expect(await verifySignature(signer.keyPair.publicKey, signatureBytes(partly.signatures[signer.address]!), partly.messageBytes)).toBe(true);
    // A key that has no part in the transaction cannot sign it.
    const outsider = await generateKeyPairSigner();
    await expect(keyPairSigner(outsider).signTransaction(unsigned)).rejects.toThrow();
  });

  it("selects the linked embedded Solana wallet even when an extension exposes the same address", () => {
    const account = { type: "wallet", address: W, chainType: "solana", walletClientType: "privy" };
    const embedded = { address: W, standardWallet: { isPrivyWallet: true } };
    const others = [{ address: W, standardWallet: {} }, { ...embedded, address: "previous" }];
    expect(embeddedSolanaWallet([account], [...others, embedded])).toBe(embedded);
    expect(embeddedSolanaWallet([account], others)).toBeUndefined();
    expect(embeddedSolanaWallet([{ ...account, chainType: "ethereum" }], [embedded])).toBeUndefined();
    expect(embeddedSolanaWallet(undefined, [embedded])).toBeUndefined();
  });

  it("Privy: signs with the given wallet and chain, and has no address without one", async () => {
    const sign = vi.fn(async () => ({ signedTransaction: Uint8Array.of(9) }));
    const privyWallet = { address: W, kind: "embedded" };
    const wallet = privySigner(sign, privyWallet);
    expect(wallet.address).toBe(W);
    expect(await wallet.signTransaction(Uint8Array.of(1), "solana:mainnet")).toEqual(Uint8Array.of(9));
    expect(sign).toHaveBeenCalledWith({ transaction: Uint8Array.of(1), wallet: privyWallet, chain: "solana:mainnet" });
    await expect(wallet.signTransaction(new Uint8Array(0))).rejects.toThrow("Empty transaction");
    const empty = privySigner(async () => ({ signedTransaction: new Uint8Array(0) }), privyWallet);
    await expect(empty.signTransaction(Uint8Array.of(1))).rejects.toThrow("empty signed transaction");

    const none = privySigner(sign, null);
    expect(none.address).toBeNull();
    await expect(none.signTransaction(Uint8Array.of(1))).rejects.toThrow("No wallet selected");
    expect(noSigner.address).toBeNull();
  });

  it("Wallet Standard: signs through solana:signTransaction with the connected account", async () => {
    const signTransaction = vi.fn(async () => [{ signedTransaction: Uint8Array.of(7) }]);
    const account = { address: W };
    const browserWallet = { name: "Phantom", features: { "solana:signTransaction": { signTransaction } } };
    const wallet = walletStandardSigner(browserWallet, account);
    expect(wallet.address).toBe(W);
    expect(await wallet.signTransaction(Uint8Array.of(1))).toEqual(Uint8Array.of(7));
    expect(signTransaction).toHaveBeenCalledWith({ account, transaction: Uint8Array.of(1), chain: "solana:devnet" });

    expect(walletStandardSigner(browserWallet, null).address).toBeNull();
    expect(walletStandardSigner({ name: "ReadOnly", features: {} }, account).address).toBeNull();
    const silent = walletStandardSigner({ name: "Quiet", features: { "solana:signTransaction": { signTransaction: async () => [] } } }, account);
    await expect(silent.signTransaction(Uint8Array.of(1))).rejects.toThrow("Quiet returned no signed transaction");
  });

  it("Mobile Wallet Adapter: authorizes, signs base64 payloads and remembers the token", async () => {
    const calls: unknown[] = [];
    const phone: MobileWallet = {
      authorize: async (input) => (calls.push(["authorize", input]), { auth_token: "token-2", accounts: [{ address: "ignored" }] }),
      signTransactions: async (input) => (calls.push(["sign", input]), { signed_payloads: [btoa(String.fromCharCode(5, 6))] }),
    };
    const tokens: string[] = [];
    const wallet = mobileWalletSigner({
      transact: (callback) => callback(phone),
      address: W,
      identity: { name: "Chit" },
      authToken: "token-1",
      onAuthToken: (token) => tokens.push(token),
    });
    expect(wallet.address).toBe(W);
    expect(await wallet.signTransaction(Uint8Array.of(1, 2, 3), "solana:mainnet")).toEqual(Uint8Array.of(5, 6));
    expect(calls).toEqual([
      ["authorize", { identity: { name: "Chit" }, chain: "solana:mainnet", auth_token: "token-1" }],
      ["sign", { payloads: [btoa(String.fromCharCode(1, 2, 3))] }],
    ]);
    // The next signature reuses the token the wallet just issued.
    await wallet.signTransaction(Uint8Array.of(1));
    expect(calls[2]).toEqual(["authorize", { identity: { name: "Chit" }, chain: "solana:devnet", auth_token: "token-2" }]);
    expect(tokens).toEqual(["token-2", "token-2"]);
  });

  it("Mobile Wallet Adapter: signs and sends from the slot given, the signature back as bytes", async () => {
    const calls: unknown[] = [];
    const phone: MobileWallet = {
      authorize: async (input) => (calls.push(["authorize", input]), { auth_token: "token-3", accounts: [{ address: "ignored" }] }),
      signTransactions: async () => Promise.reject(new Error("sign-only refused")),
      signAndSendTransactions: async (input) => (calls.push(["send", input]), { signatures: [btoa(String.fromCharCode(...new Array(64).fill(4)))] }),
    };
    const sender = mobileWalletSender({ transact: (callback) => callback(phone), address: W, identity: { name: "Chit" } });
    expect(sender.address).toBe(W);
    const signature = await sender.signAndSendTransaction(Uint8Array.of(1, 2, 3), { minContextSlot: 77n, chain: "solana:mainnet" });
    expect(signature).toEqual(new Uint8Array(64).fill(4));
    expect(calls).toEqual([
      ["authorize", { identity: { name: "Chit" }, chain: "solana:mainnet", auth_token: undefined }],
      ["send", { payloads: [btoa(String.fromCharCode(1, 2, 3))], options: { min_context_slot: 77 } }],
    ]);
    // A wallet without the method answers as the protocol's "method not found".
    const old = mobileWalletSender({ transact: (callback) => callback({ ...phone, signAndSendTransactions: undefined }), address: W, identity: {} });
    await expect(old.signAndSendTransaction(Uint8Array.of(1), { minContextSlot: 1n, chain: "solana:devnet" })).rejects.toMatchObject({ code: METHOD_NOT_FOUND });
  });
});

describe("session keys", () => {
  it("creates a key bound to the owner by the session PDA", async () => {
    const session = await createSession(PROGRAM, W, 3_600, 1_000_000);
    expect(session.owner).toBe(W);
    expect(session.expiresAt).toBe(1_003_600);
    expect(session.pda).toBe(await sessionPda(PROGRAM, W, session.key.address));
    expect(session.key.address).not.toBe(W);
    // The private key cannot be exported from the browser.
    expect(session.key.keyPair.privateKey.extractable).toBe(false);
    expect(sessionSigner(session).address).toBe(session.key.address);
  });

  it("is used only for its owner and only while it has time to spare", async () => {
    const session = await createSession(PROGRAM, W, 3_600, 1_000_000);
    expect(sessionActive(session, W, 1_000_000)).toBe(true);
    expect(sessionActive(session, W, 1_003_539)).toBe(true);
    // Inside the last minute an instruction could land after expiry.
    expect(sessionActive(session, W, 1_003_540)).toBe(false);
    expect(sessionActive(session, PROGRAM, 1_000_000)).toBe(false);
    expect(sessionActive(null, W, 1_000_000)).toBe(false);

    expect(actor(W, session, 1_000_000)).toEqual({ signer: session.key.address, owner: W, session: session.pda });
    expect(actor(W, session, 1_003_600)).toEqual({ signer: W, owner: W });
    expect(actor(W, null, 1_000_000)).toEqual({ signer: W, owner: W });
  });
});
