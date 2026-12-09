import { afterEach, describe, expect, it, vi } from "vitest";

import { buildTransaction, execute, KIT_ERRORS, programError, sendSigned, TxFailure } from "../src/index.js";

afterEach(() => vi.useRealTimers());

const WALLET = "BVX6PY3KWr9W3tdfjFbagugwt5gpSZVTJeWK3zvLsWGg";
const wallet = { address: WALLET, signTransaction: async (bytes: Uint8Array) => bytes };

/** A fake RPC: `statuses(poll)` is the signature status the `poll`-th poll sees. */
function fakeRpc(statuses: (poll: number) => unknown, logs: string[] = []) {
  const sent: string[] = [];
  let polls = 0;
  const rpc = {
    getLatestBlockhash: () => ({ send: async () => ({ value: { blockhash: "11111111111111111111111111111111", lastValidBlockHeight: 1n } }) }),
    sendTransaction: (wire: string) => ({ send: async () => (sent.push(wire), "signature") }),
    getSignatureStatuses: () => ({ send: async () => ({ value: [statuses((polls += 1))] }) }),
    getTransaction: () => ({ send: async () => ({ meta: { logMessages: logs } }) }),
  };
  return { rpc: rpc as never, sent, polls: () => polls };
}

describe("execute", () => {
  it("builds a version 0 transaction paid by the wallet", async () => {
    const { rpc } = fakeRpc(() => null);
    const bytes = await buildTransaction(rpc, WALLET, []);
    // One signature slot (empty), then the message with the v0 prefix.
    expect(bytes[0]).toBe(1);
    expect(Array.from(bytes.subarray(1, 65))).toEqual(new Array(64).fill(0));
    expect(bytes[65]).toBe(0x80);
  });

  it("sends the same signed transaction again while the cluster has not seen it", async () => {
    vi.useFakeTimers();
    // Unseen for the first 30 polls (3 s), then confirmed.
    const { rpc, sent } = fakeRpc((poll) => (poll > 30 ? { err: null, confirmationStatus: "confirmed" } : null));
    const done = execute(rpc, wallet, []);
    await vi.advanceTimersByTimeAsync(4_000);
    await expect(done).resolves.toMatchObject({ signature: "signature" });
    expect(sent).toHaveLength(2);
    expect(sent[1]).toBe(sent[0]);
  });

  it("passes the chain to the wallet and returns as soon as the transaction is confirmed", async () => {
    const chains: (string | undefined)[] = [];
    const { rpc, sent, polls } = fakeRpc(() => ({ err: null, confirmationStatus: "finalized" }));
    const signer = { address: WALLET, signTransaction: async (bytes: Uint8Array, chain?: string) => (chains.push(chain), bytes) };
    await execute(rpc, signer, [], { chain: "solana:mainnet" });
    await execute(rpc, signer, []);
    expect(chains).toEqual(["solana:mainnet", "solana:devnet"]);
    expect([sent.length, polls()]).toEqual([2, 2]);
  });

  it("explains a failed transaction from its error, then from its logs", async () => {
    const explain = (failure: unknown) => programError(failure, KIT_ERRORS)?.message ?? null;
    const fromError = fakeRpc(() => ({ err: { InstructionError: [0, { Custom: 0x6b04 }] } }));
    await expect(execute(fromError.rpc, wallet, [], { explain })).rejects.toThrow("This key may not do that.");

    const fromLogs = fakeRpc(() => ({ err: "opaque" }), ["Program log: custom program error: 0x6b01"]);
    const failure = await execute(fromLogs.rpc, wallet, [], { explain }).catch((e) => e);
    expect(failure).toBeInstanceOf(TxFailure);
    expect(failure.message).toBe("An account in the request is wrong or not ready yet.");
    expect(failure.signature).toBe("signature");

    const unknown = fakeRpc(() => ({ err: { InstructionError: [0, { Custom: 1 }] } }));
    await expect(execute(unknown.rpc, wallet, [], { explain })).rejects.toThrow('The transaction failed: {"InstructionError":[0,{"Custom":1}]}');
  });

  it("gives up after the timeout and says so", async () => {
    vi.useFakeTimers();
    const { rpc } = fakeRpc(() => null);
    const done = execute(rpc, wallet, [], { timeoutMs: 2_000 }).catch((e) => e);
    await vi.advanceTimersByTimeAsync(2_500);
    const failure = await done;
    expect(failure).toBeInstanceOf(TxFailure);
    expect(failure.message).toBe("The transaction was not confirmed within 2 seconds.");
  });

  it("sends bytes that are already signed, with the same resend and failure handling", async () => {
    vi.useFakeTimers();
    const bytes = Uint8Array.of(1, 2, 3);
    const { rpc, sent } = fakeRpc((poll) => (poll > 30 ? { err: null, confirmationStatus: "confirmed" } : null));
    const done = sendSigned(rpc, bytes);
    await vi.advanceTimersByTimeAsync(4_000);
    await expect(done).resolves.toMatchObject({ signature: "signature" });
    expect(sent).toEqual([btoa(String.fromCharCode(1, 2, 3)), btoa(String.fromCharCode(1, 2, 3))]);

    const explain = (failure: unknown) => programError(failure, KIT_ERRORS)?.message ?? null;
    const failing = fakeRpc(() => ({ err: { InstructionError: [0, { Custom: 0x6b04 }] } }));
    await expect(sendSigned(failing.rpc, bytes, { explain })).rejects.toThrow("This key may not do that.");
    const never = fakeRpc(() => null);
    const late = sendSigned(never.rpc, bytes, { timeoutMs: 1_000 }).catch((e) => e);
    await vi.advanceTimersByTimeAsync(1_500);
    expect((await late).message).toBe("The transaction was not confirmed within 1 seconds.");
  });

  it("does not ask a wallet that is not ready", async () => {
    const { rpc, sent } = fakeRpc(() => null);
    await expect(execute(rpc, { address: null, signTransaction: async (b: Uint8Array) => b }, [])).rejects.toThrow("not ready");
    expect(sent).toHaveLength(0);
  });
});
