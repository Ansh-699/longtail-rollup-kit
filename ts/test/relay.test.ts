import { AccountRole, address, generateKeyPairSigner, getTransactionDecoder, type Instruction, type KeyPairSigner } from "@solana/kit";
import { beforeAll, describe, expect, it } from "vitest";

import { buildTransaction, coSign, computeUnitLimit, decodeRelayRequest, keyPairSigner, r, rs, sendSigned, signForRelay, transferInstruction, TxFailure, w, ws } from "../src/index.js";

const PROGRAM = address("8hi2DusGxPHnQUH57xNrPMhZESvauFQz8HBexFS5jtxX");
const OTHER = address("BVX6PY3KWr9W3tdfjFbagugwt5gpSZVTJeWK3zvLsWGg");
const rpc = { getLatestBlockhash: () => ({ send: async () => ({ value: { blockhash: "11111111111111111111111111111111", lastValidBlockHeight: 1n } }) }) } as never;

let relayer: KeyPairSigner;
let user: KeyPairSigner;
let stranger: KeyPairSigner;
let open: Instruction;

beforeAll(async () => {
  [relayer, user, stranger] = await Promise.all([generateKeyPairSigner(), generateKeyPairSigner(), generateKeyPairSigner()]);
  // The relayer pays the rent, the user signs as owner.
  open = { programAddress: PROGRAM, accounts: [ws(relayer.address), rs(user.address), w(OTHER), r(PROGRAM)], data: Uint8Array.of(4, 1, 2) };
});

describe("a relayed transaction", () => {
  it("is signed by the wallet first and completed by the relayer", async () => {
    const partly = await signForRelay(rpc, keyPairSigner(user), relayer.address, [computeUnitLimit(90_000), open]);
    const request = await decodeRelayRequest(partly);
    expect(request.feePayer).toBe(relayer.address);
    expect(request.signers).toEqual([relayer.address, user.address]);
    expect(request.signed).toEqual([user.address]);
    expect(request.instructions).toHaveLength(2);
    expect(request.instructions[0]).toEqual(computeUnitLimit(90_000));
    // The program's instruction as it was built, roles included.
    expect(request.instructions[1]).toEqual(open);

    const complete = await coSign(partly, relayer);
    expect((await decodeRelayRequest(complete)).signed).toEqual([relayer.address, user.address]);
    // Only the relayer's slot changed.
    const [before, after] = [partly, complete].map((bytes) => getTransactionDecoder().decode(bytes));
    expect(after.messageBytes).toEqual(before.messageBytes);
    expect(after.signatures[user.address]).toEqual(before.signatures[user.address]);
    expect(before.signatures[relayer.address]).toBeNull();
  });

  it("is refused by the relay's own key when someone has not signed", async () => {
    const unsigned = await buildTransaction(rpc, relayer.address, [open]);
    expect((await decodeRelayRequest(unsigned)).signed).toEqual([]);
    await expect(coSign(unsigned, relayer)).rejects.toThrow(`not signed by ${user.address}`);
    await expect(coSign(unsigned, relayer)).rejects.toBeInstanceOf(TxFailure);
    // A relayer that is not part of the transaction cannot be made to sign it.
    const partly = await signForRelay(rpc, keyPairSigner(user), relayer.address, [open]);
    await expect(coSign(partly, stranger)).rejects.toThrow("not a signer");
  });

  it("does not count a signature that does not verify", async () => {
    const partly = await signForRelay(rpc, keyPairSigner(user), relayer.address, [open]);
    const forged = partly.slice();
    // Signature slots follow the count byte: the relayer's, then the user's.
    forged[1 + 64 + 5] ^= 1;
    expect((await decodeRelayRequest(forged)).signed).toEqual([]);
    // A transaction signed for other instructions does not carry over.
    const other = await signForRelay(rpc, keyPairSigner(user), relayer.address, [{ ...open, data: Uint8Array.of(9) }]);
    const spliced = partly.slice();
    spliced.set(other.subarray(65, 129), 65);
    expect((await decodeRelayRequest(spliced)).signed).toEqual([]);
  });

  it("shows the relay every account's role in the whole transaction", async () => {
    // The user only reads OTHER in one instruction and writes it in the next.
    const read: Instruction = { programAddress: PROGRAM, accounts: [rs(user.address), r(OTHER)], data: Uint8Array.of(1) };
    const drain = transferInstruction(relayer.address, user.address, 5);
    const request = await decodeRelayRequest(await signForRelay(rpc, keyPairSigner(user), relayer.address, [read, open, drain]));
    expect(request.instructions[0].accounts).toEqual([{ address: user.address, role: AccountRole.WRITABLE_SIGNER }, w(OTHER)]);
    expect(request.instructions[2]).toEqual({ ...drain, accounts: [ws(relayer.address), ws(user.address)] });
    expect(request.instructions[2].programAddress).toBe("11111111111111111111111111111111");
  });

  it("refuses what is not a transaction, and a wallet that does not sign", async () => {
    await expect(decodeRelayRequest(Uint8Array.of(1, 2, 3))).rejects.toThrow();
    await expect(coSign(Uint8Array.of(1, 2, 3), relayer)).rejects.toThrow();
    const lazy = { address: user.address, signTransaction: async (bytes: Uint8Array) => bytes };
    await expect(signForRelay(rpc, lazy, relayer.address, [open])).rejects.toThrow("did not sign");
    const notReady = { address: null, signTransaction: async (bytes: Uint8Array) => bytes };
    await expect(signForRelay(rpc, notReady, relayer.address, [open])).rejects.toThrow("not ready");
    // A wallet that signs for an address it does not hold fools nobody.
    const wrongKey = { address: user.address, signTransaction: keyPairSigner(stranger).signTransaction };
    await expect(signForRelay(rpc, wrongKey, relayer.address, [open])).rejects.toThrow();
  });

  it("passes the chain to the wallet", async () => {
    const chains: (string | undefined)[] = [];
    const signer = keyPairSigner(user);
    const wallet = { address: user.address, signTransaction: (bytes: Uint8Array, chain?: string) => (chains.push(chain), signer.signTransaction(bytes)) };
    await signForRelay(rpc, wallet, relayer.address, [open], "solana:mainnet");
    await signForRelay(rpc, wallet, relayer.address, [open]);
    expect(chains).toEqual(["solana:mainnet", "solana:devnet"]);
  });

  it("is sent and confirmed like any signed transaction", async () => {
    const sent: string[] = [];
    const live = {
      sendTransaction: (wire: string) => ({ send: async () => (sent.push(wire), "relayed-signature") }),
      getSignatureStatuses: () => ({ send: async () => ({ value: [{ err: null, confirmationStatus: "confirmed" }] }) }),
    } as never;
    const complete = await coSign(await signForRelay(rpc, keyPairSigner(user), relayer.address, [open]), relayer);
    const done = await sendSigned(live, complete);
    expect(done.signature).toBe("relayed-signature");
    expect(sent).toEqual([Buffer.from(complete).toString("base64")]);
  });
});
