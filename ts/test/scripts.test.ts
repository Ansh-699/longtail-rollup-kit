import { AccountRole, address, generateKeyPairSigner, getCompiledTransactionMessageDecoder, getPublicKeyFromAddress, getTransactionDecoder, signatureBytes, verifySignature, type Address } from "@solana/kit";
import { execFile, execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import { attach, banner, createMint, createTokenAccount, customCode, devnetOnly, fetchTx, mintTo, options, send } from "../../scripts/lib.mjs";
import { ATA_PROGRAM_ID, ataPda, SYSTEM_PROGRAM_ID, TOKEN_PROGRAM_ID } from "../src/index.js";

const PROGRAM = address("8hi2DusGxPHnQUH57xNrPMhZESvauFQz8HBexFS5jtxX");

describe("script helpers", () => {
  it("reads options from flags, then the environment, then defaults", () => {
    const o = options({ amount: "5", label: undefined }, ["--send", "--l1", "localnet", "--amount", "9", "--validator", "V"], { ER_RPC_URL: "http://rollup", KEYPAIR: "~/keys/k.json", HOME: "/home/u" });
    expect(o.send).toBe(true);
    expect(o.l1).toBe("http://127.0.0.1:8899");
    expect(o.er).toBe("http://rollup");
    expect(o.amount).toBe("9");
    expect(o.label).toBeUndefined();
    expect(o.validator).toBe("V");
    expect(o.keypair.endsWith("/keys/k.json")).toBe(true);
    expect(o.keypair.startsWith("~")).toBe(false);

    const defaults = options({ amount: "5" }, [], {});
    expect([defaults.send, defaults.l1, defaults.er, defaults.amount, defaults.validator]).toEqual([false, "https://api.devnet.solana.com", "https://devnet-as.magicblock.app", "5", undefined]);
    // A flag followed by another flag has no value.
    expect(options({}, ["--validator", "--send"], {}).validator).toBeUndefined();
  });

  it("is a dry run unless told to send: it prints and touches no RPC", async () => {
    const lines: string[] = [];
    const rpc = new Proxy({}, { get: () => { throw new Error("a dry run must not call the RPC"); } }) as never;
    const ix = { programAddress: PROGRAM, accounts: [{ address: PROGRAM, role: AccountRole.READONLY }], data: Uint8Array.of(1, 255) };
    const result = await send(options({}, [], {}), rpc, "Init", [ix], null, [], (line: string) => lines.push(line));
    expect(result).toBeNull();
    expect(lines).toEqual(["[dry-run] Init", `  program ${PROGRAM}, 1 accounts, data 01ff`]);

    banner(options({}, [], {}), "counter", (line: string) => lines.push(line));
    expect(lines.at(-1)).toContain("mode local (no delegation)");
    expect(lines.at(-1)).toContain("dry run: pass --send");
  });

  it("guards rehearsals and hides credentials in endpoint paths", async () => {
    const l1 = { getGenesisHash: () => ({ send: async () => "another network" }) } as never;
    await expect(devnetOnly({ send: true }, l1)).rejects.toThrow("Solana devnet");
    await devnetOnly({ send: false }, {} as never);
    const lines: string[] = [];
    banner(options({}, ["--l1", "https://rpc.invalid/private", "--er", "https://tee.invalid/?token=private"], {}), "demo", (line) => lines.push(line));
    expect(lines.join("")).not.toContain("private");
  });

  it("attaches signers only to the accounts that sign", async () => {
    const signer = await generateKeyPairSigner();
    const ix = {
      programAddress: PROGRAM,
      accounts: [
        { address: signer.address, role: AccountRole.WRITABLE_SIGNER },
        { address: signer.address, role: AccountRole.WRITABLE },
        { address: PROGRAM, role: AccountRole.READONLY_SIGNER },
      ],
    };
    const accounts = (attach(ix, [signer]).accounts ?? []) as readonly { signer?: unknown }[];
    expect(accounts[0].signer).toBe(signer);
    expect(accounts[1].signer).toBeUndefined();
    expect(accounts[2].signer).toBeUndefined();
  });

  /** An RPC that confirms whatever it is sent and keeps the wire bytes. */
  function recordingRpc() {
    const sent: Uint8Array[] = [];
    const asked: bigint[] = [];
    const rpc = {
      getLatestBlockhash: () => ({ send: async () => ({ value: { blockhash: "11111111111111111111111111111111", lastValidBlockHeight: 1n } }) }),
      getMinimumBalanceForRentExemption: (size: bigint) => ({ send: async () => (asked.push(size), 2_000_000n) }),
      sendTransaction: (wire: string) => ({ send: async () => (sent.push(new Uint8Array(Buffer.from(wire, "base64"))), "signature") }),
      getSignatureStatuses: () => ({ send: async () => ({ value: [{ err: null, confirmationStatus: "confirmed" }] }) }),
      getTransaction: () => ({ send: async () => ({ meta: { fee: 10_000n, logMessages: [] } }) }),
    };
    return { rpc: rpc as never, sent, asked };
  }

  /** The programs a wire transaction calls, its signers, and whether each signature verifies. */
  async function opened(wire: Uint8Array) {
    const transaction = getTransactionDecoder().decode(wire);
    const message = getCompiledTransactionMessageDecoder().decode(transaction.messageBytes);
    if (!("instructions" in message)) throw new Error("not a legacy or version 0 message");
    const signers = message.staticAccounts.slice(0, message.header.numSignerAccounts);
    const valid = await Promise.all(
      signers.map(async (signer) => {
        const signature = transaction.signatures[signer];
        const key = await getPublicKeyFromAddress(signer);
        return !!signature && verifySignature(key, signatureBytes(signature), transaction.messageBytes);
      }),
    );
    return { signers, valid, programs: message.instructions.map((ix) => message.staticAccounts[ix.programAddressIndex]), data: message.instructions.map((ix) => Array.from(ix.data ?? [])) };
  }
  it("resends identical bytes if the first packet is lost", async () => {
    const payer = await generateKeyPairSigner();
    const { rpc, sent } = recordingRpc();
    const dropped = {
      ...(rpc as object),
      getSignatureStatuses: () => ({ send: async () => ({
        value: [sent.length < 2 ? null : { err: null, confirmationStatus: "confirmed" }],
      }) }),
    };
    const ix = { programAddress: PROGRAM, accounts: [], data: Uint8Array.of(1) };
    await send({ send: true }, dropped as never, "retry", [ix], payer, [], () => {});
    expect(sent).toHaveLength(2);
    expect(sent[1]).toEqual(sent[0]);
  });

  it("creates a mint and mints into a wallet's token account", async () => {
    const [payer, holder] = [await generateKeyPairSigner(), (await generateKeyPairSigner()).address];
    const { rpc, sent, asked } = recordingRpc();
    const lines: string[] = [];
    const log = (line: string) => lines.push(line);
    const o = { send: true };

    const mint: Address = await createMint(o, rpc, payer, 6, log);
    expect(asked).toEqual([82n]);
    let tx = await opened(sent[0]);
    // The payer and the new mint both sign, and both signatures verify.
    expect(tx.signers).toEqual([payer.address, mint]);
    expect(tx.valid).toEqual([true, true]);
    expect(tx.programs).toEqual([SYSTEM_PROGRAM_ID, TOKEN_PROGRAM_ID]);
    // CreateAccount with the rent the cluster named; InitializeMint2 with 6 decimals.
    expect(tx.data[0].slice(0, 12)).toEqual([0, 0, 0, 0, 0x80, 0x84, 0x1e, 0, 0, 0, 0, 0]);
    expect(tx.data[1].slice(0, 2)).toEqual([20, 6]);

    const account = await mintTo(o, rpc, payer, mint, holder, 2_500_000n, log);
    expect(account).toBe(await ataPda(holder, mint));
    tx = await opened(sent[1]);
    expect(tx.signers).toEqual([payer.address]);
    expect(tx.valid).toEqual([true]);
    expect(tx.programs).toEqual([ATA_PROGRAM_ID, TOKEN_PROGRAM_ID]);
    expect(tx.data).toEqual([[1], [7, 0xa0, 0x25, 0x26, 0, 0, 0, 0, 0]]);

    expect(await createTokenAccount(o, rpc, payer, holder, mint, log)).toBe(account);
    tx = await opened(sent[2]);
    expect([tx.programs, tx.data]).toEqual([[ATA_PROGRAM_ID], [[1]]]);
    expect(lines).toHaveLength(3);
    expect(lines[0]).toContain(`create mint ${mint} (6 decimals)`);
  });

  it("a failure gives the code as a number, the signature, and logs from the rollup's own port", async () => {
    const payer = await generateKeyPairSigner();
    // What @solana/kit decodes from a refused transaction: bigints.
    const err = { InstructionError: [0n, { Custom: 28690n }] };
    const rpc = (logMessages: string[]) => ({
      getLatestBlockhash: () => ({ send: async () => ({ value: { blockhash: "11111111111111111111111111111111", lastValidBlockHeight: 1n } }) }),
      sendTransaction: () => ({ send: async () => "signature" }),
      getSignatureStatuses: () => ({ send: async () => ({ value: [{ err, confirmationStatus: "confirmed" }] }) }),
      getTransaction: () => ({ send: async () => ({ meta: { fee: 0n, logMessages } }) }),
    });
    const door = rpc([]) as never;
    const ownPort = rpc(["Program log: refused", "Program X failed: custom program error: 0x7012"]) as never;
    const ix = { programAddress: PROGRAM, accounts: [], data: Uint8Array.of(1) };
    const failure = await send({ send: true }, door, "ER bid", [ix], payer, [], () => {}, ownPort).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(Error);
    const thrown = failure as { message: string; signature: string; code: number; err: unknown; logs: string[] };
    expect(thrown.message).toContain('{"InstructionError":[0,{"Custom":28690}]}');
    expect(thrown.code).toBe(28690);
    expect(thrown.err).toBe(err);
    expect(thrown.signature).toMatch(/^[1-9A-HJ-NP-Za-km-z]{64,88}$/);
    expect(thrown.logs).toEqual(["Program log: refused", "Program X failed: custom program error: 0x7012"]);
    expect(thrown.message).toContain("Program log: refused");
    // Without a fallback the door's empty logs are all there is.
    const bare = (await send({ send: true }, door, "ER bid", [ix], payer, [], () => {}).catch((error: unknown) => error)) as { logs: string[]; code: number };
    expect([bare.logs, bare.code]).toEqual([[], 28690]);

    // customCode reads every shape a caller meets.
    expect(customCode(failure)).toBe(28690);
    expect(customCode(err)).toBe(28690);
    expect(customCode('failed: {"InstructionError":["0",{"Custom":"28685"}]}')).toBe(28685);
    expect(customCode("Program X failed: custom program error: 0x6b04")).toBe(0x6b04);
    expect(customCode({ InstructionError: [0, "InvalidSeeds"] })).toBeNull();
    expect(customCode(null)).toBeNull();
  });

  it("reads a version 1 transaction, and asks an RPC that refuses that for 0", async () => {
    // What an RPC answers for a version 1 transaction, as MagicBlock's committor sends.
    const asked: number[] = [];
    const v1 = (accepts: number[]) => ({
      getTransaction: (_: string, config: { maxSupportedTransactionVersion: number }) => ({
        send: async () => {
          asked.push(config.maxSupportedTransactionVersion);
          if (!accepts.includes(config.maxSupportedTransactionVersion)) throw new Error("Transaction version (1) is not supported by the requesting client");
          return { meta: { fee: 5_000n, logMessages: ["Program log: the action"] } };
        },
      }),
    });
    expect((await fetchTx(v1([1]) as never, "sig"))?.meta?.logMessages).toEqual(["Program log: the action"]);
    expect(asked).toEqual([1]);
    // An RPC that knows only version 0 still answers for a version 0 transaction.
    asked.length = 0;
    expect((await fetchTx(v1([0]) as never, "sig"))?.meta?.fee).toBe(5_000n);
    expect(asked).toEqual([1, 0]);
    // Refused both ways: nothing, at once.
    asked.length = 0;
    expect(await fetchTx(v1([]) as never, "sig")).toBeNull();
    expect(asked).toEqual([1, 0]);
  });

  it("in a dry run the token helpers print and send nothing", async () => {
    const payer = await generateKeyPairSigner();
    const rpc = new Proxy({}, { get: () => { throw new Error("a dry run must not call the RPC"); } }) as never;
    const lines: string[] = [];
    const log = (line: string) => lines.push(line);
    const mint = await createMint({ send: false }, rpc, payer, 9, log);
    const account = await mintTo({ send: false }, rpc, payer, mint, payer.address, 1, log);
    expect(account).toBe(await ataPda(payer.address, mint));
    expect(lines.filter((line) => line.startsWith("[dry-run]"))).toHaveLength(2);
    expect(lines.filter((line) => line.includes(`program ${TOKEN_PROGRAM_ID}`))).toHaveLength(2);
  });
});

describe("secret scan", () => {
  const script = fileURLToPath(new URL("../../scripts/secret-scan.sh", import.meta.url));
  /** Runs the scan over a directory holding `files`; returns its exit code and output. */
  function scan(files: Record<string, string>) {
    const root = mkdtempSync(join(tmpdir(), "secret-scan-"));
    try {
      for (const [path, content] of Object.entries(files)) {
        mkdirSync(join(root, path, ".."), { recursive: true });
        writeFileSync(join(root, path), content);
      }
      return { code: 0, out: execFileSync("bash", [script, root], { encoding: "utf8" }) };
    } catch (error) {
      const failed = error as { status: number; stdout: string };
      return { code: failed.status, out: failed.stdout };
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }
  // The shape of a solana-keygen file, with no key in it.
  const keypair = `[${new Array(64).fill(1).join(",")}]`;

  it("passes a clean tree and skips node_modules at any depth", () => {
    const clean = scan({
      "src/main.ts": "export const x = 1;",
      ".env.example": "COINGECKO_API_KEY=",
      "node_modules/dep/id.json": keypair,
      "app/node_modules/dep/test-keypair.json": keypair,
      "workers/api/node_modules/@scope/dep/fixtures/.env": "KEY=1",
      "target/deploy/program-keypair.json": keypair,
      ".local-rollup/l1/validator-keypair.json": keypair,
    });
    expect(clean.out).toContain("secret-scan: OK");
    expect(clean.code).toBe(0);
  });

  it("still finds a keypair, a key array, an API key and an env file outside them", () => {
    for (const [path, content, says] of [
      ["app/id.json", "[]", "keypair-format file"],
      ["app/keys/deploy-keypair.json", "[]", "keypair-format file"],
      ["app/src/config.ts", `export const KEY = ${keypair};`, "64-byte keypair array"],
      ["services/x/src/main.rs", `const KEY: &str = "CG-${"a1B2".repeat(6)}";`, "API key literal"],
      ["app/.env.local", "KEY=1", "environment file"],
      // A directory that merely starts like one that is skipped.
      ["node_modules_backup/id.json", "[]", "keypair-format file"],
      ["app/target/id.json", "[]", "keypair-format file"],
    ]) {
      const found = scan({ [path]: content });
      expect(found.code, path).toBe(1);
      expect(found.out, path).toContain(says);
      expect(found.out, path).not.toContain("1,1,1,1");
      expect(found.out, path).not.toContain("a1B2a1B2");
    }
  });
});

describe("local-rollup launcher lock", () => {
  const script = fileURLToPath(new URL("../../scripts/local-rollup.sh", import.meta.url));
  /** Runs the launcher with `env`; resolves to its exit code and stderr. Nothing here gets far enough to start a validator. */
  const launch = (env: Record<string, string>) =>
    new Promise<{ code: number; err: string }>((resolve) => {
      execFile("bash", [script, "X=/dev/null", "--", "true"], { env: { ...process.env, ...env } }, (error, _out, err) =>
        resolve({ code: error ? ((error as { code?: number }).code ?? 1) : 0, err }),
      );
    });
  /** Holds the lock for `seconds`; resolves once it is held. */
  const hold = (lock: string, seconds: number) =>
    new Promise<void>((resolve) => {
      const holder = spawn("bash", ["-c", 'exec 9<>"$1"; flock 9; echo held; sleep "$2"', "_", lock, String(seconds)]);
      holder.stdout.once("data", () => resolve());
    });

  it("waits for the run that holds it, names that run, and gives up touching nothing", async () => {
    const root = mkdtempSync(join(tmpdir(), "local-rollup-lock-"));
    const lock = join(root, "lock");
    const env = { LOCAL_ROLLUP_LOCK: lock, LOCAL_ROLLUP_DIR: join(root, "rollup"), LOCAL_ROLLUP_MIN_FREE_GB: "1000000" };
    try {
      writeFileSync(`${lock}.who`, "pid 1 in /elsewhere: the first run");
      await hold(lock, 3);
      const refused = await launch({ ...env, LOCAL_ROLLUP_WAIT: "1" });
      expect(refused.code).toBe(75);
      expect(refused.err).toContain("waiting up to 1 s");
      expect(refused.err).toContain("the first run");
      expect(refused.err).toContain("gave up");
      expect(existsSync(join(root, "rollup")), "nothing touched").toBe(false);

      // Waiting long enough, it takes the lock once the first run lets go,
      // and only then reaches its own checks (here the free-space guard,
      // which has its own exit code). It names no holder once it is gone.
      await hold(lock, 1);
      const waited = await launch({ ...env, LOCAL_ROLLUP_WAIT: "20" });
      expect(waited.err).toContain("got the lock after");
      expect(waited.err).toContain("needs 1000000 GB free");
      expect(waited.code).toBe(73);
      expect(existsSync(`${lock}.who`), "the holder's name goes with it").toBe(false);

      // A free lock is taken at once, past the ticket of a caller that died.
      writeFileSync(join(`${lock}.queue`, "0000000000000000001-999999999-1"), "pid 999999999: gone");
      const free = await launch(env);
      expect(free.err).not.toContain("waiting");
      expect(free.err).toContain("needs 1000000 GB free");
      expect(readdirSync(`${lock}.queue`), "the dead ticket is dropped").toEqual([]);

      // Without an override the guard budgets the run's length: 8.1 GB, 0.17
      // GB a minute and the floor.
      const { LOCAL_ROLLUP_MIN_FREE_GB: _, ...budgeted } = env;
      const long = await launch({ ...budgeted, LOCAL_ROLLUP_MINUTES: "100000", LOCAL_ROLLUP_FLOOR_MB: "1024" });
      expect(long.err).toContain("needs 17009.10 GB free");
      expect(long.err).toContain("0.17 GB a minute for 100000 minutes, a 1024 MB floor");
      expect(long.code).toBe(73);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, 30_000);

  it("lets a caller that came earlier go first, even while the lock is free", async () => {
    const root = mkdtempSync(join(tmpdir(), "local-rollup-queue-"));
    const lock = join(root, "lock");
    const env = { LOCAL_ROLLUP_LOCK: lock, LOCAL_ROLLUP_DIR: join(root, "rollup"), LOCAL_ROLLUP_MIN_FREE_GB: "1000000", LOCAL_ROLLUP_WAIT: "20" };
    const earlier = spawn("sleep", ["2"]);
    try {
      // The ticket a caller that arrived a second ago leaves: its arrival
      // time, its pid and that pid's start time.
      mkdirSync(`${lock}.queue`, { recursive: true });
      const start = readFileSync(`/proc/${earlier.pid}/stat`, "utf8").replace(/.*\) /s, "").split(" ")[19];
      writeFileSync(join(`${lock}.queue`, `${BigInt(Date.now() - 1000) * 1_000_000n}-${earlier.pid}-${start}`), "an earlier caller");
      const result = await launch(env);
      expect(result.err).toContain("1 waiting ahead");
      expect(result.err).toContain("got the lock after");
      expect(result.code).toBe(73);
    } finally {
      earlier.kill();
      rmSync(root, { recursive: true, force: true });
    }
  }, 30_000);

  it("hands the lock to waiting callers in the order they came", async () => {
    const root = mkdtempSync(join(tmpdir(), "local-rollup-order-"));
    const lock = join(root, "lock");
    const env = { LOCAL_ROLLUP_LOCK: lock, LOCAL_ROLLUP_DIR: join(root, "rollup"), LOCAL_ROLLUP_MIN_FREE_GB: "1000000", LOCAL_ROLLUP_WAIT: "60" };
    try {
      await hold(lock, 3);
      // Four callers arrive 300 ms apart while the lock is held; each one
      // stops at the free-space guard as soon as it has the lock.
      const order: number[] = [];
      const runs = [0, 1, 2, 3].map(
        (n) =>
          new Promise<{ code: number; err: string }>((resolve) =>
            setTimeout(() => launch(env).then((result) => (order.push(n), resolve(result))), 300 * n),
          ),
      );
      const results = await Promise.all(runs);
      expect(order).toEqual([0, 1, 2, 3]);
      for (const [n, result] of results.entries()) {
        expect(result.code, `caller ${n}`).toBe(73);
        expect(result.err, `caller ${n}`).toContain(`${n} waiting ahead`);
      }
      expect(readdirSync(`${lock}.queue`)).toEqual([]);
      expect(existsSync(`${lock}.who`)).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, 60_000);
});
